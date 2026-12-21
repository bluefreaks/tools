use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::METHODS;

#[derive(Clone, Copy)]
enum Section {
    Headers,
    Parameters,
    Responses,
}

impl Section {
    fn name(self) -> &'static str {
        match self {
            Self::Headers => "headers",
            Self::Parameters => "parameters",
            Self::Responses => "responses",
        }
    }

    fn component_prefix(self, name: &str) -> String {
        match self {
            Self::Responses => format!("R{name}"),
            Self::Headers | Self::Parameters => name
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
                .collect(),
        }
    }
}

struct Slot {
    name: String,
    pointer: String,
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn fields(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn slots(document: &Value, section: Section) -> Vec<Slot> {
    let mut slots = Vec::new();
    for (route, item) in fields(&document["paths"]) {
        for (method, operation) in fields(item) {
            if !METHODS.contains(&method.as_str()) {
                continue;
            }
            let location = format!("/paths/{}/{method}", escape(route));
            if let Section::Parameters = section {
                if let Some(parameters) = operation["parameters"].as_array() {
                    for (index, parameter) in parameters.iter().enumerate() {
                        slots.push(Slot {
                            name: parameter["name"].as_str().unwrap_or_default().into(),
                            pointer: format!("{location}/parameters/{index}"),
                        });
                    }
                }
                continue;
            }
            for (status, response) in fields(&operation["responses"]) {
                let location = format!("{location}/responses/{}", escape(status));
                match section {
                    Section::Responses => slots.push(Slot {
                        name: status.clone(),
                        pointer: location,
                    }),
                    Section::Headers => {
                        for (name, _) in fields(&response["headers"]) {
                            slots.push(Slot {
                                name: name.clone(),
                                pointer: format!("{location}/headers/{}", escape(name)),
                            });
                        }
                    }
                    Section::Parameters => {}
                }
            }
        }
    }
    slots
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut fields: Vec<_> = object.iter().collect();
            fields.sort_unstable_by(|(left, _), (right, _)| {
                left.encode_utf16().cmp(right.encode_utf16())
            });
            Value::Object(
                fields
                    .into_iter()
                    .map(|(name, child)| (name.clone(), canonical(child)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        _ => value.clone(),
    }
}

fn intern(document: &mut Value, section: Section, response_media: &[String]) -> Result<()> {
    let mut by_content = HashMap::<_, usize>::new();
    let mut groups: Vec<(String, Vec<Slot>)> = Vec::new();
    for slot in slots(document, section) {
        let value = document
            .pointer(&slot.pointer)
            .context("missing component location")?;
        if value.get("$ref").is_some() {
            continue;
        }
        ensure!(value.is_object(), "{} must be an object", slot.pointer);
        let key = canonical(value).to_string();
        let index = *by_content.entry(key.clone()).or_insert(groups.len());
        if index == groups.len() {
            groups.push((key, vec![slot]));
        } else {
            groups[index].1.push(slot);
        }
    }
    let mut definitions = Map::new();
    for (key, group) in groups {
        let first = &group[0];
        let value = document
            .pointer(&first.pointer)
            .context("missing component definition")?;
        let forced = matches!(section, Section::Responses)
            && response_media
                .iter()
                .any(|media| value["content"].get(media).is_some());
        if group.len() == 1 && !forced {
            continue;
        }
        let prefix = section.component_prefix(&first.name);
        let digest = format!("{:x}", Sha256::digest(key));
        let name = format!("{prefix}_{}", &digest[..10]);
        let existing = document["components"][section.name()].get(&name);
        ensure!(
            existing.is_none_or(|existing| existing == value) && !definitions.contains_key(&name),
            "duplicate OpenAPI component name {name}"
        );
        definitions.insert(name.clone(), value.clone());
        let reference = json!({"$ref": format!("#/components/{}/{name}", section.name())});
        for slot in group {
            *document
                .pointer_mut(&slot.pointer)
                .context("missing component replacement location")? = reference.clone();
        }
    }
    if !definitions.is_empty() {
        let components = document
            .as_object_mut()
            .context("expected an OpenAPI object")?
            .entry("components")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("expected a components object")?;
        let section = components
            .entry(section.name())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .with_context(|| format!("expected a components/{} object", section.name()))?;
        section.extend(definitions);
    }
    Ok(())
}

pub fn normalize(mut document: Value, response_media: &[String]) -> Result<Value> {
    for section in [Section::Headers, Section::Parameters, Section::Responses] {
        intern(&mut document, section, response_media)?;
    }
    Ok(document)
}
