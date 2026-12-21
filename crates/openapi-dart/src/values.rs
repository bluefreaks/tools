use crate::{
    lowering::Lowerings,
    model::{Definition, Field, Kind, Object, Wire, dart_string, literal},
};
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write};

pub(crate) type Patterns = BTreeMap<String, String>;

const ISO_UTC_DATETIME: &str = r"^[0-9]{4}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])T(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]{1,6})?(?:Z|\+00:00)$";
const UUID_STANDARD: &str = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|[fF]{8}-[fF]{4}-[fF]{4}-[fF]{4}-[fF]{12})$";
const UUID_V7: &str =
    "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-7[0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12})$";

fn pattern(facets: &Object) -> Option<&str> {
    facets.get("pattern").and_then(Value::as_str)
}

fn size(facets: &Object, key: &str) -> Option<u64> {
    facets.get(key).and_then(Value::as_u64)
}

fn standard_uuid(facets: &Object) -> bool {
    facets.get("uuid") == Some(&Value::Bool(true))
        && pattern(facets) == Some(UUID_STANDARD)
        && !facets.contains_key("minLength")
        && size(facets, "maxLength").is_none_or(|max| max >= 36)
}

pub(crate) fn shared_pattern(wire: &Wire) -> Option<&str> {
    match &wire.kind {
        Kind::Scalar("string", facets) if !standard_uuid(facets) => pattern(facets),
        Kind::Scalar("date-time", facets) => {
            pattern(facets).filter(|pattern| *pattern != ISO_UTC_DATETIME)
        }
        Kind::Array {
            item,
            listed: false,
            ..
        }
        | Kind::Map(Some(item)) => shared_pattern(item),
        _ => None,
    }
}

pub(crate) fn scalar_type(scalar: &str) -> &'static str {
    match scalar {
        "string" => "String",
        "boolean" => "bool",
        "integer" => "int",
        "number" => "num",
        "date-time" => "DateTime",
        "binary" => "List<int>",
        _ => unreachable!("unknown wire scalar kind"),
    }
}

pub(crate) fn dart_type(wire: &Wire, nullable: bool, lowering: &Lowerings) -> String {
    let mut ty = match &wire.kind {
        Kind::Scalar(scalar, _) => scalar_type(scalar).into(),
        Kind::Ref { name, .. } => lowering
            .get(name)
            .map_or_else(|| name.clone(), |item| item.type_name.clone()),
        Kind::Map(item) => format!(
            "Map<String, {}>",
            item.as_ref().map_or_else(
                || "Object?".to_owned(),
                |item| dart_type(item, true, lowering)
            )
        ),
        Kind::Array { listed: true, .. } => "List<wire.Listed<Map<String, Object?>>>".into(),
        Kind::Array { item, .. } => format!("List<{}>", dart_type(item, true, lowering)),
    };
    if nullable && wire.nullable {
        ty.push('?');
    }
    ty
}

fn options<'a>(
    facets: &Object,
    names: impl IntoIterator<Item = (&'a str, &'a str)>,
    patterns: &Patterns,
) -> String {
    let mut result = String::new();
    for (key, parameter) in names {
        if let Some(value) = facets.get(key) {
            let value = if key == "pattern" {
                value
                    .as_str()
                    .and_then(|pattern| patterns.get(pattern))
                    .cloned()
                    .unwrap_or_else(|| literal(value))
            } else {
                literal(value)
            };
            write!(result, ", {parameter}: {value}").expect("write to string");
        }
    }
    result
}

