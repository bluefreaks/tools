use anyhow::{Context, Result, anyhow, ensure};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeSet, HashSet},
    fmt::Write,
    fs,
    path::Path,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Contract {
    exclude_tags: Vec<String>,
}

pub(crate) fn generate(
    spec: &Value,
    central_codes: Vec<String>,
    contract: Contract,
    source_dir: &Path,
    exception_import: &str,
    exception_type: &str,
) -> Result<String> {
    let code_pattern = Regex::new(r"^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$")?;
    let identifier = Regex::new(r"^[a-zA-Z][a-zA-Z0-9_]*$")?;
    let schema_ref = Regex::new(r"^#/components/schemas/[A-Za-z][A-Za-z0-9]*$")?;
    ensure!(
        identifier.is_match(exception_type),
        "invalid exception type"
    );
    ensure!(
        !exception_import.is_empty() && !exception_import.contains(['\'', '\\', '$', '\r', '\n']),
        "invalid exception import"
    );
    let schemas = object(&spec["components"]["schemas"], "component schemas")?;
    for schema in schemas.values() {
        object(schema, "component schema")?;
    }
    let known_codes = read_codes(
        &spec["components"]["schemas"]["ProblemCode"]["enum"],
        &code_pattern,
    )?;
    let known: HashSet<_> = known_codes.iter().copied().collect();
    let central: HashSet<_> = central_codes.iter().map(String::as_str).collect();
    ensure!(
        central.len() == central_codes.len(),
        "centrally handled problem codes contain a duplicate"
    );
    for code in &central_codes {
        ensure!(
            code_pattern.is_match(code),
            "invalid central problem code {code}"
        );
        ensure!(
            known.contains(code.as_str()),
            "unknown central problem code {code}"
        );
    }
    let exclusions: HashSet<_> = contract.exclude_tags.iter().map(String::as_str).collect();

    let mut enums = Vec::new();
    for item in object(&spec["paths"], "paths")?.values() {
        for (method, operation) in object(item, "path item")? {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "head" | "options" | "trace"
            ) {
                continue;
            }
            let id = operation["operationId"]
                .as_str()
                .context("missing operationId")?;
            ensure!(identifier.is_match(id), "invalid operationId {id}");
            let responses = object(&operation["responses"], "responses")?;
            let tags = operation["tags"]
                .as_array()
                .context("missing operation tags")?;
            let [tag] = tags.as_slice() else {
                return Err(anyhow!("{id} requires exactly one tag"));
            };
            if exclusions.contains(tag.as_str().context("operation tag must be text")?) {
                continue;
            }
            let mut specific = BTreeSet::new();
            for (status, response) in responses {
                object(response, "response")?;
                if !status.parse::<f64>().is_ok_and(|code| code >= 400.0) {
                    continue;
                }
                let Some(content) = response.get("content") else {
                    continue;
                };
                let schema = &content["application/problem+json"]["schema"];
                let variants = schema["oneOf"]
                    .as_array()
                    .context("missing problem oneOf")?;
                let mappings = object(
                    &schema["discriminator"]["mapping"],
                    "discriminator mappings",
                )?;
                ensure!(
                    schema["discriminator"]["propertyName"].is_string(),
                    "{id} has no problem discriminator property"
                );
                ensure!(
                    !variants.is_empty() && variants.len() == mappings.len(),
                    "{id} has an inconsistent problem discriminator"
                );
                let mut seen = HashSet::new();
                for variant in variants {
                    let reference = variant["$ref"]
                        .as_str()
                        .context("missing problem variant ref")?;
                    ensure!(
                        schema_ref.is_match(reference),
                        "{id} has an invalid problem variant ref"
                    );
                    ensure!(
                        seen.insert(reference),
                        "{id} repeats problem reference {reference}"
                    );
                    let name = reference.trim_start_matches("#/components/schemas/");
                    let variant = schemas
                        .get(name)
                        .with_context(|| format!("{id} references missing problem {name}"))?;
                    let definition = &variant["properties"]["code"];
                    let codes = if let Some(code) = definition
                        .get("const")
                        .and_then(Value::as_str)
                        .filter(|code| code_pattern.is_match(code))
                    {
                        vec![code]
                    } else {
                        read_codes(&definition["enum"], &code_pattern)?
                    };
                    for code in codes {
                        ensure!(
                            mappings.get(code).and_then(Value::as_str) == Some(reference),
                            "{id} maps {code} to the wrong problem schema"
                        );
                        ensure!(
                            known.contains(code),
                            "{id} declares unknown problem code {code}"
                        );
                        if !central.contains(code) {
                            specific.insert(code);
                        }
                    }
                }
            }
            if !specific.is_empty() {
                enums.push((id, specific));
            }
        }
    }
    enums.sort_by(|(left, _), (right, _)| {
        left.to_ascii_lowercase()
            .cmp(&right.to_ascii_lowercase())
            .then_with(|| right.cmp(left))
    });
    check_sources(&enums, source_dir)?;
    Ok(emit(
        &known_codes,
        &enums,
        exception_import,
        exception_type,
    )?)
}

