use crate::{
    client::{Configuration, GENERATED},
    lowering::{self, Lowerings},
    model::{
        Definition, Field, Kind, Models, Variant, Wire, dart_string, literal, member, pascal,
        snake, symbols,
    },
    values::{self, Patterns},
};
use anyhow::{Result, ensure};
use std::collections::{BTreeMap, HashSet};

const JSON_MAP: &str = "_J";
pub(crate) const LOWERED_FILE: &str = "lowered_enums.dart";

pub(crate) fn emit(
    configuration: &Configuration,
    models: &Models,
    tags: impl IntoIterator<Item = String>,
    lowering: &Lowerings,
) -> Result<BTreeMap<String, String>> {
    let mut groups: BTreeMap<String, Vec<(&str, &Definition)>> = BTreeMap::new();
    for (name, model) in models {
        if lowering.contains_key(name) {
            continue;
        }
        let part = if model.tags.len() == 1 {
            snake(model.tags.first().expect("exactly one tag"))
        } else {
            "shared".to_owned()
        };
        groups
            .entry(part)
            .or_default()
            .push((name, &model.definition));
    }
    for tag in tags {
        groups.entry(snake(&tag)).or_default();
    }
    ensure!(
        !groups.contains_key("lowered_enums"),
        "tag conflicts with {LOWERED_FILE}"
    );
    let shared: HashSet<_> = groups
        .get("shared")
        .into_iter()
        .flatten()
        .flat_map(|(name, definition)| symbols(name, definition))
        .collect();
    let directory = &configuration.model_directory;
    let mut files = BTreeMap::new();
    if let Some(source) = lowering::source(lowering)? {
        files.insert(format!("{directory}/{LOWERED_FILE}"), source);
    }
    for (part, definitions) in &groups {
        if definitions.is_empty() {
            continue;
        }
        let (patterns, prelude) = values::shared_patterns(definitions);
        let emitter = Emitter {
            models,
            patterns: &patterns,
            lowering,
            configuration,
        };
        let body = definitions
            .iter()
            .map(|(name, definition)| emitter.definition(name, definition))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut imports = lowering::imports(&body, lowering);
        if body.contains("wire.") {
            imports.push(format!("import '{}' as wire;", configuration.wire_import));
        }
        if body.contains("lower.") {
            imports.push(format!("import '{LOWERED_FILE}' as lower;"));
        }
        if part != "shared"
            && body
                .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .any(|word| shared.contains(word))
        {
            imports.push("import 'shared.dart';".into());
        }
        let mut header = Vec::new();
        if body.contains(JSON_MAP) {
            header.push(format!("typedef {JSON_MAP} = Map<String, Object?>;"));
        }
        header.extend(prelude);
        let text = [
            GENERATED.into(),
            imports.join("\n"),
            header.join("\n"),
            body,
        ]
        .into_iter()
        .filter(|section| !section.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        files.insert(format!("{directory}/{part}.dart"), format!("{text}\n"));
    }
    Ok(files)
}

struct Emitter<'a> {
    models: &'a Models,
    patterns: &'a Patterns,
    lowering: &'a Lowerings,
    configuration: &'a Configuration,
}

struct Record {
    source: String,
    construct: String,
    guards: Vec<String>,
    uses_reader: bool,
}

struct UnionBranch<'a> {
    base: &'a str,
    discriminator: &'a str,
    tag: &'a str,
}

