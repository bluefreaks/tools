use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::IndexSet;
use serde_json::{Value, json};

use crate::model::{Object, contains, entries, has, values};

pub const COMPONENT: &str = "#/components/schemas/";
pub static ANY: LazyLock<Value> = LazyLock::new(|| json!({}));
pub static STRING: LazyLock<Value> = LazyLock::new(|| json!({"type":"string"}));

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Server,
    Decoder,
}

pub enum Schema<'a> {
    Any,
    Values(Vec<&'a Value>),
    Nullable(Value),
    Union {
        members: Vec<Value>,
        discriminator: &'a Value,
    },
    Typed {
        kind: &'a str,
        node: Value,
    },
    Unsupported(String),
}

const TYPES: &[&str] = &["null", "boolean", "number", "string", "array", "object"];

fn active_keyword(key: &str) -> bool {
    !key.starts_with("x-")
        && !["default", "deprecated", "description", "examples", "title"].contains(&key)
}

fn keywords(kind: &str) -> &'static [&'static str] {
    match kind {
        "array" => &["items", "maxItems", "minItems", "uniqueItems"],
        "integer" | "number" => &["exclusiveMaximum", "exclusiveMinimum", "maximum", "minimum"],
        "object" => &[
            "additionalProperties",
            "maxProperties",
            "properties",
            "propertyNames",
            "required",
        ],
        "string" => &["format", "maxLength", "minLength", "pattern"],
        _ => &[],
    }
}

fn known(kind: &str) -> bool {
    TYPES.contains(&kind) || kind == "integer"
}

pub(super) fn subtype(left: &str, right: &str) -> bool {
    left == right || (left == "integer" && right == "number")
}

pub(super) fn value_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.as_f64().is_some_and(|n| n.fract() == 0.0) => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(super) fn equal(left: &Value, right: &Value) -> bool {
    if let (Some(a), Some(b)) = (left.as_f64(), right.as_f64()) {
        return a == b;
    }
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|next| equal(value, next)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(a, b))
        }
        _ => left == right,
    }
}

fn siblings(node: &Value) -> bool {
    entries(node).any(|(key, _)| key != "$ref" && active_keyword(key))
}

fn plain(node: &Value) -> bool {
    entries(node).all(|(key, _)| key == "type" || !active_keyword(key))
}

pub fn component<'a>(doc: &'a Value, reference: &str) -> Option<&'a Value> {
    doc["components"]["schemas"].get(reference.strip_prefix(COMPONENT).unwrap_or(reference))
}

pub fn resolve<'a>(doc: &'a Value, mut node: &'a Value) -> &'a Value {
    let mut seen = HashSet::new();
    for _ in 0..32 {
        let Some(reference) = node["$ref"].as_str() else {
            break;
        };
        if siblings(node) || !seen.insert(reference) || !reference.starts_with(COMPONENT) {
            break;
        }
        let Some(next) = component(doc, reference) else {
            break;
        };
        node = next;
    }
    node
}

fn union<'a>(doc: &Value, members: Vec<Value>, discriminator: &'a Value) -> Schema<'a> {
    if members.len() == 2 {
        let mut non_null = members.iter().filter(|member| {
            let node = resolve(doc, member);
            node["type"] != "null" || !plain(node)
        });
        if let Some(inner) = non_null.next()
            && non_null.next().is_none()
        {
            return Schema::Nullable(inner.clone());
        }
    }
    for (_, target) in entries(&discriminator["mapping"]) {
        let Some(target) = target.as_str() else {
            return Schema::Unsupported("discriminator mapping".into());
        };
        if component(doc, target).is_none() {
            return Schema::Unsupported(target.into());
        }
    }
    Schema::Union {
        members,
        discriminator,
    }
}

