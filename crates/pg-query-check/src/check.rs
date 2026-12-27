use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use tokio_postgres::{
    Column,
    types::{Kind, Type},
};

use crate::{
    catalog::{Catalog, CheckEnum},
    nullability::{Analysis, column_key},
    states::{self, Selected},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Query {
    pub file: String,
    pub line: usize,
    pub sql: String,
    pub kind: QueryKind,
    /// One entry per member of the row type.
    pub row_variants: Option<Vec<BTreeMap<String, Field>>>,
    pub enum_specs: BTreeMap<String, EnumSpec>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QueryKind {
    Rows,
    One,
    Maybe,
    Exec,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Field {
    pub allows_null: bool,
    array_element: Option<Box<Field>>,
    closed_literals: Option<Vec<String>>,
    display: String,
    pub kind: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum EnumSpec {
    Key { key: String },
    Inline { values: Vec<String> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeRule {
    pub kind: String,
    pub code: String,
    pub reason: String,
}

#[derive(Serialize)]
pub struct Diagnostic<'a> {
    pub code: String,
    pub file: &'a str,
    pub line: usize,
    pub message: String,
}

impl Field {
    pub fn is_null(&self) -> bool {
        self.kind == "null"
    }

    pub fn literals(&self) -> Option<&[String]> {
        self.closed_literals.as_deref()
    }

    /// What a reader sees who has not told the variants apart.
    fn merge(&mut self, other: &Self) {
        if other.is_null() {
            self.allows_null = true;
            return;
        }
        if self.is_null() {
            *self = Self {
                allows_null: true,
                ..other.clone()
            };
            return;
        }
        self.allows_null |= other.allows_null;
        self.closed_literals = match (self.closed_literals.take(), &other.closed_literals) {
            (Some(mut values), Some(more)) => {
                values.extend(more.iter().cloned());
                values.sort_unstable();
                values.dedup();
                Some(values)
            }
            _ => None,
        };
        if self.kind != other.kind {
            self.kind = "mixed".to_owned();
            self.display = format!("{} | {}", self.display, other.display);
        }
    }
}

impl Query {
    pub fn diagnostic(&self, code: &str, message: impl Into<String>) -> Diagnostic<'_> {
        Diagnostic {
            code: code.to_owned(),
            file: &self.file,
            line: self.line,
            message: message.into(),
        }
    }
}

pub fn verify<'a>(
    query: &'a Query,
    columns: &[Column],
    analysis: &Analysis,
    catalog: &Catalog,
    types: &BTreeMap<String, TypeRule>,
    camel_case: bool,
    referenced_enums: &mut BTreeMap<String, Vec<String>>,
) -> Vec<Diagnostic<'a>> {
    if analysis.star {
        return vec![query.diagnostic(
            "FORBIDDEN_SELECT_STAR",
            "Forbidden SELECT * / RETURNING * in typed SQL query",
        )];
    }
    if matches!(query.kind, QueryKind::Exec) {
        return Vec::new();
    }
    let Some(variants) = &query.row_variants else {
        return vec![query.diagnostic("MISSING_ROW_TYPE_ARG", "Expected an explicit row type")];
    };
    let mut fields: BTreeMap<&str, Field> = BTreeMap::new();
    for (property, field) in variants.iter().flatten() {
        fields
            .entry(property)
            .and_modify(|merged| merged.merge(field))
            .or_insert_with(|| field.clone());
    }

    let mut diagnostics = Vec::new();
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for (index, column) in columns.iter().enumerate() {
        let name = column.name();
        let property = if camel_case {
            snake_to_camel(name)
        } else {
            name.to_owned()
        };
        if !seen.insert(property.clone()) {
            diagnostics.push(query.diagnostic(
                "DUPLICATE_SQL_COLUMN",
                format!("Duplicate SQL output column \"{name}\" (mapped to \"{property}\")"),
            ));
            continue;
        }
        let Some(shape) = fields.get(property.as_str()) else {
            diagnostics.push(query.diagnostic(
                "EXCESS_SQL_COLUMN",
                format!("SQL selects \"{name}\" (\"{property}\") which is missing from Row type"),
            ));
            continue;
        };
        let output = analysis.columns.get(index);
        if let Some(output) = output {
            selected.push(Selected {
                property: property.clone(),
                output,
            });
        }
        if shape.is_null() {
            continue;
        }
        if let Some((code, reason)) = type_issue(column.type_(), shape, types) {
            diagnostics.push(query.diagnostic(
                code,
                format!(
                    "Column \"{name}\" (\"{property}\"): {reason} (got {})",
                    shape.display
                ),
            ));
            continue;
        }
        let shape = if matches!(base_type(column.type_()).kind(), Kind::Array(_)) {
            shape.array_element.as_deref().unwrap_or(shape)
        } else {
            shape
        };
        if shape.kind == "string"
            && let Some(literals) = &shape.closed_literals
        {
            let table_check = column_key(column).and_then(|key| catalog.check_enums.get(&key));
            let literal_value = output.and_then(|value| value.literal.as_deref());
            let spec = query.enum_specs.get(&property);
            for (code, reason) in enum_issues(
                &property,
                literals,
                table_check,
                literal_value,
                spec,
                catalog,
                referenced_enums,
            ) {
                diagnostics.push(query.diagnostic(code, reason));
            }
        }
    }
    for property in fields.keys().filter(|key| !seen.contains(**key)) {
        diagnostics.push(query.diagnostic(
            "MISSING_SQL_COLUMN",
            format!("Row type declares \"{property}\" which is not returned by SQL"),
        ));
    }
    if diagnostics.is_empty() {
        let issues = states::issues(variants, &selected, &analysis.model);
        diagnostics.extend(
            issues
                .into_iter()
                .map(|(code, message)| query.diagnostic(code, message)),
        );
    }
    diagnostics
}

fn snake_to_camel(value: &str) -> String {
    let mut chars = value.chars();
    let mut result = String::new();
    if value.len().is_multiple_of(2) && value.bytes().all(|c| c == b'_') {
        return result;
    }
    result.extend(chars.next());
    while let Some(ch) = chars.next() {
        if ch == '_' {
            if let Some(next) = chars.next() {
                result.extend(next.to_uppercase());
            }
        } else {
            result.push(ch);
        }
    }
    result
}

fn base_type(mut pg_type: &Type) -> &Type {
    while let Kind::Domain(base) = pg_type.kind() {
        pg_type = base;
    }
    pg_type
}

fn type_issue<'a>(
    pg_type: &Type,
    field: &Field,
    rules: &'a BTreeMap<String, TypeRule>,
) -> Option<(&'a str, String)> {
    let pg_type = base_type(pg_type);
    let name = pg_type.name();
    if let Kind::Array(element) = pg_type.kind() {
        return match field.array_element.as_deref() {
            Some(shape) => type_issue(element, shape, rules),
            None => Some((
                "TYPE_MISMATCH",
                format!("PG array {name} requires an array field"),
            )),
        };
    }
    if field.kind == "any" {
        return Some(("FORBIDDEN_ANY_TYPE", "must not be `any`".to_owned()));
    }
    if let Some(rule) = rules.get(name) {
        return (rule.kind != field.kind).then(|| (rule.code.as_str(), rule.reason.clone()));
    }
    let expected = match name {
        "bool" => "boolean",
        "int2" | "int4" | "float4" | "float8" | "oid" => "number",
        "bytea" => "uint8Array",
        _ => "string",
    };
    (field.kind != expected).then(|| {
        (
            "TYPE_MISMATCH",
            format!("PG {name} column requires `{expected}`"),
        )
    })
}

fn extra_members<'a>(values: &'a [String], allowed: &[String]) -> Vec<&'a str> {
    values
        .iter()
        .filter(|item| !allowed.contains(item))
        .map(String::as_str)
        .collect()
}

