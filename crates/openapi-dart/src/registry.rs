use crate::model::Model;
use crate::model::{
    BUILTINS, Definition, Field, INHERITED, Kind, Models, NULLABLE_ANNOTATIONS, Object,
    OptionalField, REF_PREFIX, Variant, Wire, contains_word, identifier, keys, member, object,
    pascal, pointer, symbols, text,
};
use crate::schema_checks::{enumeration, is_finite, validate_object, validate_size};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

pub(crate) fn schema(value: &Value, at: &str) -> Result<Object> {
    let mut raw = object(value, at)?.clone();
    if let Some(description) = raw.shift_remove("description") {
        text(&description, &pointer(at, "description"))?;
    }
    Ok(raw)
}

fn component_at(name: &str) -> String {
    pointer("/components/schemas", name)
}

pub(crate) struct Registry<'a> {
    pub(crate) models: Models,
    schemas: &'a Object,
    optional: &'a [OptionalField],
    owners: HashMap<String, String>,
    seen: HashMap<(String, String, bool), Option<Wire>>,
}

#[derive(Clone)]
struct Site<'a> {
    at: String,
    name: String,
    tag: &'a str,
    request: bool,
}

impl Site<'_> {
    fn child(&self, at: String, name: String) -> Self {
        Self {
            at,
            name,
            ..self.clone()
        }
    }
}

impl<'a> Registry<'a> {
    pub(crate) fn new(schemas: &'a Object, optional: &'a [OptionalField]) -> Self {
        Self {
            models: Models::new(),
            schemas,
            optional,
            owners: HashMap::new(),
            seen: HashMap::new(),
        }
    }

    pub(crate) fn preload(&mut self, name: &str, tag: &str) -> Result<()> {
        let reference = serde_json::json!({"$ref": format!("{REF_PREFIX}{name}")});
        self.read(&reference, &component_at(name), name, tag, false)?;
        Ok(())
    }

    pub(crate) fn read(
        &mut self,
        value: &Value,
        at: &str,
        name: &str,
        tag: &str,
        request: bool,
    ) -> Result<Wire> {
        self.wire(
            schema(value, at)?,
            Site {
                at: at.into(),
                name: name.into(),
                tag,
                request,
            },
        )
    }

