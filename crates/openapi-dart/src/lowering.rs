use crate::model::{Definition, Models, camel, identifier, literal};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

pub(crate) type Lowerings = BTreeMap<String, Lowered>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Lowering {
    pub(crate) import_uri: String,
    pub(crate) domain_type: Option<String>,
    #[serde(default)]
    pub(crate) member_overrides: BTreeMap<String, String>,
}

pub(crate) struct Lowered {
    pub(crate) alias: String,
    pub(crate) import_uri: String,
    pub(crate) type_name: String,
    pub(crate) from: String,
    pub(crate) to: String,
    scalar: &'static str,
    entries: Vec<(Value, String)>,
}

pub(crate) fn resolve(
    models: &Models,
    configuration: &BTreeMap<String, Lowering>,
) -> Result<Lowerings> {
    let mut result = BTreeMap::new();
    let mut uris = BTreeMap::new();
    for (name, config) in configuration {
        let Some(Definition::Enum {
            scalar,
            values,
            names,
        }) = models.get(name).map(|model| &model.definition)
        else {
            bail!("lowered enum {name} is not an OpenAPI enum model");
        };
        let domain = config.domain_type.as_deref().unwrap_or(name);
        ensure!(identifier(domain), "invalid lowered enum type {domain}");
        crate::client::valid_uri(&config.import_uri)?;
        let stem = config
            .import_uri
            .rsplit('/')
            .next()
            .and_then(|file| file.strip_suffix(".dart"))
            .with_context(|| format!("lowered enum {name} requires a Dart import"))?;
        ensure!(
            !stem.is_empty()
                && stem
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
            "invalid Dart import stem {stem}"
        );
        let alias = format!("m_{stem}");
        ensure!(
            *uris.entry(alias.clone()).or_insert(&config.import_uri) == &config.import_uri,
            "conflicting lowered import alias {alias}"
        );
        for key in config.member_overrides.keys() {
            ensure!(
                names.contains(key),
                "stale lowered enum value override {name}.{key}"
            );
        }
        let mut seen = BTreeSet::new();
        let mut entries = Vec::new();
        for (value, member) in values.iter().zip(names) {
            let member = config.member_overrides.get(member).unwrap_or(member);
            ensure!(
                identifier(member) && seen.insert(member),
                "invalid or duplicate lowered enum target {name} -> {domain}.{member}"
            );
            entries.push((value.clone(), member.clone()));
        }
        let id = camel(name);
        result.insert(
            name.clone(),
            Lowered {
                import_uri: config.import_uri.clone(),
                type_name: format!("{alias}.{domain}"),
                alias,
                from: format!("{id}FromWire"),
                to: format!("{id}ToWire"),
                scalar,
                entries,
            },
        );
    }
    Ok(result)
}

pub(crate) fn imports(source: &str, lowering: &Lowerings) -> Vec<String> {
    lowering
        .values()
        .filter(|item| source.contains(&format!("{}.", item.alias)))
        .map(|item| (&item.alias, &item.import_uri))
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .map(|(alias, uri)| format!("import '{uri}' as {alias};"))
        .collect()
}

pub(crate) fn source(lowering: &Lowerings) -> Result<Option<String>> {
    if lowering.is_empty() {
        return Ok(None);
    }
    let mut declarations = Vec::new();
    for item in lowering.values() {
        let t = crate::values::scalar_type(item.scalar);
        let domain = &item.type_name;
        let mut out = format!("const {} = <{t}, {domain}>{{\n", item.from);
        for (wire, member) in &item.entries {
            writeln!(out, "{}: {domain}.{member},", literal(wire))?;
        }
        writeln!(out, "}};")?;
        writeln!(out, "const {} = <{domain}, {t}>{{", item.to)?;
        for (wire, member) in &item.entries {
            writeln!(out, "{domain}.{member}: {},", literal(wire))?;
        }
        write!(out, "}};")?;
        declarations.push(out);
    }
    let body = declarations.join("\n\n");
    let imports = imports(&body, lowering).join("\n");
    Ok(Some(format!(
        "{}\n\n{imports}\n\n{body}\n",
        crate::client::GENERATED
    )))
}
