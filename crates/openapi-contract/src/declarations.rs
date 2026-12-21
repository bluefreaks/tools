use std::collections::HashSet;
use std::fmt::Write;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::METHODS;
use crate::references::pointer;

const LOCATIONS: [&str; 3] = ["query", "header", "path"];

fn properties(value: &Value) -> impl Iterator<Item = (&str, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.as_str(), value))
}

fn elements(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn quoted(text: &str) -> String {
    Value::String(text.into()).to_string()
}

fn property_name(name: &str) -> String {
    let mut bytes = name.bytes();
    if bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'))
    {
        name.into()
    } else {
        quoted(name)
    }
}

fn component_name(reference: &str) -> Option<(&str, &str)> {
    let (section, name) = reference.strip_prefix("#/components/")?.split_once('/')?;
    (!name.is_empty() && matches!(section, "schemas" | "responses" | "parameters"))
        .then_some((section, name))
}

fn component_type(reference: &str) -> String {
    component_name(reference).map_or_else(
        || "unknown".into(),
        |(section, name)| format!("components[{}][{}]", quoted(section), quoted(name)),
    )
}

fn join_distinct(items: impl Iterator<Item = String>, default: &str) -> String {
    let mut seen = HashSet::new();
    let types: Vec<_> = items.filter(|item| seen.insert(item.clone())).collect();
    if types.is_empty() {
        default.into()
    } else {
        types.join(" | ")
    }
}

fn object_type(value: &Value) -> String {
    let required: HashSet<_> = elements(&value["required"])
        .filter_map(Value::as_str)
        .collect();
    let mut fields: Vec<_> = properties(&value["properties"])
        .map(|(name, child)| {
            let optional = if required.contains(name) { "" } else { "?" };
            format!("{}{optional}: {}", property_name(name), schema_type(child))
        })
        .collect();
    match value.get("additionalProperties") {
        Some(Value::Bool(true)) => fields.push("[key: string]: unknown".into()),
        Some(schema) if schema.is_object() => {
            fields.push(format!("[key: string]: {}", schema_type(schema)));
        }
        _ => {}
    }
    if !fields.is_empty() {
        format!("{{ {} }}", fields.join("; "))
    } else if value["additionalProperties"] == false {
        "Record<string, never>".into()
    } else {
        "Record<string, unknown>".into()
    }
}

fn type_by_name(value: &Value, name: &str) -> String {
    match name {
        "integer" | "number" => "number".into(),
        "string" if value["format"] == "binary" => "Blob".into(),
        "string" | "null" | "boolean" => name.into(),
        "array" => format!("({})[]", schema_type(&value["items"])),
        "object" => object_type(value),
        _ if value.get("properties").is_some() || value.get("additionalProperties").is_some() => {
            object_type(value)
        }
        _ if value["not"]["type"] == "null" => "NonNullable<unknown>".into(),
        _ => "unknown".into(),
    }
}

fn schema_type(value: &Value) -> String {
    if let Some(reference) = value["$ref"].as_str() {
        return component_type(reference);
    }
    if let Some(literal) = value.get("const") {
        return literal.to_string();
    }
    if let Some(literals) = value["enum"].as_array() {
        return if literals.is_empty() {
            "never".into()
        } else {
            literals
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join(" | ")
        };
    }
    for (keyword, separator) in [("oneOf", " | "), ("anyOf", " | "), ("allOf", " & ")] {
        if let Some(variants) = value[keyword].as_array() {
            let parts: Vec<_> = variants.iter().map(schema_type).collect();
            return format!("({})", parts.join(separator));
        }
    }
    match &value["type"] {
        Value::String(name) => type_by_name(value, name),
        Value::Array(names) => {
            let types: Vec<_> = names
                .iter()
                .map(|name| type_by_name(value, name.as_str().unwrap_or_default()))
                .collect();
            format!("({})", types.join(" | "))
        }
        _ => type_by_name(value, ""),
    }
}

fn body_type(value: &Value) -> String {
    join_distinct(
        properties(value).map(|(_, media)| schema_type(&media["schema"])),
        "undefined",
    )
}

fn response_type(value: &Value) -> String {
    value["$ref"]
        .as_str()
        .map_or_else(|| body_type(&value["content"]), component_type)
}

fn parameters<'a>(
    document: &Value,
    values: impl Iterator<Item = &'a Value>,
    implicit_headers: &HashSet<String>,
) -> Result<String> {
    let mut fields: [Vec<String>; 3] = Default::default();
    let mut required = [false; 3];
    for parameter in values {
        let parameter = match parameter.get("$ref") {
            Some(reference) => {
                let reference = reference
                    .as_str()
                    .context("parameter reference must be a string")?;
                pointer(document, reference)
                    .with_context(|| format!("unresolved parameter reference {reference}"))?
            }
            None => parameter,
        };
        let location = parameter["in"]
            .as_str()
            .context("parameter has no location")?;
        let Some(index) = LOCATIONS
            .iter()
            .position(|candidate| *candidate == location)
        else {
            continue;
        };
        let name = parameter["name"]
            .as_str()
            .context("parameter has no name")?;
        if location == "header" && implicit_headers.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let is_required = parameter["required"] == true;
        required[index] |= is_required;
        let optional = if is_required { "" } else { "?" };
        fields[index].push(format!(
            "{}{optional}: {}",
            property_name(name),
            schema_type(&parameter["schema"]),
        ));
    }
    if fields.iter().all(Vec::is_empty) {
        return Ok("params?: never".into());
    }
    let locations: Vec<_> = LOCATIONS
        .iter()
        .zip(fields.into_iter().zip(required))
        .map(|(location, (fields, is_required))| {
            if fields.is_empty() {
                format!("{location}?: never")
            } else {
                let optional = if is_required { "" } else { "?" };
                format!("{location}{optional}: {{ {} }}", fields.join("; "))
            }
        })
        .collect();
    let optional = if required.contains(&true) { "" } else { "?" };
    Ok(format!("params{optional}: {{ {} }}", locations.join("; ")))
}