fn string_options(
    facets: &Object,
    patterns: &Patterns,
    names: [(&str, &str); 4],
    date: bool,
) -> String {
    let mut facets = facets.clone();
    if date {
        if pattern(&facets) == Some(ISO_UTC_DATETIME) {
            facets.shift_remove("pattern");
        }
        if size(&facets, "maxLength").is_some_and(|n| n >= 32) {
            facets.shift_remove("maxLength");
        }
    } else if pattern(&facets) == Some(UUID_V7) {
        facets.shift_remove("uuid");
        if size(&facets, "minLength").is_none_or(|n| n <= 36) {
            facets.shift_remove("minLength");
        }
        if size(&facets, "maxLength").is_none_or(|n| n >= 36) {
            facets.shift_remove("maxLength");
        }
    }
    options(&facets, names, patterns)
}

const STRING_OPTIONS: [(&str, &str); 4] = [
    ("pattern", "pattern"),
    ("uuid", "uuid"),
    ("minLength", "minLength"),
    ("maxLength", "maxLength"),
];
const ARRAY_OPTIONS: [(&str, &str); 3] = [
    ("minItems", "minItems"),
    ("maxItems", "maxItems"),
    ("uniqueItems", "uniqueItems"),
];

fn item_decoder(wire: &Wire, patterns: &Patterns, lowering: &Lowerings) -> String {
    if !wire.nullable
        && matches!(&wire.kind, Kind::Scalar("string", facets) if standard_uuid(facets))
    {
        return "wire.uuidOf".into();
    }
    format!(
        "(item, at) => {}",
        decode(wire, "item", "at", patterns, lowering)
    )
}

pub(crate) fn decode(
    wire: &Wire,
    value: &str,
    path: &str,
    patterns: &Patterns,
    lowering: &Lowerings,
) -> String {
    if wire.nullable {
        let expression = decode(
            &wire.with_nullable(false),
            "element",
            path,
            patterns,
            lowering,
        );
        return format!("wire.nullableOf({value}, (element) => {expression})");
    }
    let args = format!("{value}, {path}");
    match &wire.kind {
        Kind::Ref {
            name,
            enumeration: true,
        } => {
            if let Some(lowered) = lowering.get(name) {
                format!("wire.enumOf({args}, lower.{})", lowered.from)
            } else {
                format!("wire.enumValuesOf({args}, {name}.values)")
            }
        }
        Kind::Ref { name, .. } => format!("wire.objOf({args}, {name}.fromJson)"),
        Kind::Map(None) => format!("wire.objectOf({args})"),
        Kind::Map(Some(item)) => format!(
            "wire.mapOf({args}, {})",
            item_decoder(item, patterns, lowering)
        ),
        Kind::Array {
            item,
            listed,
            limits,
        } => {
            let options = options(limits, ARRAY_OPTIONS, patterns);
            if *listed {
                format!("wire.listedItemsOf({args}{options})")
            } else {
                let ty = dart_type(item, true, lowering);
                let decode = item_decoder(item, patterns, lowering);
                format!("wire.listOf<{ty}>({args}, {decode}{options})")
            }
        }
        Kind::Scalar("string", facets) if standard_uuid(facets) => format!("wire.uuidOf({args})"),
        Kind::Scalar("date-time", facets) => {
            let limits = string_options(facets, patterns, STRING_OPTIONS, true);
            let text = if limits.is_empty() {
                value.into()
            } else {
                format!("wire.stringOf({args}{limits})")
            };
            format!("wire.dateTimeOf({text}, {path})")
        }
        Kind::Scalar("string", facets) => {
            let limits = string_options(facets, patterns, STRING_OPTIONS, false);
            format!("wire.stringOf({args}{limits})")
        }
        Kind::Scalar(scalar, facets) => {
            let limits = options(
                facets,
                facets.keys().map(|key| (key.as_str(), key.as_str())),
                patterns,
            );
            format!("wire.{scalar}Of({args}{limits})")
        }
    }
}

fn number_reader(facets: &Object, patterns: &Patterns) -> String {
    options(
        facets,
        [
            ("minimum", "min"),
            ("maximum", "max"),
            ("exclusiveMinimum", "exMin"),
            ("exclusiveMaximum", "exMax"),
        ],
        patterns,
    )
}