fn project(node: &Value, kind: &str) -> Value {
    let mut result: Object = entries(node)
        .filter(|(key, _)| keywords(kind).contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    result.insert("type".into(), json!(kind));
    Value::Object(result)
}

fn type_names(node: &Value) -> Vec<&str> {
    if let Some(single) = node["type"].as_str() {
        return vec![single];
    }
    values(&node["type"])
        .iter()
        .map(|item| item.as_str().unwrap_or_default())
        .collect()
}

pub fn canonical<'a>(doc: &'a Value, raw: &'a Value) -> Schema<'a> {
    let mut seen = HashSet::new();
    classify(doc, raw, &mut seen)
}

fn classify<'a>(doc: &'a Value, raw: &'a Value, seen: &mut HashSet<usize>) -> Schema<'a> {
    let n = resolve(doc, raw);
    if !n.is_object() {
        return Schema::Unsupported("schema".into());
    }
    let keys: Vec<_> = entries(n)
        .filter(|(key, _)| active_keyword(key))
        .map(|(key, _)| key.as_str())
        .collect();
    if has(n, "$ref") {
        return Schema::Unsupported(if siblings(n) {
            "$ref siblings".into()
        } else {
            "$ref".into()
        });
    }
    if keys.is_empty() {
        return Schema::Any;
    }
    if has(n, "not") {
        if keys.len() != 1 || !seen.insert(n as *const Value as usize) {
            return Schema::Unsupported("not".into());
        }
        return match classify(doc, &n["not"], seen) {
            Schema::Any => Schema::Values(vec![]),
            Schema::Values(v) if v.is_empty() => Schema::Any,
            Schema::Typed { kind, node } if TYPES.contains(&kind) && plain(&node) => {
                Schema::Union {
                    discriminator: &Value::Null,
                    members: TYPES
                        .iter()
                        .filter(|k| **k != kind)
                        .map(|k| json!({"type":k}))
                        .collect(),
                }
            }
            _ => Schema::Unsupported("not".into()),
        };
    }
    let names = type_names(n);
    let types_ok = !names.is_empty() && names.iter().all(|kind| known(kind));
    if has(n, "const") || has(n, "enum") {
        if (has(n, "const") && has(n, "enum"))
            || (has(n, "type") && !types_ok)
            || (has(n, "enum") && !n["enum"].is_array())
            || keys
                .iter()
                .any(|key| !["const", "enum", "type"].contains(key))
        {
            return Schema::Unsupported("enum/const".into());
        }
        let options: Vec<_> = n
            .get("const")
            .map_or_else(|| values(&n["enum"]).iter().collect(), |val| vec![val]);
        return Schema::Values(
            options
                .into_iter()
                .filter(|val| {
                    names.is_empty() || names.iter().any(|kind| subtype(value_type(val), kind))
                })
                .collect(),
        );
    }
    if !has(n, "type") && n["format"] == "binary" && keys.len() == 1 {
        return Schema::Typed {
            kind: "string",
            node: json!({"format":"binary","type":"string"}),
        };
    }
    if let Some(branches) = n.get("oneOf").or_else(|| n.get("anyOf")) {
        if !branches.is_array()
            || keys
                .iter()
                .any(|k| !["oneOf", "anyOf", "discriminator"].contains(k))
        {
            return Schema::Unsupported("union".into());
        }
        let discriminator = if has(n, "oneOf") {
            &n["discriminator"]
        } else {
            &Value::Null
        };
        return union(doc, values(branches).to_vec(), discriminator);
    }
    if !has(n, "type") {
        return Schema::Unsupported(keys.join(","));
    }
    if !types_ok
        || keys
            .iter()
            .any(|key| *key != "type" && names.iter().all(|kind| !keywords(kind).contains(key)))
    {
        return Schema::Unsupported(if names.is_empty() {
            "type".into()
        } else {
            names.join(",")
        });
    }
    if let Some(key) = keys.iter().find(|key| !keyword_has_shape(n, key)) {
        return Schema::Unsupported((*key).into());
    }
    let unique: IndexSet<_> = names
        .iter()
        .copied()
        .filter(|kind| !(*kind == "integer" && names.contains(&"number")))
        .collect();
    if unique.len() == 1 {
        let kind = unique[0];
        return Schema::Typed {
            kind,
            node: project(n, kind),
        };
    }
    union(
        doc,
        unique.into_iter().map(|kind| project(n, kind)).collect(),
        &Value::Null,
    )
}

fn keyword_has_shape(node: &Value, key: &str) -> bool {
    let value = &node[key];
    match key {
        "format" | "pattern" => value.is_string(),
        "items" | "propertyNames" => value.is_object() || value.is_boolean(),
        "properties" => value.is_object(),
        "required" => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        "additionalProperties" => value.is_boolean() || value.is_object(),
        "uniqueItems" => value.is_boolean(),
        "type" => true,
        _ => value.is_number(),
    }
}

pub fn object(doc: &Value, node: &Value) -> Option<Value> {
    match canonical(doc, node) {
        Schema::Typed {
            kind: "object",
            node,
        } => Some(node),
        _ => None,
    }
}

fn finite(doc: &Value, node: &Value, seen: &mut HashSet<String>) -> Option<Vec<Value>> {
    let reference = node["$ref"].as_str();
    if reference.is_some_and(|r| !seen.insert(r.to_owned())) {
        return None;
    }
    let result = match canonical(doc, node) {
        Schema::Values(vals) => Some(vals.into_iter().cloned().collect()),
        Schema::Union { members, .. } => {
            let mut flat = Vec::new();
            for member in members {
                for value in finite(doc, &member, seen)? {
                    if !flat.iter().any(|entry| equal(entry, &value)) {
                        flat.push(value);
                    }
                }
            }
            Some(flat)
        }
        _ => None,
    };
    if let Some(reference) = reference {
        seen.remove(reference);
    }
    result
}

pub fn field_values(doc: &Value, node: &Value, key: &str) -> Option<Vec<Value>> {
    let object = object(doc, node)?;
    if !contains(&object["required"], key) {
        return None;
    }
    finite(doc, object["properties"].get(key)?, &mut HashSet::new())
}