fn response_parts(operation: &Value) -> (String, String) {
    let mut data = Vec::new();
    let mut errors = Vec::new();
    for (status, response) in properties(&operation["responses"]) {
        if status.len() == 3
            && status.starts_with('2')
            && status.bytes().all(|b| b.is_ascii_digit())
        {
            data.push(response_type(response));
        } else {
            let status = if !status.is_empty() && status.bytes().all(|b| b.is_ascii_digit()) {
                status.into()
            } else {
                quoted(status)
            };
            errors.push(format!("{status}: {}", response_type(response)));
        }
    }
    (join_distinct(data.into_iter(), "never"), errors.join("; "))
}

fn collect_references(document: &Value, value: &Value, seen: &mut HashSet<String>) {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        pending.extend(elements(value));
        for (name, child) in properties(value) {
            if name != "$ref" {
                pending.push(child);
                continue;
            }
            if let Some(reference) = child.as_str()
                && component_name(reference).is_some()
                && seen.insert(reference.into())
                && let Some(target) = pointer(document, reference)
            {
                pending.push(target);
            }
        }
    }
}

pub fn render(
    document: &Value,
    extension: &str,
    referenced_only: bool,
    headers: &[String],
) -> Result<String> {
    let operations = document[extension]
        .as_array()
        .with_context(|| format!("expected {extension} to contain an array of operation IDs"))?;
    let selected: HashSet<_> = operations
        .iter()
        .map(|id| id.as_str().context("expected a string operation ID"))
        .collect::<Result<_>>()?;
    let implicit_headers = headers
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let mut found = HashSet::new();
    let mut references = HashSet::new();
    let mut source =
        String::from("// GENERATED CODE - DO NOT MODIFY BY HAND\n\nexport interface paths {\n");
    for (route, path) in properties(&document["paths"]) {
        ensure!(path.is_object(), "{route} must be an object");
        let mut methods = String::new();
        for method in METHODS {
            let Some(operation) = path.get(method) else {
                continue;
            };
            ensure!(operation.is_object(), "{method} {route} must be an object");
            let Some(id) = operation["operationId"].as_str() else {
                continue;
            };
            if !selected.contains(id) {
                continue;
            }
            ensure!(found.insert(id), "duplicate operation ID {id}");
            let raw_parameters =
                elements(&path["parameters"]).chain(elements(&operation["parameters"]));
            let params = parameters(document, raw_parameters, &implicit_headers)
                .with_context(|| format!("{method} {route}"))?;
            let body = operation.get("requestBody").map_or_else(
                || "body?: never".into(),
                |body| {
                    let optional = if body["required"] == true { "" } else { "?" };
                    format!("body{optional}: {}", body_type(&body["content"]))
                },
            );
            let (data, errors) = response_parts(operation);
            writeln!(
                methods,
                "    {method}: {{ {params}; {body}; data: {data}; errors: {{ {errors} }} }};"
            )?;
            if referenced_only {
                collect_references(document, &path["parameters"], &mut references);
                collect_references(document, operation, &mut references);
            }
        }
        if !methods.is_empty() {
            writeln!(source, "  {}: {{\n{methods}  }};", quoted(route))?;
        }
    }
    let mut missing: Vec<_> = selected.difference(&found).copied().collect();
    missing.sort_unstable();
    ensure!(
        missing.is_empty(),
        "operation IDs missing from paths: {}",
        missing.join(", ")
    );
    source.push_str("}\nexport interface components {\n");
    let components = &document["components"];
    for (section, render) in [
        ("schemas", schema_type as fn(&Value) -> String),
        ("responses", response_type),
    ] {
        writeln!(source, "  {section}: {{")?;
        for (name, value) in properties(&components[section]) {
            if !referenced_only || references.contains(&format!("#/components/{section}/{name}")) {
                writeln!(source, "    {}: {};", property_name(name), render(value))?;
            }
        }
        source.push_str("  };\n");
    }
    source.push_str("}\n");
    Ok(source)
}
