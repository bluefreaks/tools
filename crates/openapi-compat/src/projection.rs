use std::collections::HashSet;

use serde::Deserialize;
use serde_json::Value;

use crate::model::{contains, entries, has, values};
use crate::operation::Decoder;
use crate::schema::{COMPONENT, component};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Filter {
    pub extension: String,
    pub parameter: String,
    pub operations: Vec<String>,
    pub input: Input,
    pub root: String,
    pub targets: Vec<Target>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", deny_unknown_fields, rename_all = "camelCase")]
pub enum Input {
    Decoder,
    ArrayItemEnum { component: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Target {
    path: Vec<Step>,
    selection: Selection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Step {
    property: String,
    component: Option<String>,
    #[serde(default)]
    items: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", deny_unknown_fields, rename_all = "camelCase")]
pub enum Selection {
    Union {
        discriminator: String,
    },
    ArrayItemEnum {
        #[serde(rename = "itemComponent")]
        item_component: String,
        property: String,
        #[serde(rename = "valueComponent")]
        value_component: String,
    },
}

fn named<'a>(doc: &'a Value, node: &Value, name: &str) -> Option<&'a Value> {
    let reference = node["$ref"].as_str()?;
    if node.as_object()?.len() != 1 || reference.strip_prefix(COMPONENT)? != name {
        return None;
    }
    component(doc, reference)
}

fn query<'a>(params: &[&'a Value], name: &str) -> Option<&'a Value> {
    let mut matched = params
        .iter()
        .filter(|p| p["in"] == "query" && p["name"] == name);
    let param = matched.next()?;
    let schema = &param["schema"];
    (matched.next().is_none()
        && param["required"] == true
        && schema["type"] == "array"
        && schema["minItems"].as_f64() == Some(1.0))
    .then_some(schema)
}

pub struct Query<'a> {
    pub params: &'a [&'a Value],
    pub document: &'a Value,
}

pub fn narrow(
    filters: &[Filter],
    decoder: &Decoder,
    label: &str,
    operation: &Value,
    client: Query<'_>,
    server: Query<'_>,
    schema: &Value,
) -> Option<Value> {
    let filter = filters.iter().find(|f| {
        f.operations.iter().any(|op| op == label) && operation[&f.extension] == f.parameter
    })?;
    let before = query(client.params, &filter.parameter)?;
    query(server.params, &filter.parameter)?;
    let owned;
    let allowed = match &filter.input {
        Input::Decoder => decoder.response_filters.get(&filter.parameter)?,
        Input::ArrayItemEnum { component } => {
            owned = values(&named(client.document, &before["items"], component)?["enum"])
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            &owned
        }
    };
    let allowed: HashSet<_> = allowed.iter().map(String::as_str).collect();
    let original = named(server.document, schema, &filter.root)?;
    let mut result = original.clone();
    for target in &filter.targets {
        apply(
            server.document,
            &mut result,
            &target.path,
            &target.selection,
            &allowed,
        )?;
    }
    Some(result)
}

fn apply(
    doc: &Value,
    node: &mut Value,
    steps: &[Step],
    selection: &Selection,
    allowed: &HashSet<&str>,
) -> Option<()> {
    let Some((step, rest)) = steps.split_first() else {
        return select(doc, node, selection, allowed);
    };
    let child = node["properties"].get_mut(&step.property)?;
    let reference = if step.items && child["type"] == "array" {
        child.get_mut("items")?
    } else if step.items {
        return None;
    } else {
        child
    };
    if let Some(name) = step.component.as_deref() {
        *reference = named(doc, reference, name)?.clone();
    } else if has(reference, "$ref") || !reference.is_object() {
        return None;
    }
    apply(doc, reference, rest, selection, allowed)
}

fn select(
    doc: &Value,
    node: &mut Value,
    selection: &Selection,
    allowed: &HashSet<&str>,
) -> Option<()> {
    match selection {
        Selection::Union { discriminator } => {
            let mapping = node["discriminator"]["mapping"].as_object()?;
            let members = node["oneOf"].as_array()?;
            if node["discriminator"]["propertyName"] != *discriminator
                || mapping.len() != members.len()
            {
                return None;
            }
            let mut seen = HashSet::new();
            let mut selected = Vec::new();
            for member in members {
                let reference = member["$ref"].as_str()?;
                let name = reference.strip_prefix(COMPONENT)?;
                let resolved = named(doc, member, name)?;
                let [tag] = values(&resolved["properties"][discriminator]["enum"]) else {
                    return None;
                };
                let tag = tag.as_str()?;
                if !contains(&resolved["required"], discriminator)
                    || mapping.get(tag)?.as_str()? != reference
                    || !seen.insert(tag)
                {
                    return None;
                }
                if allowed.contains(tag) {
                    selected.push(member.clone());
                }
            }
            if selected.is_empty() {
                return None;
            }
            let mapping = entries(&node["discriminator"]["mapping"])
                .filter(|(tag, _)| allowed.contains(tag.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            node["oneOf"] = Value::Array(selected);
            node["discriminator"]["mapping"] = Value::Object(mapping);
        }
        Selection::ArrayItemEnum {
            item_component,
            property,
            value_component,
        } => {
            if node["type"] != "array" {
                return None;
            }
            let mut item = named(doc, &node["items"], item_component)?.clone();
            let mut value = named(doc, &item["properties"][property], value_component)?.clone();
            let before = value["enum"].as_array()?;
            if node["maxItems"].as_f64()? != before.len() as f64
                || !before.iter().all(Value::is_string)
            {
                return None;
            }
            let selected: Vec<_> = before
                .iter()
                .filter(|value| value.as_str().is_some_and(|s| allowed.contains(s)))
                .cloned()
                .collect();
            if selected.is_empty() {
                return None;
            }
            node["maxItems"] = Value::from(selected.len());
            value["enum"] = Value::Array(selected);
            item["properties"][property] = value;
            node["items"] = item;
        }
    }
    Some(())
}