fn string_reader(facets: &Object, patterns: &Patterns, min: &str, max: &str) -> String {
    string_options(
        facets,
        patterns,
        [
            ("pattern", "pat"),
            ("uuid", "uuid"),
            ("minLength", min),
            ("maxLength", max),
        ],
        false,
    )
}

fn direct_reader(
    key: &str,
    prefix: &str,
    wire: &Wire,
    patterns: &Patterns,
    lowering: &Lowerings,
) -> Option<String> {
    let call = |base: &str, suffix: &str, args: &str| {
        let name = if prefix.is_empty() {
            base.to_owned()
        } else {
            format!("{prefix}{suffix}")
        };
        format!("r.{name}({key}{args})")
    };
    Some(match &wire.kind {
        Kind::Scalar("string", facets) if standard_uuid(facets) => call("uuid", "Uuid", ""),
        Kind::Scalar("string", facets) => {
            call("str", "Str", &string_reader(facets, patterns, "min", "max"))
        }
        Kind::Scalar("boolean", _) => call("boolVal", "Bool", ""),
        Kind::Scalar("integer", facets) => call("intVal", "Int", &number_reader(facets, patterns)),
        Kind::Scalar("number", facets) if prefix.is_empty() => {
            call("numVal", "Num", &number_reader(facets, patterns))
        }
        Kind::Scalar("date-time", facets)
            if string_options(facets, patterns, STRING_OPTIONS, true).is_empty() =>
        {
            call("dateTime", "DateTime", "")
        }
        Kind::Ref {
            name,
            enumeration: true,
        } => {
            if let Some(item) = lowering.get(name) {
                call("enMap", "EnMap", &format!(", lower.{}", item.from))
            } else {
                call("en", "En", &format!(", {name}.values"))
            }
        }
        Kind::Ref { name, .. } => call("obj", "Obj", &format!(", {name}.fromJson")),
        _ => return None,
    })
}

fn collection_reader(
    key: &str,
    wire: &Wire,
    patterns: &Patterns,
    lowering: &Lowerings,
) -> Option<String> {
    Some(match &wire.kind {
        Kind::Array {
            item,
            listed,
            limits,
        } => {
            let mut options = options(limits, [("minItems", "min"), ("maxItems", "max")], patterns);
            if limits.get("uniqueItems") == Some(&Value::Bool(true)) {
                options.push_str(", unique: true");
            }
            if *listed {
                return Some(format!("r.listed({key}{options})"));
            }
            match &item.kind {
                Kind::Ref { name, enumeration } if !item.nullable => {
                    if !enumeration {
                        format!("r.objList({key}, {name}.fromJson{options})")
                    } else if let Some(lowered) = lowering.get(name) {
                        format!("r.enMapList({key}, lower.{}{options})", lowered.from)
                    } else {
                        format!("r.enList({key}, {name}.values{options})")
                    }
                }
                Kind::Scalar("string", facets) if !item.nullable && !standard_uuid(facets) => {
                    let bounds = string_reader(facets, patterns, "minLen", "maxLen");
                    format!("r.strList({key}{bounds}{options})")
                }
                _ => {
                    let ty = dart_type(item, true, lowering);
                    let decoder = item_decoder(item, patterns, lowering);
                    format!("r.list<{ty}>({key}, {decoder}{options})")
                }
            }
        }
        Kind::Map(None) => format!("r.rawMap({key})"),
        Kind::Map(Some(item)) => {
            format!("r.map({key}, {})", item_decoder(item, patterns, lowering))
        }
        _ => return None,
    })
}

