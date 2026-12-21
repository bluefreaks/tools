use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde_json::Value;

use crate::model::{METHODS, Verdict, contains, either, entries, text, values};
use crate::schema::ANY;

pub struct Indexed<'a> {
    pub label: String,
    pub paths: Vec<&'a str>,
    pub ids: Vec<&'a str>,
    inherited: &'a Value,
    operation: &'a Value,
}

fn slots() -> &'static Regex {
    static SLOTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^{}]+\}").unwrap());
    &SLOTS
}

pub fn index<'a>(
    doc: &'a Value,
    excluded: &[String],
    ids: Option<&HashSet<&str>>,
) -> IndexMap<String, Indexed<'a>> {
    let mut result = IndexMap::<String, Indexed>::new();
    for (path, item) in entries(&doc["paths"]) {
        for method in METHODS {
            let Some(operation) = item.get(method) else {
                continue;
            };
            let id = operation["operationId"].as_str();
            if excluded.iter().any(|tag| contains(&operation["tags"], tag))
                || ids.is_some_and(|ids| id.is_none_or(|id| !ids.contains(id)))
            {
                continue;
            }
            let key = format!("{method} {}", slots().replace_all(path, "{}"));
            let found = result.entry(key).or_insert_with(|| Indexed {
                label: format!("{} {path}", method.to_uppercase()),
                paths: vec![],
                ids: vec![],
                inherited: &item["parameters"],
                operation,
            });
            found.paths.push(path);
            found.ids.extend(id);
        }
    }
    result
}

fn resolve<'a>(doc: &'a Value, mut object: &'a Value) -> Option<&'a Value> {
    static BAD_TILDE: LazyLock<regress::Regex> =
        LazyLock::new(|| regress::Regex::new(r"~(?![01])").unwrap());
    let mut seen = HashSet::new();
    while let Some(link) = object.get("$ref") {
        let fragment = link.as_str()?.strip_prefix('#')?;
        if !seen.insert(fragment) || seen.len() > 128 {
            return None;
        }
        if fragment.as_bytes().iter().enumerate().any(|(index, byte)| {
            *byte == b'%'
                && fragment
                    .as_bytes()
                    .get(index + 1..index + 3)
                    .is_none_or(|digits| !digits.iter().all(u8::is_ascii_hexdigit))
        }) {
            return None;
        }
        let pointer = percent_decode_str(fragment).decode_utf8().ok()?;
        if BAD_TILDE.find(&pointer).is_some() {
            return None;
        }
        object = doc.pointer(&pointer)?;
    }
    object.is_object().then_some(object)
}

pub struct Resolved<'a> {
    pub path: &'a str,
    pub operation: &'a Value,
    pub params: Vec<&'a Value>,
    pub body: &'a Value,
    pub responses: IndexMap<&'a str, Response<'a>>,
}

pub struct Response<'a> {
    pub value: &'a Value,
    pub headers: IndexMap<&'a str, &'a Value>,
}

impl<'a> Resolved<'a> {
    pub fn new(doc: &'a Value, indexed: &Indexed<'a>) -> Result<Self, Verdict> {
        let op = indexed.operation;
        let at = &indexed.label;
        let mut params = Vec::new();
        for list in [indexed.inherited, &op["parameters"]] {
            if !list.is_null() && !list.is_array() {
                return Err(Verdict::unknown(at, "invalid parameters"));
            }
            for parameter in values(list) {
                let index = params.len();
                let entry = resolve(doc, parameter)
                    .filter(|value| value["in"].is_string() && value["name"].is_string());
                params.push(entry.ok_or_else(|| {
                    Verdict::unknown(format!("{at} param {index}"), "invalid parameter $ref")
                })?);
            }
        }
        let body = match op.get("requestBody") {
            Some(body) => resolve(doc, body).ok_or_else(|| {
                Verdict::unknown(format!("{at} request"), "invalid requestBody $ref")
            })?,
            None => &Value::Null,
        };
        let mut responses = IndexMap::new();
        if !op["responses"].is_object() || op.get("tags").is_some_and(|tags| !tags.is_array()) {
            return Err(Verdict::unknown(at, "invalid operation"));
        }
        for (status, res) in entries(&op["responses"]) {
            let value =
                resolve(doc, res).ok_or_else(|| Verdict::unknown(at, "invalid response $ref"))?;
            let mut headers = IndexMap::new();
            for (name, header) in entries(&value["headers"]) {
                let header = resolve(doc, header).ok_or_else(|| {
                    Verdict::unknown(format!("{at} ({status})"), "invalid response $ref")
                })?;
                headers.insert(name.as_str(), header);
            }
            responses.insert(status.as_str(), Response { value, headers });
        }
        Ok(Self {
            path: indexed.paths[0],
            operation: op,
            params,
            body,
            responses,
        })
    }

    pub fn parameters(&self) -> IndexMap<String, &Value> {
        let mut result = IndexMap::new();
        for (index, slot) in slots().find_iter(self.path).enumerate() {
            let name = &slot.as_str()[1..slot.len() - 1];
            if let Some(param) = self
                .params
                .iter()
                .find(|p| p["in"] == "path" && p["name"] == name)
            {
                result.insert(format!("path #{index}"), *param);
            }
        }
        for param in &self.params {
            let loc = text(param, "in");
            let name = text(param, "name");
            match loc {
                "path" => {}
                "header" => {
                    result.insert(format!("header {}", name.to_lowercase()), *param);
                }
                _ => {
                    result.insert(format!("{loc} {name}"), *param);
                }
            }
        }
        result
    }
}

pub fn status_key(status: u16) -> String {
    status.to_string()
}

pub fn exact_error(key: &str) -> Option<u16> {
    if key.len() != 3 || !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    key.parse::<u16>()
        .ok()
        .filter(|status| (400..600).contains(status))
}

pub fn error_response<'a, 'd>(
    responses: &'a IndexMap<&'d str, Response<'d>>,
    status: u16,
) -> Option<&'a Response<'d>> {
    responses
        .get(status_key(status).as_str())
        .or_else(|| responses.get(if status < 500 { "4XX" } else { "5XX" }))
        .or_else(|| responses.get("default"))
}

pub fn payload(content: &Value) -> Option<(&str, &Value)> {
    entries(content)
        .next()
        .map(|(media, schema)| (media.as_str(), either(schema, "schema", &ANY)))
}

pub fn multiple(content: &Value) -> bool {
    content.as_object().is_some_and(|map| map.len() > 1)
}
