use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub schema: String,
    pub salt_setting: String,
    pub id_prefix: String,
    pub display_name_prefix: String,
    pub email_prefix: String,
    pub email_domain: String,
    pub identity_table: String,
    pub attachment_table: String,
    pub catalog_attachment_columns: Vec<String>,
    pub forbidden_catalog_column: String,
    pub sensitive_column: String,
    pub tables: Vec<Table>,
}

#[derive(Deserialize)]
pub struct Table {
    pub name: String,
    #[serde(flatten)]
    pub treatment: TableTreatment,
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum TableTreatment {
    Truncate {
        wipe_mode: Option<WipeMode>,
    },
    KeepCatalog,
    Sanitize {
        columns: Vec<Column>,
        delete_where: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WipeMode {
    Truncate,
    Delete,
}

#[derive(Deserialize)]
pub struct Column {
    pub name: String,
    #[serde(flatten)]
    pub treatment: ColumnTreatment,
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ColumnTreatment {
    KeepSafe,
    Nullify,
    PseudonymizeUid,
    PseudonymizeEmail,
    PseudonymizeHex32,
    PseudonymizeSnowflake,
    CoarsenBirthDate,
    MaskDisplayName,
    ReplaceBytea {
        byte_length: u8,
    },
    ReplaceConstant {
        sql_literal: String,
        preserve_null: Option<bool>,
        when: Option<String>,
    },
    ResampleEnum {
        values: Vec<String>,
    },
    MaskFreeText {
        max_length: usize,
        min_length: Option<usize>,
        unique: Option<bool>,
        when: Option<String>,
    },
    MaskTextArray {
        max_item_length: Option<usize>,
        max_items: Option<usize>,
        unique_items: Option<bool>,
        when: Option<String>,
    },
    MaskJsonb {
        strategy: JsonbMask,
        preserve_keys: Option<Vec<String>>,
    },
    ApplyFunction {
        function: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JsonbMask {
    EmptyObject,
    EmptyArray,
    RedactStrings,
}

impl Policy {
    pub fn read(path: &Path) -> Result<Self> {
        let mut policy: Self = serde_json::from_reader(
            fs::File::open(path).with_context(|| format!("open {}", path.display()))?,
        )
        .with_context(|| format!("read {}", path.display()))?;
        check_identifier(&policy.schema)?;
        ensure!(
            !policy.tables.is_empty(),
            "policy must classify at least one table"
        );
        policy
            .tables
            .sort_by(|first, second| first.name.cmp(&second.name));
        for pair in policy.tables.windows(2) {
            ensure!(
                pair[0].name != pair[1].name,
                "duplicate table {}",
                pair[0].name
            );
        }
        for table in &mut policy.tables {
            check_identifier(&table.name)?;
            if let TableTreatment::Sanitize { columns, .. } = &mut table.treatment {
                columns.sort_by(|first, second| first.name.cmp(&second.name));
                for pair in columns.windows(2) {
                    ensure!(
                        pair[0].name != pair[1].name,
                        "duplicate column {}.{}",
                        table.name,
                        pair[0].name
                    );
                }
                for column in columns {
                    check_identifier(&column.name)?;
                }
            }
        }
        Ok(policy)
    }
}

pub fn check_identifier(name: &str) -> Result<()> {
    let fits = name
        .as_bytes()
        .iter()
        .copied()
        .enumerate()
        .all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_lowercase() || (index > 0 && byte.is_ascii_digit())
        });
    ensure!(
        !name.is_empty() && name.len() <= 63 && fits,
        "unsupported SQL identifier {name:?}"
    );
    Ok(())
}
