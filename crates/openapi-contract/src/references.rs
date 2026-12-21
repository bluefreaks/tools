use std::collections::HashSet;

use anyhow::{Context, Result, bail, ensure};
use percent_encoding::percent_decode_str;
use serde_json::Value;

use crate::METHODS;

pub fn pointer<'a>(document: &'a Value, fragment: &str) -> Option<&'a Value> {
    let encoded = fragment.strip_prefix('#')?;
    for (index, _) in encoded.match_indices('%') {
        let digits = encoded.as_bytes().get(index + 1..index + 3)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
    }
    let pointer = percent_decode_str(encoded).decode_utf8().ok()?;
    if pointer
        .match_indices('~')
        .any(|(index, _)| !matches!(pointer.as_bytes().get(index + 1), Some(b'0' | b'1')))
    {
        return None;
    }
    document.pointer(&pointer)
}

fn resolve<'a>(document: &'a Value, mut value: &'a Value) -> Result<&'a Value> {
    let mut seen = HashSet::new();
    while let Some(reference) = value.get("$ref") {
        let reference = reference.as_str().context("expected a string reference")?;
        ensure!(seen.insert(reference), "cyclic reference {reference}");
        value = pointer(document, reference)
            .with_context(|| format!("unresolved local reference {reference}"))?;
    }
    ensure!(value.is_object(), "expected an OpenAPI object");
    Ok(value)
}

fn parameters(document: &Value, value: &mut Value) -> Result<()> {
    if let Some(parameters) = value.get_mut("parameters") {
        for (index, parameter) in parameters
            .as_array_mut()
            .context("expected an array of parameters")?
            .iter_mut()
            .enumerate()
        {
            *parameter = resolve(document, parameter)
                .with_context(|| format!("parameters/{index}"))?
                .clone();
        }
    }
    Ok(())
}

fn responses(document: &Value, value: &mut Value) -> Result<()> {
    if let Some(responses) = value.get_mut("responses") {
        for (status, response) in responses
            .as_object_mut()
            .context("expected an object of responses")?
        {
            *response = resolve(document, response)
                .with_context(|| format!("responses/{status}"))?
                .clone();
            if let Some(headers) = response.get_mut("headers") {
                for (name, header) in headers
                    .as_object_mut()
                    .context("expected an object of response headers")?
                {
                    *header = resolve(document, header)
                        .with_context(|| format!("responses/{status}/headers/{name}"))?
                        .clone();
                }
            }
        }
    }
    Ok(())
}

pub fn expand(document: &Value) -> Result<Value> {
    let mut expanded = document.clone();
    for key in ["paths", "webhooks"] {
        let Some(paths) = expanded.get_mut(key) else {
            continue;
        };
        for (route, item) in paths
            .as_object_mut()
            .with_context(|| format!("expected a {key} object"))?
        {
            if !item.is_object() {
                bail!("expected an object for {key}/{route}");
            }
            parameters(document, item).with_context(|| format!("{key}/{route}"))?;
            for method in METHODS {
                let Some(operation) = item.get_mut(method) else {
                    continue;
                };
                let mut expand_operation = || {
                    ensure!(operation.is_object(), "expected an operation object");
                    parameters(document, operation)?;
                    responses(document, operation)
                };
                expand_operation().with_context(|| format!("{method} {route}"))?;
            }
        }
    }
    Ok(expanded)
}