fn same_members(first: &[String], second: &[String]) -> bool {
    extra_members(first, second).is_empty() && extra_members(second, first).is_empty()
}

fn enum_issues(
    property: &str,
    literals: &[String],
    table_check: Option<&CheckEnum>,
    literal_value: Option<&str>,
    spec: Option<&EnumSpec>,
    catalog: &Catalog,
    referenced: &mut BTreeMap<String, Vec<String>>,
) -> Vec<(&'static str, String)> {
    const MISSING: &str = "ENUM_RUNTIME_CHECK_MISSING";
    const MISMATCH: &str = "ENUM_RUNTIME_CHECK_MISMATCH";
    let mut issues = Vec::new();
    if let Some(check) = table_check {
        let extra = extra_members(literals, &check.values);
        let missing = extra_members(&check.values, literals);
        let key = &check.key;
        if !extra.is_empty() {
            issues.push((
                "ENUM_EXTRA_MEMBER",
                format!(
                    "Column \"{property}\" ({key}) TS union has extra value(s) not in PG CHECK: {}",
                    extra.join(", ")
                ),
            ));
        }
        if !missing.is_empty() {
            if extra.is_empty()
                && matches!(spec, Some(EnumSpec::Inline { values }) if same_members(literals, values))
            {
                return issues;
            }
            issues.push((
                "ENUM_MISSING_MEMBER",
                format!(
                    "Column \"{property}\" ({key}) TS union is missing PG CHECK value(s): {}",
                    missing.join(", ")
                ),
            ));
        }
        match spec {
            Some(EnumSpec::Key { key }) if key == &check.key => {
                referenced.insert(key.clone(), check.values.clone());
            }
            Some(_) => issues.push((MISMATCH, format!("Column \"{property}\" runtime enum check must be \"{key}\""))),
            None => issues.push((MISSING, format!("Column \"{property}\" has PG CHECK enum \"{key}\"; pass {{ {property}: \"{key}\" }} as runtime enum check"))),
        }
        return issues;
    }
    if matches!(literals, [literal] if Some(literal.as_str()) == literal_value) {
        return issues;
    }
    match spec {
        None => issues.push((MISSING, format!("Closed string literal column \"{property}\" ({}) requires a runtime enum check argument", literals.join(" | ")))),
        Some(EnumSpec::Key { key }) => match catalog.check_enums.values().find(|entry| &entry.key == key) {
            None => issues.push((MISMATCH, format!("Unknown PG CHECK enum key \"{key}\" for column \"{property}\""))),
            Some(check) if !same_members(&check.values, literals) =>
                issues.push((MISMATCH, format!("Column \"{property}\" TS union does not match PG CHECK enum \"{key}\""))),
            Some(check) => { referenced.insert(key.clone(), check.values.clone()); }
        },
        Some(EnumSpec::Inline { values }) if !same_members(literals, values) => {
            issues.push((MISMATCH, format!("Inline runtime enum check for \"{property}\" does not match TS union ({})", literals.join(" | "))));
        }
        Some(EnumSpec::Inline { .. }) => {}
    }
    issues
}
