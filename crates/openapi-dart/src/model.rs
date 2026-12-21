use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) type Object = Map<String, Value>;
pub(crate) type Models = BTreeMap<String, Model>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Wire {
    pub(crate) kind: Kind,
    pub(crate) nullable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    Scalar(&'static str, Object),
    Map(Option<Box<Wire>>),
    Array {
        item: Box<Wire>,
        listed: bool,
        limits: Object,
    },
    Ref {
        name: String,
        enumeration: bool,
    },
}

impl Wire {
    pub(crate) fn new(kind: Kind) -> Self {
        Self {
            kind,
            nullable: false,
        }
    }

    pub(crate) fn scalar(name: &'static str) -> Self {
        Self::new(Kind::Scalar(name, Object::new()))
    }

    pub(crate) fn with_nullable(&self, nullable: bool) -> Self {
        Self {
            nullable,
            ..self.clone()
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Model {
    pub(crate) definition: Definition,
    pub(crate) tags: BTreeSet<String>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Definition {
    Alias(Wire),
    Record(Vec<Field>),
    Enum {
        scalar: &'static str,
        values: Vec<Value>,
        names: Vec<String>,
    },
    Union {
        discriminator: String,
        variants: Vec<Variant>,
    },
}

#[derive(Debug, PartialEq)]
pub(crate) struct Field {
    pub(crate) key: String,
    pub(crate) wire: Wire,
    pub(crate) required: bool,
    pub(crate) literal: Option<Value>,
}

impl Field {
    pub(crate) fn representation(&self) -> Wire {
        self.wire
            .with_nullable(self.wire.nullable || !self.required)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Variant {
    pub(crate) tag: String,
    pub(crate) fields: Vec<Field>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct OptionalField {
    pub(crate) field: String,
    pub(crate) when_sibling: String,
}

pub(crate) const KEYWORDS: &str = "abstract as assert await base break case catch class const continue default deferred do dynamic else enum export extends extension external factory false final finally for Function get if implements import in interface is late library mixin new null on operator part required rethrow return sealed set static super switch sync this throw true try typedef var void while with yield";
pub(crate) const BUILTINS: &str = "Object String DateTime Map List Set Future Stream Uint8List Dio Headers ResponseType ApiResponse ProgressCallback int num bool Never";
pub(crate) const INHERITED: &str =
    "toJson fromJson hashCode runtimeType noSuchMethod toString wire";
pub(crate) const ENUM_MEMBERS: &str = "values index name json _byJson fromJson toJson";
pub(crate) const NULLABLE_ANNOTATIONS: &str =
    "default deprecated description examples title x-source";
pub(crate) const REF_PREFIX: &str = "#/components/schemas/";

pub(crate) fn contains_word(words: &str, needle: &str) -> bool {
    words.split_ascii_whitespace().any(|word| word == needle)
}

pub(crate) fn pascal(value: &str) -> String {
    value
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| format!("{}{}", word[..1].to_ascii_uppercase(), &word[1..]))
        .collect()
}

pub(crate) fn camel(value: &str) -> String {
    let mut name = pascal(value);
    if !name.is_empty() {
        name[..1].make_ascii_lowercase();
    }
    name
}

pub(crate) fn snake(value: &str) -> String {
    let mut result = String::new();
    let mut previous_lower = false;
    for ch in pascal(value).chars() {
        if previous_lower && ch.is_ascii_uppercase() {
            result.push('_');
        }
        result.push(ch.to_ascii_lowercase());
        previous_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    result
}

pub(crate) fn member(value: &str) -> String {
    let name = camel(value);
    if contains_word(KEYWORDS, &name) {
        format!("{name}Value")
    } else {
        name
    }
}

pub(crate) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.as_bytes()[0].is_ascii_alphabetic()
        && value.bytes().all(|ch| ch.is_ascii_alphanumeric())
}

pub(crate) fn pointer(at: &str, key: impl AsRef<str>) -> String {
    format!(
        "{at}/{}",
        key.as_ref().replace('~', "~0").replace('/', "~1")
    )
}

pub(crate) fn object<'a>(value: &'a Value, at: &str) -> Result<&'a Object> {
    value
        .as_object()
        .with_context(|| format!("{at}: expected an object"))
}

pub(crate) fn text<'a>(value: &'a Value, at: &str) -> Result<&'a str> {
    value
        .as_str()
        .with_context(|| format!("{at}: expected text"))
}

pub(crate) fn keys(raw: &Object, allowed: &str, at: &str) -> Result<()> {
    if let Some(key) = raw.keys().find(|key| !contains_word(allowed, key)) {
        bail!("{}: unexpected property", pointer(at, key));
    }
    Ok(())
}

pub(crate) fn symbols(name: &str, definition: &Definition) -> Vec<String> {
    let mut names = vec![name.to_owned()];
    if let Definition::Union { variants, .. } = definition {
        names.extend(
            variants
                .iter()
                .map(|variant| format!("{name}{}", pascal(&variant.tag))),
        );
    }
    names
}

pub(crate) fn literal(value: &Value) -> String {
    if let Some(number) = value.as_f64()
        && number.fract() == 0.0
        && number.abs() <= 9_007_199_254_740_991.0
    {
        return format!("{:.0}", if number == 0.0 { 0.0 } else { number });
    }
    value.to_string().replace('$', "\\$")
}

pub(crate) fn dart_string(value: &str) -> String {
    literal(&Value::String(value.to_owned()))
}