    fn resolve_reference(&self, raw: &Object, at: &str) -> Result<(String, String, Object)> {
        keys(raw, "$ref", at)?;
        let name = raw
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix(REF_PREFIX))
            .filter(|name| identifier(name))
            .with_context(|| format!("{at}/$ref: expected a component schema reference"))?;
        let value = self
            .schemas
            .get(name)
            .with_context(|| format!("{at}/$ref: unresolved schema {name}"))?;
        let source = component_at(name);
        Ok((name.into(), source.clone(), schema(value, &source)?))
    }

    fn component(&mut self, raw: &Object, site: Site<'_>) -> Result<Wire> {
        let (name, at, raw) = self.resolve_reference(raw, &site.at)?;
        let key = (name.clone(), site.tag.to_owned(), site.request);
        if let Some(known) = self.seen.get(&key) {
            return known
                .clone()
                .with_context(|| format!("{}/$ref: recursive schema", site.at));
        }
        self.seen.insert(key.clone(), None);
        let target_site = site.child(at, name.clone());
        let target = self.wire(raw, target_site.clone())?;
        if !matches!(&target.kind, Kind::Ref { name: target, .. } if target == &name) {
            self.register(target_site, Definition::Alias(target.clone()))?;
        }
        self.seen.insert(key, Some(target.clone()));
        Ok(target)
    }

    fn register(&mut self, site: Site<'_>, definition: Definition) -> Result<Wire> {
        let name = site.name;
        let enumeration = matches!(definition, Definition::Enum { .. });
        for symbol in symbols(&name, &definition) {
            ensure!(
                !contains_word(BUILTINS, &symbol)
                    && !contains_word(crate::model::KEYWORDS, &symbol)
                    && self.owners.entry(symbol).or_insert_with(|| name.clone()) == &name,
                "{}: conflicting model name {name}",
                site.at
            );
        }
        match self.models.entry(name.clone()) {
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let model = entry.get_mut();
                ensure!(
                    model.definition == definition,
                    "{}: inconsistent schema {name}",
                    site.at
                );
                model.tags.insert(site.tag.to_owned());
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(Model {
                    definition,
                    tags: BTreeSet::from([site.tag.to_owned()]),
                });
            }
        }
        Ok(Wire::new(Kind::Ref { name, enumeration }))
    }

    fn wire(&mut self, mut raw: Object, site: Site<'_>) -> Result<Wire> {
        if raw.contains_key("$ref") {
            return self.component(&raw, site);
        }
        if raw.contains_key("oneOf") {
            return self.union(&raw, site);
        }
        if let Some(any) = raw.get("anyOf") {
            keys(&raw, &format!("anyOf {NULLABLE_ANNOTATIONS}"), &site.at)?;
            let at = pointer(&site.at, "anyOf");
            let [payload, null] = any.as_array().map(Vec::as_slice).unwrap_or_default() else {
                bail!("{at}: expected two nullable branches");
            };
            ensure!(
                *null == serde_json::json!({"type":"null"}),
                "{at}/1: expected null schema"
            );
            return self
                .wire(
                    schema(payload, &at)?,
                    site.child(pointer(&at, "0"), site.name.clone()),
                )
                .map(|wire| wire.with_nullable(true));
        }
        if let Some(Value::Array(types)) = raw.get("type") {
            let non_null: Vec<_> = types
                .iter()
                .filter(|value| value.as_str() != Some("null"))
                .collect();
            ensure!(
                types.len() == 2 && non_null.len() == 1 && !raw.contains_key("enum"),
                "{}/type: expected nullable non-enum type",
                site.at
            );
            raw.insert("type".to_owned(), non_null[0].clone());
            return self.wire(raw, site).map(|wire| wire.with_nullable(true));
        }
        if raw.contains_key("enum") {
            let definition = enumeration(raw, &site.at)?;
            return self.register(site, definition);
        }
        let kind = raw.shift_remove("type");
        match kind.as_ref().and_then(Value::as_str) {
            Some("object") => self.record_or_map(&raw, site),
            Some("array") => self.array(&mut raw, site),
            Some("string") => {
                let format = raw.shift_remove("format");
                keys(&raw, "pattern minLength maxLength", &site.at)?;
                validate_size(&raw, "minLength maxLength", &site.at)?;
                if let Some(pattern) = raw.get("pattern") {
                    let pattern = text(pattern, &format!("{}/pattern", site.at))?;
                    regress::Regex::with_flags(pattern, "u")
                        .with_context(|| format!("{}/pattern: invalid Unicode regex", site.at))?;
                }
                let kind = match format
                    .as_ref()
                    .map(|value| text(value, &site.at))
                    .transpose()?
                {
                    None => "string",
                    Some("binary") if raw.is_empty() => "binary",
                    Some("date-time") => "date-time",
                    Some("uuid") => {
                        raw.insert("uuid".into(), Value::Bool(true));
                        "string"
                    }
                    _ => bail!("{}/format: unsupported string format", site.at),
                };
                Ok(Wire::new(Kind::Scalar(kind, raw)))
            }
            Some("integer" | "number") => {
                keys(
                    &raw,
                    "minimum maximum exclusiveMinimum exclusiveMaximum",
                    &site.at,
                )?;
                let mut limits = Object::new();
                for key in ["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"] {
                    if let Some(value) = raw.get(key) {
                        ensure!(
                            is_finite(value),
                            "{}/{key}: expected a finite number",
                            site.at
                        );
                        limits.insert(key.into(), value.clone());
                    }
                }
                let scalar = if kind == Some(Value::String("integer".into())) {
                    "integer"
                } else {
                    "number"
                };
                Ok(Wire::new(Kind::Scalar(scalar, limits)))
            }
            Some("boolean") => {
                keys(&raw, "", &site.at)?;
                Ok(Wire::scalar("boolean"))
            }
            _ => bail!("{}/type: unsupported schema type", site.at),
        }
    }

    fn json_wire(&mut self, raw: Object, site: Site<'_>) -> Result<Wire> {
        let wire = self.wire(raw, site.clone())?;
        ensure!(
            !matches!(wire.kind, Kind::Scalar("binary", _)),
            "{}: binary in JSON",
            site.at
        );
        Ok(wire)
    }

    fn array(&mut self, raw: &mut Object, site: Site<'_>) -> Result<Wire> {
        keys(
            raw,
            "items minItems maxItems uniqueItems x-listed-items",
            &site.at,
        )?;
        validate_size(raw, "minItems maxItems", &site.at)?;
        let at = pointer(&site.at, "items");
        let raw_item = schema(&raw.shift_remove("items").unwrap_or_default(), &at)?;
        let name = match (
            raw_item.contains_key("oneOf"),
            site.at == component_at(&site.name),
        ) {
            (true, _) => format!("{}Union", site.name),
            (_, true) => format!("{}Item", site.name),
            _ => site.name.clone(),
        };
        let item = self.json_wire(raw_item, site.child(at, name))?;
        let listed = raw.shift_remove("x-listed-items");
        ensure!(
            listed.is_none() || listed == Some(Value::Bool(true)),
            "{}/x-listed-items: expected true",
            site.at
        );
        let listed = listed.is_some();
        if listed {
            let object = match &item.kind {
                Kind::Ref { name, .. } => matches!(
                    self.models.get(name).map(|model| &model.definition),
                    Some(Definition::Record(_) | Definition::Union { .. })
                ),
                _ => false,
            };
            ensure!(
                !item.nullable && object,
                "{}/x-listed-items: expected object items",
                site.at
            );
        }
        ensure!(
            raw.get("uniqueItems").is_none_or(Value::is_boolean),
            "{}/uniqueItems: expected boolean",
            site.at
        );
        Ok(Wire::new(Kind::Array {
            item: Box::new(item),
            listed,
            limits: raw.clone(),
        }))
    }

    fn record_or_map(&mut self, raw: &Object, site: Site<'_>) -> Result<Wire> {
        validate_object(raw, &site.at)?;
        let additional = raw.get("additionalProperties");
        if raw.contains_key("properties")
            || raw.contains_key("required")
            || additional == Some(&Value::Bool(false))
        {
            ensure!(
                additional.is_none() || additional == Some(&Value::Bool(false)),
                "{}/additionalProperties: expected false",
                site.at
            );
            let fields = self.fields(raw, &site)?;
            return self.register(site, Definition::Record(fields));
        }
        let item = if let Some(rule) = additional.filter(|value| **value != Value::Bool(true)) {
            let at = pointer(&site.at, "additionalProperties");
            let child = site.child(at.clone(), format!("{}Value", site.name));
            Some(Box::new(self.json_wire(schema(rule, &at)?, child)?))
        } else {
            None
        };
        Ok(Wire::new(Kind::Map(item)))
    }

    fn fields(&mut self, raw: &Object, site: &Site<'_>) -> Result<Vec<Field>> {
        let empty = Object::new();
        let properties = raw
            .get("properties")
            .map(|value| object(value, &site.at))
            .transpose()?
            .unwrap_or(&empty);
        let required = raw
            .get("required")
            .map(|value| {
                value
                    .as_array()
                    .with_context(|| format!("{}/required: expected array", site.at))
            })
            .transpose()?;
        if let Some(required) = required {
            for key in required {
                ensure!(
                    key.as_str().is_some_and(|key| properties.contains_key(key)),
                    "{}/required: unknown field {key}",
                    site.at
                );
            }
        }
        let mut members = HashSet::new();
        let mut fields = Vec::new();
        for (key, value) in properties {
            let at = pointer(&pointer(&site.at, "properties"), key);
            let member = member(key);
            ensure!(
                identifier(key) && !contains_word(INHERITED, &member) && members.insert(member),
                "{at}: invalid field"
            );
            let raw = schema(value, &at)?;
            let required =
                required.is_some_and(|keys| keys.iter().any(|name| name.as_str() == Some(key)))
                    && !self.optional.iter().any(|rule| {
                        rule.field == *key && properties.contains_key(&rule.when_sibling)
                    });
            let (wire, literal) = if required
                && raw
                    .get("enum")
                    .and_then(Value::as_array)
                    .is_some_and(|values| values.len() == 1)
            {
                let Definition::Enum { scalar, values, .. } = enumeration(raw, &at)? else {
                    unreachable!("enumeration always returns an enum")
                };
                (Wire::scalar(scalar), values.into_iter().next())
            } else {
                let suffix = if raw.contains_key("oneOf") {
                    "Union"
                } else {
                    ""
                };
                let name = format!("{}{}{suffix}", site.name, pascal(key));
                (self.json_wire(raw, site.child(at, name))?, None)
            };
            fields.push(Field {
                key: key.clone(),
                wire,
                required,
                literal,
            });
        }
        Ok(fields)
    }

    fn union(&mut self, raw: &Object, site: Site<'_>) -> Result<Wire> {
        keys(raw, "oneOf discriminator", &site.at)?;
        let at = pointer(&site.at, "oneOf");
        let branches = raw
            .get("oneOf")
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
            .with_context(|| format!("{at}: expected branches"))?;
        let discriminator = object(raw.get("discriminator").unwrap_or(&Value::Null), &site.at)?;
        keys(discriminator, "propertyName mapping", &site.at)?;
        let property = discriminator
            .get("propertyName")
            .and_then(Value::as_str)
            .context("missing discriminator propertyName")?;
        let mapping = object(
            discriminator.get("mapping").unwrap_or(&Value::Null),
            &site.at,
        )?;
        let mut variants = Vec::new();
        let mut names = HashSet::new();
        let mut members = HashSet::new();
        for (index, branch) in branches.iter().enumerate() {
            let branch_at = pointer(&at, index.to_string());
            let raw = object(branch, &branch_at)?;
            let (name, target_at, mut target) = self.resolve_reference(raw, &branch_at)?;
            ensure!(
                target.shift_remove("type") == Some(Value::String("object".into())),
                "{target_at}: expected union object"
            );
            ensure!(
                target
                    .get("additionalProperties")
                    .is_none_or(|value| *value == Value::Bool(false)),
                "{target_at}: invalid union additionalProperties"
            );
            validate_object(&target, &target_at)?;
            let mut fields = self.fields(&target, &site.child(target_at, name))?;
            let index = fields
                .iter()
                .position(|field| field.key == property)
                .with_context(|| format!("{branch_at}: missing discriminator field"))?;
            let tag = fields
                .remove(index)
                .literal
                .and_then(|value| value.as_str().map(str::to_owned))
                .ok_or_else(|| anyhow!("{branch_at}: discriminator needs a string enum value"))?;
            ensure!(
                tag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                    && tag
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                    && mapping.get(&tag) == raw.get("$ref")
                    && names.insert(pascal(&tag))
                    && members.insert(member(&tag)),
                "{branch_at}: inconsistent discriminator {tag}"
            );
            variants.push(Variant { tag, fields });
        }
        ensure!(
            mapping.len() == variants.len(),
            "{}: inconsistent discriminator mapping",
            site.at
        );
        self.register(
            site,
            Definition::Union {
                discriminator: property.into(),
                variants,
            },
        )
    }
}