impl Emitter<'_> {
    fn definition(&self, name: &str, definition: &Definition) -> String {
        match definition {
            Definition::Alias(target) => format!(
                "typedef {name} = {};",
                values::dart_type(target, true, self.lowering)
            ),
            Definition::Record(fields) => self.record(name, fields, None).source,
            Definition::Enum {
                scalar,
                values,
                names,
            } => {
                let items = values
                    .iter()
                    .zip(names)
                    .map(|(value, name)| format!("{name}({})", literal(value)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let t = values::scalar_type(scalar);
                format!(
                    "enum const {name}(final {t} json) implements wire.WireEnum<{t}> {{\n{items},\n}}"
                )
            }
            Definition::Union {
                discriminator,
                variants,
            } => self.union(name, discriminator, variants),
        }
    }

    fn tracked<'a>(&self, field: &'a Field) -> Option<&'a str> {
        let Kind::Ref { name, .. } = &field.wire.kind else {
            return None;
        };
        (field.wire.nullable && self.configuration.reported_fields.get(&field.key) == Some(name))
            .then_some(name)
    }

    fn field_type(&self, field: &Field) -> String {
        let t = values::dart_type(&field.representation(), true, self.lowering);
        if self.tracked(field).is_some() {
            format!("wire.ResponseField<{t}>")
        } else {
            t
        }
    }

    fn signature(&self, fields: &[Field]) -> String {
        let parameters = fields
            .iter()
            .filter(|field| field.literal.is_none())
            .map(|field| {
                let required = if field.required { "required " } else { "" };
                format!(
                    "{required}final {} {}",
                    self.field_type(field),
                    member(&field.key)
                )
            })
            .collect::<Vec<_>>();
        if parameters.is_empty() {
            "()".into()
        } else {
            format!("({{{}}})", parameters.join(", "))
        }
    }

    fn record(&self, name: &str, fields: &[Field], union: Option<UnionBranch<'_>>) -> Record {
        let mut args = Vec::new();
        let mut entries = Vec::new();
        let mut guards = Vec::new();
        let mut value_fields = Vec::new();
        for field in fields {
            let key = dart_string(&field.key);
            if let Some(value) = &field.literal {
                let value = literal(value);
                guards.push(if union.is_some() {
                    format!("json[{key}] == {value}")
                } else {
                    format!("r.expect({key}, {value});")
                });
                entries.push(format!("{key}: {value}"));
                continue;
            }
            value_fields.push(field);
            let field_name = member(&field.key);
            if let Some(tracked) = self.tracked(field) {
                args.push(format!(
                    "{field_name}: r.reportedObj({key}, {tracked}.fromJson)"
                ));
                entries.push(format!(
                    "if ({field_name} case wire.ReportedField(:final value)) {key}: value?.toJson()"
                ));
                continue;
            }
            let decoded = values::decode_field(name, field, self.patterns, self.lowering);
            args.push(format!("{field_name}: {decoded}"));
            let encoded = values::encode(&field.representation(), &field_name, self.lowering);
            let absent = if field.required { "" } else { "?" };
            entries.push(format!("{key}: {absent}{encoded}"));
        }
        if let Some(branch) = &union {
            entries.push(format!(
                "{}: {}",
                dart_string(branch.discriminator),
                dart_string(branch.tag)
            ));
        }
        let uses_reader = !args.is_empty();
        let constructor = format!("const {name}{}", self.signature(fields));
        let construct = format!("{name}({})", args.join(", "));
        let mut members = Vec::new();
        if union.is_none() {
            let factory = if !uses_reader && guards.is_empty() {
                format!("factory {name}.fromJson({JSON_MAP} _) => {construct};")
            } else {
                let name_literal = dart_string(name);
                let guards: String = guards.iter().map(|guard| format!("{guard}\n")).collect();
                format!(
                    "factory {name}.fromJson({JSON_MAP} json) {{\nfinal r = wire.JsonReader(json, {name_literal});\n{guards}return {construct};\n}}"
                )
            };
            members.push(factory);
        }
        members.push(format!(
            "@override\n{JSON_MAP} toJson() => {{{}}};",
            entries.join(", ")
        ));
        let (copy_with, helpers) = self.copy_with(name, &value_fields);
        members.extend(copy_with);
        members.extend(self.equality(name, &value_fields));
        let clause = union.map_or_else(
            || " with wire.WireModel".into(),
            |branch| format!(" extends {}", branch.base),
        );
        let class = format!(
            "final class {constructor}{clause} {{\n{}\n}}",
            members.join("\n")
        );
        let source = std::iter::once(class)
            .chain(helpers)
            .collect::<Vec<_>>()
            .join("\n\n");
        Record {
            source,
            construct,
            guards,
            uses_reader,
        }
    }

    fn is_collection(&self, wire: &Wire) -> bool {
        match &wire.kind {
            Kind::Array { .. } | Kind::Map(_) => true,
            Kind::Ref { name, .. } => matches!(
                self.models.get(name).map(|model| &model.definition),
                Some(Definition::Alias(target)) if self.is_collection(target)
            ),
            _ => false,
        }
    }

    fn is_nullable(&self, wire: &Wire) -> bool {
        wire.nullable
            || match &wire.kind {
                Kind::Ref { name, .. } => matches!(
                    self.models.get(name).map(|model| &model.definition),
                    Some(Definition::Alias(target)) if self.is_nullable(target)
                ),
                _ => false,
            }
    }

    fn equality(&self, name: &str, fields: &[&Field]) -> [String; 2] {
        if fields.is_empty() {
            return [
                format!(
                    "@override\nbool operator ==(Object other) => identical(this, other) || other is {name};"
                ),
                "@override\nint get hashCode => runtimeType.hashCode;".into(),
            ];
        }
        let param = if fields.iter().any(|field| member(&field.key) == "other") {
            "o"
        } else {
            "other"
        };
        let (checks, hashes): (Vec<_>, Vec<_>) = fields
            .iter()
            .map(|field| {
                let m = member(&field.key);
                if self.is_collection(&field.wire) {
                    (
                        format!("wire.deepEquals({m}, {param}.{m})"),
                        format!("wire.deepHash({m})"),
                    )
                } else {
                    (format!("{m} == {param}.{m}"), format!("{m}.hashCode"))
                }
            })
            .unzip();
        let hash = if hashes.len() <= 19 {
            format!("Object.hash(runtimeType, {})", hashes.join(", "))
        } else {
            format!("Object.hashAll([runtimeType, {}])", hashes.join(", "))
        };
        [
            format!(
                "@override\nbool operator ==(Object {param}) => identical(this, {param}) || ({param} is {name} && {});",
                checks.join(" && ")
            ),
            format!("@override\nint get hashCode => {hash};"),
        ]
    }

    fn copy_with(&self, name: &str, fields: &[&Field]) -> (Option<String>, Vec<String>) {
        if fields.is_empty() {
            return (None, Vec::new());
        }
        if !fields
            .iter()
            .any(|field| self.is_nullable(&field.representation()))
        {
            let (params, assigns): (Vec<_>, Vec<_>) = fields
                .iter()
                .map(|field| {
                    let t = values::dart_type(&field.wire, false, self.lowering);
                    let m = member(&field.key);
                    (format!("{t}? {m}"), format!("{m}: {m} ?? this.{m}"))
                })
                .unzip();
            return (
                Some(format!(
                    "{name} copyWith({{{}}}) => {name}({});",
                    params.join(", "),
                    assigns.join(", ")
                )),
                Vec::new(),
            );
        }
        let iface = format!("${name}CopyWith");
        let implementation = format!("_${name}CopyWithImpl");
        let mut iface_params = Vec::new();
        let mut impl_params = Vec::new();
        let mut assigns = Vec::new();
        for field in fields {
            let t = self.field_type(field);
            let m = member(&field.key);
            iface_params.push(format!("{t} {m}"));
            impl_params.push(format!("Object? {m} = wire.unset"));
            assigns.push(format!(
                "{m}: identical({m}, wire.unset) ? _v.{m} : {m} as {t}"
            ));
        }
        let helpers = vec![
            format!(
                "abstract interface class {iface} {{\n{name} call({{{}}});\n}}",
                iface_params.join(", ")
            ),
            format!(
                "final class {implementation}(final {name} _v) implements {iface} {{\n@override\n{name} call({{{}}}) => {name}({});\n}}",
                impl_params.join(", "),
                assigns.join(", ")
            ),
        ];
        (
            Some(format!("{iface} get copyWith => {implementation}(this);")),
            helpers,
        )
    }

    fn union(&self, name: &str, discriminator: &str, variants: &[Variant]) -> String {
        let mut branches = Vec::new();
        let mut records = Vec::new();
        let mut uses_reader = false;
        for variant in variants {
            let tag = &variant.tag;
            let record = self.record(
                &format!("{name}{}", pascal(tag)),
                &variant.fields,
                Some(UnionBranch {
                    base: name,
                    discriminator,
                    tag,
                }),
            );
            let when = if record.guards.is_empty() {
                String::new()
            } else {
                format!(" when {}", record.guards.join(" && "))
            };
            branches.push(format!(
                "{}{when} => {},",
                dart_string(tag),
                record.construct
            ));
            uses_reader |= record.uses_reader;
            records.push(record.source);
        }
        let mut body = Vec::new();
        for field in variants
            .first()
            .into_iter()
            .flat_map(|variant| &variant.fields)
        {
            if field.literal.is_some() {
                continue;
            }
            let t = values::dart_type(&field.wire, false, self.lowering);
            let others: Vec<_> = variants
                .iter()
                .flat_map(|variant| &variant.fields)
                .filter(|other| {
                    other.literal.is_none()
                        && other.key == field.key
                        && values::dart_type(&other.wire, false, self.lowering) == t
                })
                .collect();
            if others.len() == variants.len() {
                let nullable = if others
                    .iter()
                    .any(|candidate| candidate.representation().nullable)
                {
                    "?"
                } else {
                    ""
                };
                body.push(format!("{t}{nullable} get {};", member(&field.key)));
            }
        }
        let key = dart_string(discriminator);
        let path = dart_string(&format!("{name}.{discriminator}"));
        let dispatch = format!(
            "switch (json[{key}]) {{\n{}\n_ => wire.unreadable({path}),\n}}",
            branches.join("\n")
        );
        let factory = if uses_reader {
            let name_literal = dart_string(name);
            format!(
                "factory {name}.fromJson({JSON_MAP} json) {{\nfinal r = wire.JsonReader(json, {name_literal});\nreturn {dispatch};\n}}"
            )
        } else {
            format!("factory {name}.fromJson({JSON_MAP} json) => {dispatch};")
        };
        body.push(factory);
        format!(
            "sealed class const {name}() with wire.WireModel {{\n{}\n}}\n\n{}",
            body.join("\n"),
            records.join("\n\n")
        )
    }
}
