use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use yaml_rust2::{YamlEmitter, YamlLoader};

use crate::catalog::{Catalog, Entries, Kind, Policy};
use crate::wire::{Condition, Contract, Parameter};

#[derive(Serialize)]
struct Usage<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    allowed_type: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    present_when: Option<&'a Condition<'a>>,
}

impl<'a> From<&'a Parameter<'a>> for Usage<'a> {
    fn from(parameter: &'a Parameter<'a>) -> Self {
        Self {
            name: parameter.name,
            allowed_type: parameter.values.as_ref().map(|_| parameter.type_name),
            present_when: parameter.condition.as_ref(),
        }
    }
}

#[derive(Serialize)]
struct Columns<'a> {
    contract_version: i64,
    reserved_events: &'a BTreeSet<String>,
    columns: Entries<Kind>,
    allowed_values: Entries<&'a [&'a str]>,
    default_parameters: Vec<Usage<'a>>,
    events: BTreeMap<&'a str, Vec<Usage<'a>>>,
}

pub fn columns(catalog: &Catalog, contract: &Contract<'_>, policy: &Policy) -> Result<String> {
    let all = contract
        .defaults
        .iter()
        .chain(contract.events.values().flat_map(|event| &event.parameters));
    let columns = Columns {
        contract_version: catalog.parameters.contract_version,
        reserved_events: &policy.reserved_event_names,
        columns: all
            .clone()
            .map(|parameter| (parameter.name.to_owned(), parameter.kind))
            .collect(),
        allowed_values: all
            .filter_map(|parameter| {
                Some((parameter.type_name.to_owned(), parameter.values.as_deref()?))
            })
            .collect(),
        default_parameters: contract.defaults.iter().map(Usage::from).collect(),
        events: contract
            .events
            .iter()
            .map(|(&name, event)| (name, event.parameters.iter().map(Usage::from).collect()))
            .collect(),
    };
    let json = serde_json::to_string(&columns)?;
    let document = YamlLoader::load_from_str(&json)?;
    let mut yaml = String::new();
    YamlEmitter::new(&mut yaml).dump(&document[0])?;
    Ok(format!("{}\n", yaml.strip_prefix("---\n").unwrap_or(&yaml)))
}

#[derive(Serialize)]
struct Dimension<'a> {
    description: &'a str,
    display_name: &'a str,
    parameter_name: &'a str,
    scope: &'static str,
}

pub fn dimensions(catalog: &Catalog) -> Result<String> {
    let mut dimensions: Vec<_> = catalog
        .parameters
        .parameters
        .iter()
        .filter_map(|(name, parameter)| {
            parameter.ga4_dimension.then_some(Dimension {
                description: &parameter.description,
                display_name: name,
                parameter_name: name,
                scope: "EVENT",
            })
        })
        .collect();
    dimensions.sort_unstable_by_key(|dimension| dimension.parameter_name);
    Ok(format!("{}\n", serde_json::to_string_pretty(&dimensions)?))
}

pub fn typescript(path: &Path, header: &str, constant: &str) -> Result<String> {
    let source = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let documents =
        YamlLoader::load_from_str(&source).with_context(|| format!("parse {}", path.display()))?;
    ensure!(
        documents.len() == 1,
        "warehouse schema must be a single YAML document"
    );
    let tables = documents[0]["tables"]
        .as_vec()
        .context("warehouse schema must contain a tables list")?;
    ensure!(
        !header.contains(['\r', '\n']),
        "header must be a single line"
    );
    ensure!(
        !constant.is_empty()
            && constant
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'_'),
        "expected an uppercase TypeScript constant name"
    );
    let mut seen = BTreeSet::new();
    let mut target = format!("// {header}\nexport const {constant} = {{\n");
    for table in tables {
        let name = table["name"]
            .as_str()
            .context("warehouse table needs a name")?;
        ensure!(
            name.as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
            "invalid warehouse table name: {name}"
        );
        ensure!(
            seen.insert(name),
            "warehouse table names must be unique: {name}"
        );
        writeln!(target, "  {name}: [")?;
        let columns = table["columns"]
            .as_vec()
            .with_context(|| format!("warehouse table {name} needs a columns list"))?;
        for column in columns {
            let name = column["name"]
                .as_str()
                .context("warehouse column needs a name")?;
            let kind = column["type"]
                .as_str()
                .context("warehouse column needs a type")?;
            ensure!(
                matches!(kind, "BOOL" | "DATE" | "INT64" | "STRING" | "TIMESTAMP"),
                "unsupported warehouse column type: {kind}"
            );
            let nullable = &column["nullable"];
            let mode = match nullable.as_bool() {
                Some(true) => "NULLABLE",
                Some(false) => "REQUIRED",
                None if nullable.is_badvalue() => "REQUIRED",
                None => anyhow::bail!("warehouse column nullable must be a boolean"),
            };
            let name = serde_json::to_string(name)?;
            writeln!(
                target,
                "    {{ mode: \"{mode}\", name: {name}, type: \"{kind}\" }},"
            )?;
        }
        target.push_str("  ],\n");
    }
    target.push_str("} as const;\n");
    Ok(target)
}
