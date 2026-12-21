use anyhow::Result;
use glob::Pattern;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use super::{glob, matches, typescript};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    flat_json: Vec<String>,
    locale_json: Vec<String>,
    xcstrings: Vec<String>,
    android_xml: Vec<String>,
    typescript: Vec<String>,
    nested_messages: Vec<String>,
    nested_type: String,
    locales: Vec<String>,
    forced_locales: Vec<LocalePaths>,
    locale_inference: LocaleInference,
    flat_locale_suffix: String,
    xml_default_locale: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalePaths {
    locale: String,
    paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocaleInference {
    pattern: String,
    matched: String,
    fallback: String,
}

pub(super) struct Lines(Vec<usize>);

impl Lines {
    pub fn new(text: &str) -> Self {
        Self(text.match_indices('\n').map(|(offset, _)| offset).collect())
    }

    pub fn at(&self, offset: usize) -> usize {
        self.0.partition_point(|newline| *newline < offset) + 1
    }
}

pub(super) struct Segment {
    pub line: usize,
    pub locale: String,
    pub text: String,
    pub key: Option<String>,
}

pub(super) struct Extractor {
    flat_json: Vec<Pattern>,
    locale_json: Vec<Pattern>,
    xcstrings: Vec<Pattern>,
    android_xml: Vec<Pattern>,
    typescript_paths: Vec<Pattern>,
    nested_messages: Vec<Pattern>,
    nested_type: String,
    locales: Vec<String>,
    forced_locales: Vec<(String, Vec<Pattern>)>,
    locale_inference: (Regex, String, String),
    flat_locale_suffix: Regex,
    xml_default_locale: String,
    ts: typescript::Extractor,
    xml_string: Regex,
    xml_unescape: Regex,
    xml_entity: Regex,
}

impl Extractor {
    pub fn new(policy: Policy) -> Result<Self> {
        Ok(Self {
            flat_json: glob(policy.flat_json)?,
            locale_json: glob(policy.locale_json)?,
            xcstrings: glob(policy.xcstrings)?,
            android_xml: glob(policy.android_xml)?,
            typescript_paths: glob(policy.typescript)?,
            nested_messages: glob(policy.nested_messages)?,
            nested_type: policy.nested_type,
            locales: policy.locales,
            forced_locales: policy
                .forced_locales
                .into_iter()
                .map(|item| Ok((item.locale, glob(item.paths)?)))
                .collect::<Result<_>>()?,
            locale_inference: (
                Regex::new(&policy.locale_inference.pattern)?,
                policy.locale_inference.matched,
                policy.locale_inference.fallback,
            ),
            flat_locale_suffix: Regex::new(&policy.flat_locale_suffix)?,
            xml_default_locale: policy.xml_default_locale,
            ts: typescript::Extractor::new()?,
            xml_string: Regex::new(r#"(?s)<string\b[^>]*\bname="([^"]+)"[^>]*>(.*?)</string>"#)?,
            xml_unescape: Regex::new(r#"\\(['"])"#)?,
            xml_entity: Regex::new(r"&(amp|lt|gt|quot|apos);")?,
        })
    }

    pub fn extract(&self, path: &str, text: &str, lines: &Lines) -> Result<(bool, Vec<Segment>)> {
        let flat = matches(&self.flat_json, path);
        let locale_json = matches(&self.locale_json, path);
        let apple = matches(&self.xcstrings, path);
        if flat || locale_json || apple {
            let locale = self
                .flat_locale_suffix
                .captures(path)
                .and_then(|matches| matches.get(1))
                .map_or("", |value| value.as_str());
            let Ok(data) = serde_json::from_str::<Value>(text) else {
                return Ok((
                    true,
                    vec![Segment {
                        line: 1,
                        locale: locale.to_owned(),
                        text: text.to_owned(),
                        key: None,
                    }],
                ));
            };
            if flat {
                return Ok((true, json_entries(&data, text, lines, locale, 0)?));
            }
            if locale_json {
                let mut values = Vec::new();
                for locale in &self.locales {
                    let offset = text.find(&serde_json::to_string(locale)?).unwrap_or(0);
                    values.extend(json_entries(&data[locale], text, lines, locale, offset)?);
                }
                return Ok((true, values));
            }
            let mut values = Vec::new();
            for (key, entry, offset) in fields(&data["strings"], text, 0)? {
                let start = offset.unwrap_or(0);
                for locale in &self.locales {
                    if let Some(value) =
                        entry["localizations"][locale]["stringUnit"]["value"].as_str()
                    {
                        let offset = text[start..]
                            .find(&serde_json::to_string(value)?)
                            .map_or(start, |offset| start + offset);
                        values.push(Segment {
                            line: lines.at(offset),
                            locale: locale.clone(),
                            text: value.to_owned(),
                            key: Some(key.clone()),
                        });
                    }
                }
            }
            return Ok((true, values));
        }
        let locale = self
            .forced_locales
            .iter()
            .find(|(_, paths)| matches(paths, path))
            .map(|(locale, _)| locale.as_str());
        if matches(&self.android_xml, path) {
            let locale = locale.unwrap_or(&self.xml_default_locale);
            let values = self
                .xml_string
                .captures_iter(text)
                .map(|matches| {
                    let raw = self.xml_unescape.replace_all(matches[2].trim(), "$1");
                    let value =
                        self.xml_entity
                            .replace_all(&raw, |captures: &regex::Captures<'_>| {
                                match &captures[1] {
                                    "amp" => "&",
                                    "lt" => "<",
                                    "gt" => ">",
                                    "quot" => "\"",
                                    "apos" => "'",
                                    _ => "",
                                }
                            });
                    Segment {
                        line: lines.at(matches.get(0).expect("capture match").start()),
                        locale: locale.to_owned(),
                        text: value.into_owned(),
                        key: Some(matches[1].to_owned()),
                    }
                })
                .collect();
            return Ok((true, values));
        }
        if matches(&self.typescript_paths, path) {
            let infer = |text: &str| {
                locale
                    .unwrap_or_else(|| {
                        let (pattern, matched, fallback) = &self.locale_inference;
                        if pattern.is_match(text) {
                            matched
                        } else {
                            fallback
                        }
                    })
                    .to_owned()
            };
            let nested = matches(&self.nested_messages, path).then_some(self.nested_type.as_str());
            return Ok((true, self.ts.extract(path, text, lines, &infer, nested)?));
        }
        Ok((
            false,
            vec![Segment {
                line: 1,
                locale: String::new(),
                text: text.to_owned(),
                key: None,
            }],
        ))
    }
}

fn json_entries(
    data: &Value,
    text: &str,
    lines: &Lines,
    locale: &str,
    from: usize,
) -> Result<Vec<Segment>> {
    Ok(fields(data, text, from)?
        .into_iter()
        .filter_map(|(key, value, offset)| {
            let value = value.as_str()?;
            (!key.starts_with('@')).then(|| Segment {
                line: offset.map_or(1, |offset| lines.at(offset)),
                locale: locale.to_owned(),
                text: value.to_owned(),
                key: Some(key.clone()),
            })
        })
        .collect())
}

type Field<'a> = (&'a String, &'a Value, Option<usize>);

fn fields<'a>(data: &'a Value, text: &str, from: usize) -> Result<Vec<Field<'a>>> {
    let mut fields = Vec::new();
    if let Some(entries) = data.as_object() {
        for (key, value) in entries {
            let encoded = serde_json::to_string(key)?;
            let offset = text[from..]
                .match_indices(&encoded)
                .map(|(offset, _)| from + offset)
                .find(|offset| text[offset + encoded.len()..].trim_start().starts_with(':'));
            fields.push((key, value, offset));
        }
    }
    fields.sort_by_key(|(key, _, offset)| {
        let numeric = key
            .parse::<u32>()
            .ok()
            .filter(|number| *number != u32::MAX && number.to_string() == **key);
        (numeric.unwrap_or(u32::MAX), offset.unwrap_or(usize::MAX))
    });
    Ok(fields)
}
