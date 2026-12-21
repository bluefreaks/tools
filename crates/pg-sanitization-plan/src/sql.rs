use std::fmt::Write;

use anyhow::{Result, ensure};

use crate::policy::{
    Column, ColumnTreatment::*, JsonbMask, Policy, TableTreatment, WipeMode, check_identifier,
};

pub struct Generated {
    pub sanitize: String,
    pub verify: String,
}

fn ident(name: &str) -> String {
    const RESERVED: &str = "all and begin case check commit constraint default do else end false foreign from grant group in index is limit not null offset or order position primary references revoke role select table then to true unique user when where";
    if RESERVED
        .split_ascii_whitespace()
        .any(|reserved| reserved == name)
    {
        format!("\"{name}\"")
    } else {
        name.to_owned()
    }
}

fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn joined_rows(values: &[String], delimiter: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for value in values {
        if !row.is_empty() {
            if row.len() + delimiter.len() + value.len() > width {
                row.push(',');
                rows.push(std::mem::take(&mut row));
            } else {
                row.push_str(delimiter);
            }
        }
        row.push_str(value);
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

fn csv_array(values: &[String]) -> String {
    if values.is_empty() {
        return "'{}'::text[]".to_owned();
    }
    let chunks = joined_rows(values, ",", 160)
        .iter()
        .map(|line| format!("    {}", literal(line)))
        .collect::<Vec<_>>()
        .join(" ||\n");
    format!("string_to_array(\n{chunks},\n    ','\n  )")
}

fn text_array(values: &[String]) -> String {
    if values.is_empty() {
        return "'{}'::text[]".to_owned();
    }
    let elements = values
        .iter()
        .map(|value| literal(value))
        .collect::<Vec<_>>();
    format!("ARRAY[{}]::text[]", elements.join(", "))
}

fn wrap_when(col: &str, expr: String, condition: Option<&str>) -> String {
    match condition {
        Some(condition) => format!("CASE WHEN ({condition}) THEN ({expr}) ELSE {col} END"),
        None => expr,
    }
}

fn expression(policy: &Policy, table: &str, column: &Column) -> Result<Option<String>> {
    let col = ident(&column.name);
    let tag = literal(&format!("{table}.{}", column.name));
    let salt = format!("current_setting({})", literal(&policy.salt_setting));
    let preserve_null =
        |expression: String| format!("CASE WHEN {col} IS NULL THEN NULL ELSE {expression} END");
    let hash = |input: &str, length: usize| {
        format!("substr(encode(sha256(convert_to({salt} || {input}, 'UTF8')), 'hex'), 1, {length})")
    };
    let sql = match &column.treatment {
        KeepSafe => return Ok(None),
        Nullify => "NULL".to_owned(),
        PseudonymizeUid => preserve_null(format!(
            "{} || {}",
            literal(&policy.id_prefix),
            hash(&format!("':uid:' || {col}"), 24)
        )),
        PseudonymizeEmail => preserve_null(format!(
            "{} || {} || {}",
            literal(&policy.email_prefix),
            hash(&format!("':email:' || lower({col})"), 12),
            literal(&format!("@{}", policy.email_domain))
        )),
        PseudonymizeHex32 => preserve_null(hash(&format!("':hex32:' || {col}"), 32)),
        PseudonymizeSnowflake => format!("pg_temp.stg_pseudonymize_snowflake({col}, {tag})"),
        CoarsenBirthDate => preserve_null(format!(
            "make_date(extract(year FROM {col})::integer, extract(month FROM {col})::integer, 1)"
        )),
        MaskDisplayName => preserve_null(format!(
            "{} || {}",
            literal(&policy.display_name_prefix),
            hash(&format!("':name:' || ctid::text || ':' || {col}"), 6)
        )),
        ReplaceBytea { byte_length } => {
            ensure!(
                (1..=32).contains(byte_length),
                "replace_bytea byteLength on {tag} must be 1..32"
            );
            preserve_null(format!(
                "substring(sha256(convert_to({salt} || ':bytes:' || {tag} || ':' || encode({col}, 'hex'), 'UTF8')) FROM 1 FOR {byte_length})"
            ))
        }
        ReplaceConstant {
            sql_literal,
            preserve_null: keep_null,
            when,
        } => {
            ensure!(!sql_literal.trim().is_empty(), "empty literal on {tag}");
            let value = match keep_null {
                Some(true) => preserve_null(sql_literal.clone()),
                _ => sql_literal.clone(),
            };
            wrap_when(&col, value, when.as_deref())
        }
        ResampleEnum { values } => {
            ensure!(!values.is_empty(), "empty resample_enum values on {tag}");
            format!(
                "pg_temp.stg_resample_enum({col}, {}, {tag} || ':' || ctid::text)",
                text_array(values)
            )
        }
        MaskFreeText {
            max_length,
            min_length,
            unique,
            when,
        } => {
            let min = min_length.unwrap_or(1);
            ensure!(
                *max_length > 0 && min <= *max_length,
                "invalid text length limits on {tag}"
            );
            let unique_tag = if *unique == Some(true) {
                &tag
            } else {
                "NULL::text"
            };
            wrap_when(
                &col,
                format!("pg_temp.stg_mask_text({col}, {min}, {max_length}, {unique_tag})"),
                when.as_deref(),
            )
        }
        MaskTextArray {
            max_item_length,
            max_items,
            unique_items,
            when,
        } => {
            let items = max_items.unwrap_or(100);
            let max_len = max_item_length.unwrap_or(80);
            let unique = unique_items.unwrap_or(false);
            ensure!(items > 0 && max_len > 0, "invalid array limits on {tag}");
            wrap_when(
                &col,
                format!("pg_temp.stg_mask_text_array({col}, {items}, {max_len}, {unique}, {tag})"),
                when.as_deref(),
            )
        }
        MaskJsonb {
            strategy,
            preserve_keys,
        } => match strategy {
            JsonbMask::EmptyObject => preserve_null("'{}'::jsonb".to_owned()),
            JsonbMask::EmptyArray => preserve_null("'[]'::jsonb".to_owned()),
            JsonbMask::RedactStrings => format!(
                "pg_temp.stg_redact_jsonb({col}, {})",
                text_array(preserve_keys.as_deref().unwrap_or_default())
            ),
        },
        ApplyFunction { function } => {
            let (schema, name) = function
                .split_once('.')
                .ok_or_else(|| anyhow::anyhow!("missing schema on function {function:?}"))?;
            check_identifier(schema)?;
            check_identifier(name)?;
            format!("{}.{}({col})", ident(schema), ident(name))
        }
    };
    Ok(Some(sql))
}

fn placeholder(template: &str, name: &str, value: &str) -> Result<String> {
    ensure!(
        template.matches(name).count() == 1,
        "template must contain one {name} placeholder"
    );
    Ok(template.replacen(name, value, 1))
}

pub fn generate(
    policy: &Policy,
    sanitize_template: &str,
    verify_template: &str,
) -> Result<Generated> {
    let schema = ident(&policy.schema);
    let mut truncate_tables = Vec::new();
    let mut direct_truncate = Vec::new();
    let mut delete_wipe = String::new();
    let mut catalog_tables = Vec::new();
    let mut sanitize_tables = Vec::new();
    let mut classified_columns = Vec::new();
    let mut updates = String::new();
    for table in &policy.tables {
        let name = &table.name;
        let qualified = format!("{schema}.{}", ident(name));
        match &table.treatment {
            TableTreatment::Truncate { wipe_mode } => {
                truncate_tables.push(name.clone());
                if matches!(wipe_mode, Some(WipeMode::Delete)) {
                    writeln!(delete_wipe, "DELETE FROM {qualified};")?;
                } else {
                    direct_truncate.push(qualified);
                }
            }
            TableTreatment::KeepCatalog => catalog_tables.push(name.clone()),
            TableTreatment::Sanitize {
                columns,
                delete_where,
            } => {
                sanitize_tables.push(name.clone());
                if let Some(condition) = delete_where {
                    ensure!(
                        !condition.trim().is_empty(),
                        "empty DELETE predicate on {qualified}"
                    );
                    writeln!(updates, "DELETE FROM {qualified} WHERE {condition};")?;
                }
                let mut assignments = Vec::new();
                for column in columns {
                    classified_columns.push(format!("{name}.{}", column.name));
                    if let Some(expression) = expression(policy, name, column)? {
                        assignments.push(format!("  {} = {expression}", ident(&column.name)));
                    }
                }
                if !assignments.is_empty() {
                    writeln!(
                        updates,
                        "UPDATE {qualified} SET\n{};\n",
                        assignments.join(",\n")
                    )?;
                }
            }
        }
    }
    let mut operations = String::new();
    if !direct_truncate.is_empty() {
        operations.push_str("TRUNCATE TABLE\n");
        for line in joined_rows(&direct_truncate, ", ", 110) {
            writeln!(operations, "  {line}")?;
        }
        operations.push_str("RESTART IDENTITY;\n\n");
    }
    if !delete_wipe.is_empty() {
        writeln!(operations, "{delete_wipe}")?;
    }
    operations.push_str(&updates);

    classified_columns.sort_by(|first, second| {
        // Compare underscores before qualification separators, as in the prior SQL order.
        let weight = |byte| match byte {
            b'_' => 0,
            b'.' => 1,
            _ => byte,
        };
        first.bytes().map(weight).cmp(second.bytes().map(weight))
    });
    let mut verify = verify_template.to_owned();
    for (marker, values) in [
        ("@@CATALOG_TABLES@@", catalog_tables),
        ("@@SANITIZE_TABLES@@", sanitize_tables),
        ("@@CLASSIFIED_COLS@@", classified_columns),
        ("@@TRUNCATE_TABLES@@", truncate_tables),
    ] {
        verify = placeholder(&verify, marker, &csv_array(&values))?;
    }
    Ok(Generated {
        sanitize: placeholder(sanitize_template, "@@OPERATIONS@@", &operations)?,
        verify,
    })
}
