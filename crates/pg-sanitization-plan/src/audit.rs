use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Result, ensure};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::policy::{ColumnTreatment, Policy, TableTreatment, WipeMode};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    tables: Vec<Table>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Table {
    table_name: String,
    #[serde(rename = "relkind")]
    _relkind: RelationKind,
    columns: Vec<Column>,
    foreign_keys: Vec<ForeignKey>,
    checks: Vec<Check>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum RelationKind {
    R,
    P,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Column {
    name: String,
    #[serde(rename = "type")]
    data_type: String,
    notnull: bool,
    generated: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ForeignKey {
    name: String,
    cols: Vec<String>,
    ref_table: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    #[serde(rename = "name")]
    _name: String,
    cols: Vec<String>,
    def: String,
}

#[derive(Serialize)]
pub struct Violation {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    table: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<String>,
    message: String,
}

impl Violation {
    fn new(kind: &'static str, table: &str, column: Option<&str>, message: String) -> Self {
        Self {
            kind,
            table: Some(table.to_owned()),
            column: column.map(str::to_owned),
            message,
        }
    }

    pub fn drift(path: &Path) -> Self {
        Self {
            kind: "sql_drift",
            table: None,
            column: None,
            message: format!(
                "{} is out of date with the sanitization plan",
                path.display()
            ),
        }
    }
}

struct Rules {
    closed_enum: Regex,
    forbidden_catalog_column: Regex,
    sensitive_column: Regex,
}

impl Rules {
    fn needs_policy(
        &self,
        column: &Column,
        table: &Table,
        treatments: &BTreeMap<&str, &TableTreatment>,
    ) -> Result<bool> {
        if column.generated
            || table.foreign_keys.iter().any(|fk| {
                matches!(
                    treatments.get(fk.ref_table.as_str()),
                    Some(TableTreatment::KeepCatalog)
                ) && fk.cols.contains(&column.name)
            })
        {
            return Ok(false);
        }
        let data_type = column.data_type.as_str();
        if matches!(data_type, "bytea" | "jsonb" | "json") {
            return Ok(true);
        }
        if matches!(data_type, "text" | "text[]" | "citext")
            || data_type.starts_with("character varying")
            || data_type.starts_with("character(")
        {
            if !matches!(data_type, "text" | "text[]") {
                return Ok(true);
            }
            let literal_eq = Regex::new(&format!(
                r"\({}\s*=\s*'[^']*'::text\)",
                regex::escape(&column.name)
            ))?;
            let closed = table.checks.iter().any(|check| {
                check.cols.as_slice() == [column.name.as_str()]
                    && (self.closed_enum.is_match(&check.def) || literal_eq.is_match(&check.def))
            });
            return Ok(!closed);
        }
        Ok(
            !matches!(data_type, "uuid" | "boolean")
                && self.sensitive_column.is_match(&column.name),
        )
    }
}

pub fn inspect(policy: &Policy, catalog: &Catalog) -> Result<Vec<Violation>> {
    let rules = Rules {
        closed_enum: Regex::new(r"=\s*ANY\s*\(ARRAY\[|<@\s*ARRAY\[")?,
        forbidden_catalog_column: RegexBuilder::new(&policy.forbidden_catalog_column)
            .case_insensitive(true)
            .build()
            .map_err(|err| anyhow::anyhow!("invalid forbiddenCatalogColumn: {err}"))?,
        sensitive_column: RegexBuilder::new(&policy.sensitive_column)
            .case_insensitive(true)
            .build()
            .map_err(|err| anyhow::anyhow!("invalid sensitiveColumn: {err}"))?,
    };
    let treatments: BTreeMap<_, _> = policy
        .tables
        .iter()
        .map(|table| (table.name.as_str(), &table.treatment))
        .collect();
    let mut violations = Vec::new();
    let schema = &policy.schema;
    let mut catalog_tables = BTreeSet::new();
    for table in &catalog.tables {
        let name = table.table_name.as_str();
        ensure!(
            catalog_tables.insert(name),
            "duplicate catalog table {name}"
        );
        if !treatments.contains_key(name) {
            violations.push(Violation::new(
                "missing_table",
                name,
                None,
                format!("Table {schema}.{name} is missing from sanitization policy"),
            ));
        }
    }
    for &name in treatments.keys() {
        if !catalog_tables.contains(name) {
            violations.push(Violation::new(
                "orphan_table",
                name,
                None,
                format!("Policy entry {schema}.{name} does not exist in catalog"),
            ));
        }
    }
    for table in &catalog.tables {
        let name = table.table_name.as_str();
        let Some(treatment) = treatments.get(name) else {
            continue;
        };
        let columns: BTreeMap<_, _> = table
            .columns
            .iter()
            .map(|col| (col.name.as_str(), col))
            .collect();
        ensure!(
            columns.len() == table.columns.len(),
            "duplicate catalog column on {name}"
        );
        let (column_treatments, delete_where) = match treatment {
            TableTreatment::KeepCatalog => {
                for col in &table.columns {
                    let has_identity_fk = table.foreign_keys.iter().any(|fk| {
                        fk.ref_table == policy.identity_table && fk.cols.contains(&col.name)
                    });
                    if col.data_type == "bytea"
                        || has_identity_fk
                        || rules.forbidden_catalog_column.is_match(&col.name)
                    {
                        violations.push(Violation::new("forbidden_catalog_column", name, Some(&col.name),
                            format!("keep_catalog table {schema}.{name} has forbidden sensitive column {} ({})", col.name, col.data_type)));
                    }
                }
                (BTreeMap::new(), None)
            }
            TableTreatment::Truncate { .. } => continue,
            TableTreatment::Sanitize {
                columns: declared,
                delete_where,
            } => {
                let declared: BTreeMap<_, _> = declared
                    .iter()
                    .map(|col| (col.name.as_str(), &col.treatment))
                    .collect();
                for &col in declared.keys() {
                    if !columns.contains_key(col) {
                        violations.push(Violation::new("orphan_column", name, Some(col),
                            format!("Sanitize policy for {schema}.{name} references unknown column {col}")));
                    }
                }
                for col in &table.columns {
                    if !declared.contains_key(col.name.as_str())
                        && rules.needs_policy(col, table, &treatments)?
                    {
                        violations.push(Violation::new(
                            "unclassified_column",
                            name,
                            Some(&col.name),
                            format!(
                                "Unclassified column {schema}.{name}.{} ({}) in sanitize table",
                                col.name, col.data_type
                            ),
                        ));
                    }
                }
                (declared, delete_where.as_deref())
            }
        };
        for fk in &table.foreign_keys {
            let nullified = fk.cols.iter().any(|col| {
                columns.get(col.as_str()).is_some_and(|col| !col.notnull)
                    && matches!(
                        column_treatments.get(col.as_str()),
                        Some(ColumnTreatment::Nullify)
                    )
            });
            let target = &fk.ref_table;
            let fk_columns = fk.cols.join(",");
            if let Some(TableTreatment::Truncate { wipe_mode }) = treatments.get(target.as_str()) {
                if !nullified {
                    violations.push(Violation::new("truncate_fk_violation", name, Some(&fk_columns),
                        format!("Non-truncated table {schema}.{name} has un-nullified FK {} ({}) -> truncated {schema}.{target}", fk.name, fk.cols.join(", "))));
                } else if !matches!(wipe_mode, Some(WipeMode::Delete)) {
                    violations.push(Violation::new("truncate_fk_violation", target, Some(&fk_columns),
                        format!("Truncated table {schema}.{target} is referenced by {schema}.{name}.{} and must use wipeMode: \"delete\"", fk.name)));
                }
            }
            if *target == policy.attachment_table
                && name != policy.attachment_table
                && !nullified
                && !fk.cols.iter().any(|col| {
                    policy
                        .catalog_attachment_columns
                        .contains(&format!("{name}.{col}"))
                        || delete_where.is_some_and(|condition| condition.contains(col))
                })
            {
                violations.push(Violation::new("member_file_fk_violation", name, Some(&fk_columns),
                    format!("Non-truncated table {schema}.{name} references {schema}.{target} via {} ({}) without nullify or deleteWhere", fk.name, fk.cols.join(", "))));
            }
        }
    }
    Ok(violations)
}
