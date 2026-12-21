use crate::model::{
    Definition, ENUM_MEMBERS, KEYWORDS, Object, camel, contains_word, identifier, keys, literal,
    pascal, text,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::HashSet;

pub(crate) fn validate_size(raw: &Object, fields: &str, at: &str) -> Result<()> {
    for key in fields.split_ascii_whitespace() {
        if let Some(value) = raw.get(key) {
            ensure!(
                value.as_u64().is_some_and(|n| n <= 9_007_199_254_740_991),
                "{at}/{key}: invalid size"
            );
        }
    }
    Ok(())
}

pub(crate) fn validate_object(raw: &Object, at: &str) -> Result<()> {
    keys(
        raw,
        "properties required additionalProperties propertyNames maxProperties",
        at,
    )?;
    validate_size(raw, "maxProperties", at)
}

pub(crate) fn is_finite(value: &Value) -> bool {
    value.as_f64().is_some_and(|number| {
        number.is_finite() && (number.fract() != 0.0 || number.abs() <= 9_007_199_254_740_991.0)
    })
}

pub(crate) fn enumeration(mut raw: Object, at: &str) -> Result<Definition> {
    keys(&raw, "type enum x-enumNames", at)?;
    let kind = raw.shift_remove("type");
    let scalar = match kind.as_ref().and_then(Value::as_str) {
        Some("string") => "string",
        Some("integer") => "integer",
        Some("number") => "number",
        _ => bail!("{at}/type: unsupported enum type"),
    };
    let Some(Value::Array(values)) = raw.shift_remove("enum") else {
        bail!("{at}/enum: missing enum values");
    };
    let mut unique = HashSet::new();
    for value in &values {
        let valid = match scalar {
            "string" => value.is_string(),
            "integer" => is_finite(value) && value.as_f64().is_some_and(|v| v.fract() == 0.0),
            _ => is_finite(value),
        };
        ensure!(
            valid && unique.insert(literal(value)),
            "{at}/enum: invalid or duplicate value {value}"
        );
    }
    ensure!(!values.is_empty(), "{at}/enum: missing enum values");
    let enum_inputs = if let Some(hints) = raw.get("x-enumNames") {
        hints
            .as_array()
            .with_context(|| format!("{at}/x-enumNames: expected names"))?
            .iter()
            .map(|hint| text(hint, at).map(str::to_owned))
            .collect::<Result<Vec<_>>>()?
    } else {
        values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| literal(value))
            })
            .collect()
    };
    let names: Vec<_> = enum_inputs
        .iter()
        .map(|input| {
            let normalized = if input == &input.to_uppercase() {
                input.to_lowercase()
            } else {
                input.clone()
            };
            let name = camel(&normalized);
            if contains_word(KEYWORDS, &name) {
                format!("value{}", pascal(&name))
            } else {
                name
            }
        })
        .collect();
    let mut unique = HashSet::new();
    ensure!(
        names.len() == values.len()
            && names.iter().all(|name| {
                identifier(name) && !contains_word(ENUM_MEMBERS, name) && unique.insert(name)
            }),
        "{at}/enum: invalid or conflicting names"
    );
    Ok(Definition::Enum {
        scalar,
        values,
        names,
    })
}