fn object<'a>(value: &'a Value, name: &str) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .with_context(|| format!("{name} must be an object"))
}

fn read_codes<'a>(value: &'a Value, pattern: &Regex) -> Result<Vec<&'a str>> {
    let codes = value
        .as_array()
        .context("problem code enum must be an array")?;
    ensure!(!codes.is_empty(), "problem code enum must not be empty");
    codes
        .iter()
        .map(|code| {
            code.as_str()
                .filter(|code| pattern.is_match(code))
                .with_context(|| format!("invalid problem code {code}"))
        })
        .collect()
}

fn enum_name(id: &str) -> String {
    format!("{}{}Problem", id[..1].to_ascii_uppercase(), &id[1..])
}

fn code_identifier(code: &str) -> String {
    let mut parts = code.split('-');
    let mut name = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        name.push_str(&part[..1].to_ascii_uppercase());
        name.push_str(&part[1..]);
    }
    name
}

fn check_sources(enums: &[(&str, BTreeSet<&str>)], source_dir: &Path) -> Result<()> {
    let member = Regex::new(r"\.(?-u:([a-z]\w*))")?;
    let enum_token = Regex::new(r"(?-u:\b[A-Z]\w*Problem\b)")?;
    let mut called = HashSet::new();
    let mut read = HashSet::new();
    let mut directories = vec![source_dir.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in
            fs::read_dir(&directory).with_context(|| format!("read {}", directory.display()))?
        {
            let entry = entry?;
            let file = entry.path();
            if entry.file_type()?.is_dir() {
                directories.push(file);
            } else if file.extension().is_some_and(|ext| ext == "dart") {
                let source = fs::read_to_string(&file)
                    .with_context(|| format!("read {}", file.display()))?;
                called.extend(
                    member
                        .captures_iter(&source)
                        .map(|capture| capture[1].to_owned()),
                );
                read.extend(
                    enum_token
                        .find_iter(&source)
                        .map(|token| token.as_str().to_owned()),
                );
            }
        }
    }
    let unread: Vec<_> = enums
        .iter()
        .filter(|(id, _)| called.contains(*id) && !read.contains(&enum_name(id)))
        .map(|(id, _)| enum_name(id))
        .collect();
    ensure!(
        unread.is_empty(),
        "{} calls operations without reading their problem codes: {}. Switch on each enum's of(cause) where the caller classifies the failure.",
        source_dir.display(),
        unread.join(", ")
    );
    Ok(())
}

fn emit(
    codes: &[&str],
    enums: &[(&str, BTreeSet<&str>)],
    exception_import: &str,
    exception_type: &str,
) -> Result<String, std::fmt::Error> {
    let mut source = format!(
        "// GENERATED CODE - DO NOT MODIFY BY HAND\n\nimport '{exception_import}' show {exception_type};\n\nabstract final class ProblemCode() {{\n"
    );
    for code in codes {
        writeln!(
            source,
            "  static const {} = '{code}';",
            code_identifier(code)
        )?;
    }
    writeln!(source, "}}\n")?;
    for (id, codes) in enums {
        let name = enum_name(id);
        let values: Vec<_> = codes.iter().map(|code| code_identifier(code)).collect();
        writeln!(source, "enum {name}() {{\n  {};\n", values.join(",\n  "))?;
        write!(source, "  static {name}? of({exception_type} error) => ")?;
        if let [only] = values.as_slice() {
            writeln!(source, "ProblemCode.{only} == error.code ? {only} : null;")?;
        } else {
            writeln!(source, "switch (error.code) {{")?;
            for value in &values {
                writeln!(source, "    ProblemCode.{value} => {value},")?;
            }
            writeln!(source, "    _ => null,\n  }};")?;
        }
        writeln!(source, "}}\n")?;
    }
    if !enums.is_empty() {
        source.pop();
    }
    Ok(source)
}