pub(crate) fn decode_field(
    model: &str,
    field: &Field,
    patterns: &Patterns,
    lowering: &Lowerings,
) -> String {
    let key = dart_string(&field.key);
    let wire = &field.wire;
    if !field.required && wire.nullable {
        let inner = decode(&wire.with_nullable(false), "v", "at", patterns, lowering);
        return format!("r.optNullable({key}, (v, at) => {inner})");
    }
    let prefix = if !field.required {
        "opt"
    } else if wire.nullable {
        "null"
    } else {
        ""
    };
    if let Some(direct) = direct_reader(&key, prefix, wire, patterns, lowering) {
        return direct;
    }
    if prefix.is_empty() {
        if let Some(reader) = collection_reader(&key, wire, patterns, lowering) {
            return reader;
        }
        let path = dart_string(&format!("{model}.{}", field.key));
        let name = dart_string(model);
        return decode(
            wire,
            &format!("wire.requiredValue(r.json, {name}, {key})"),
            &path,
            patterns,
            lowering,
        );
    }
    let inner = decode(&wire.with_nullable(false), "v", "at", patterns, lowering);
    let reader = if field.required { "nullable" } else { "opt" };
    format!("r.{reader}({key}, (v, at) => {inner})")
}

pub(crate) fn encode(wire: &Wire, value: &str, lowering: &Lowerings) -> String {
    let dot = if wire.nullable { "?." } else { "." };
    let null = if wire.nullable { "OrNull" } else { "" };
    match &wire.kind {
        Kind::Scalar("date-time", _) => format!("wire.dateTimeToJson({value})"),
        Kind::Ref {
            enumeration: false, ..
        } => format!("{value}{dot}toJson()"),
        Kind::Ref { name, .. } => {
            if let Some(lowered) = lowering.get(name) {
                format!("wire.encodeEnum{null}({value}, lower.{})", lowered.to)
            } else {
                format!("{value}{dot}json")
            }
        }
        Kind::Array { listed: true, .. } => {
            let prefix = if wire.nullable {
                format!("{value} == null ? null : ")
            } else {
                String::new()
            };
            format!("{prefix}wire.listedItemsToJson({value})")
        }
        Kind::Array { item, .. } => {
            if !item.nullable
                && let Kind::Ref { name, enumeration } = &item.kind
            {
                if !enumeration {
                    return format!("wire.toJsonList{null}({value})");
                }
                if let Some(lowered) = lowering.get(name) {
                    return format!("wire.encodeEnumList{null}({value}, lower.{})", lowered.to);
                }
            }
            let encoded = encode(item, "item", lowering);
            if encoded == "item" {
                value.into()
            } else {
                format!("{value}{dot}map((item) => {encoded}).toList(growable: false)")
            }
        }
        Kind::Map(Some(item)) => {
            let encoded = encode(item, "item", lowering);
            if encoded == "item" {
                value.into()
            } else {
                format!("{value}{dot}map((key,item) => MapEntry(key,{encoded}))")
            }
        }
        _ => value.into(),
    }
}

pub(crate) fn shared_patterns(models: &[(&str, &Definition)]) -> (Patterns, Vec<String>) {
    let mut counts = BTreeMap::<String, usize>::new();
    let mut visit = |fields: &[Field]| {
        for field in fields {
            if field.literal.is_none()
                && let Some(pattern) = shared_pattern(&field.wire)
            {
                *counts.entry(pattern.to_owned()).or_default() += 1;
            }
        }
    };
    for (_, model) in models {
        match model {
            Definition::Record(fields) => visit(fields),
            Definition::Union { variants, .. } => {
                for variant in variants {
                    visit(&variant.fields);
                }
            }
            _ => {}
        }
    }
    let mut counts: Vec<_> = counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .collect();
    counts.sort_by(|(left, a), (right, b)| b.cmp(a).then_with(|| left.cmp(right)));
    let mut prelude = Vec::new();
    let mut patterns = Patterns::new();
    for (index, (pattern, _)) in counts.into_iter().enumerate() {
        let id = format!("_p{index}");
        prelude.push(format!("const {id} = {};", dart_string(&pattern)));
        patterns.insert(pattern, id);
    }
    (patterns, prelude)
}
