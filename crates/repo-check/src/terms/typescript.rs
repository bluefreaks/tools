use std::collections::HashMap;

use anyhow::Result;
use fancy_regex::Regex as Lookaround;
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Expression, ObjectExpression, ObjectPropertyKind, PropertyKey, TSSatisfiesExpression, TSType,
    TSTypeName,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use regex::{Captures, Regex};

use super::extract::{Lines, Segment};

pub(super) struct Extractor {
    comments: Regex,
    string: Regex,
    non_copy: Regex,
    import: Regex,
    css: Regex,
    css_words: Regex,
    url: Regex,
    escape: Regex,
    language_chars: Regex,
    jsx: Lookaround,
    noise: Regex,
}

impl Extractor {
    pub fn new() -> Result<Self> {
        Ok(Self {
            comments: Regex::new(
                r#"(?P<string>"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`)|//[^\n]*|(?s:/\*.*?\*/)"#,
            )?,
            string: Regex::new(
                r#"(?:(?P<property>[A-Za-z_][A-Za-z0-9_]*)\s*:\s*)?(?:"(?P<double>(?:\\.|[^"\\\n])*)"|'(?P<single>(?:\\.|[^'\\\n])*)'|`(?P<template>(?:\\.|[^`\\])*)`)"#,
            )?,
            non_copy: Regex::new(
                r"(?-u:\b)(?:class|className|href|src|back|to|id|for|htmlFor|type|name|role|rel|target|method|path|d|viewBox|fill|stroke|strokeWidth|xmlns|width|height|key|value|variant|size|tone|align|data-[a-z-]+)\s*[:=]\s*$",
            )?,
            import: Regex::new(r#"^\s*(?:import|export)\s+.*\s+from\s+["']"#)?,
            css: Regex::new(
                r"(?:^|\s)(?:flex|grid|block|inline|text-|bg-|border-|px-|py-|mt-|mb-|gap-|space-|rounded-|min-h-|w-|h-|size-)",
            )?,
            css_words: Regex::new(r"^[a-z0-9:_-]+(?:\s+[a-z0-9:\[\]()./_-]+)+$")?,
            url: Regex::new(
                r"(?i)^(?:/[a-z0-9_./:-]*|\.?/|https?://|#|@|[a-z0-9_.-]+/[a-z0-9_./-]+)$",
            )?,
            escape: Regex::new(r#"\\(["'nt])"#)?,
            language_chars: Regex::new(r"[A-Za-z\u{3040}-\u{30FF}\u{4E00}-\u{9FFF}]")?,
            jsx: Lookaround::new(r"(?<![=\-<])>(?P<text>[^<>{}\n][^<>{}]*)<")?,
            noise: Regex::new(
                r"(?:=>|&&|\|\||===|!==|(?-u:\b)(?:const|let|return|function|import|export|typeof)(?-u:\b)|;)",
            )?,
        })
    }

    pub fn extract(
        &self,
        path: &str,
        source: &str,
        lines: &Lines,
        infer: &dyn Fn(&str) -> String,
        nested_type: Option<&str>,
    ) -> Result<Vec<Segment>> {
        let cleaned = self
            .comments
            .replace_all(source, |captures: &Captures<'_>| {
                captures.name("string").map_or_else(
                    || {
                        captures[0]
                            .bytes()
                            .map(|byte| if byte == b'\n' { '\n' } else { ' ' })
                            .collect()
                    },
                    |value| value.as_str().to_owned(),
                )
            });
        let raw_lines: Vec<_> = cleaned.split('\n').collect();
        let keys = nested_type
            .filter(|name| source.contains(name))
            .map_or_else(HashMap::new, |name| nested_keys(source, name));
        let mut segments = Vec::new();

        for captures in self.string.captures_iter(&cleaned) {
            let offset = captures.get(0).expect("capture match").start();
            let line = lines.at(offset);
            let context_start = cleaned.ceil_char_boundary(offset.saturating_sub(40));
            if self.import.is_match(raw_lines[line - 1])
                || self.non_copy.is_match(&cleaned[context_start..offset])
            {
                continue;
            }
            let text = captures
                .name("double")
                .or_else(|| captures.name("single"))
                .map_or_else(
                    || strip_template(captures.name("template").map_or("", |value| value.as_str())),
                    |value| value.as_str().to_owned(),
                );
            let text = self
                .escape
                .replace_all(&text, |captures: &Captures<'_>| match &captures[1] {
                    "n" => "\n",
                    "t" => "\t",
                    "\"" => "\"",
                    "'" => "'",
                    _ => "",
                })
                .into_owned();
            let trimmed = text.trim();
            if trimmed.is_empty()
                || self.url.is_match(trimmed)
                || (self.css_words.is_match(trimmed) && self.css.is_match(trimmed))
            {
                continue;
            }
            let key = keys.get(&offset).cloned().unwrap_or_else(|| {
                captures
                    .name("property")
                    .map(|value| value.as_str().to_owned())
            });
            segments.push(Segment {
                line,
                locale: infer(&text),
                text,
                key,
            });
        }

        if path.ends_with(".tsx") {
            for captures in self.jsx.captures_iter(cleaned.as_ref()) {
                let captures = captures?;
                let text = captures
                    .name("text")
                    .expect("JSX text capture")
                    .as_str()
                    .trim();
                if !text.is_empty()
                    && !self.noise.is_match(text)
                    && self.language_chars.is_match(text)
                {
                    let offset = captures.get(0).expect("capture match").start();
                    segments.push(Segment {
                        line: lines.at(offset),
                        locale: infer(text),
                        text: text.to_owned(),
                        key: None,
                    });
                }
            }
        }
        Ok(segments)
    }
}

fn strip_template(text: &str) -> String {
    let mut output = String::new();
    let mut braces = 0;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '$' && chars.peek() == Some(&'{') {
            chars.next();
            braces += 1;
            output.push(' ');
        } else if braces == 0 {
            output.push(character);
        } else if character == '{' {
            braces += 1;
        } else if character == '}' {
            braces -= 1;
        }
    }
    output
}

fn object<'a, 'b>(mut expression: &'b Expression<'a>) -> Option<&'b ObjectExpression<'a>> {
    loop {
        match expression {
            Expression::ParenthesizedExpression(value) => expression = &value.expression,
            Expression::TSAsExpression(value) => expression = &value.expression,
            Expression::ObjectExpression(value) => return Some(value),
            _ => return None,
        }
    }
}

struct Keys<'a> {
    nested_type: &'a str,
    values: HashMap<usize, Option<String>>,
}

impl<'a> Visit<'a> for Keys<'_> {
    fn visit_ts_satisfies_expression(&mut self, node: &TSSatisfiesExpression<'a>) {
        walk::walk_ts_satisfies_expression(self, node);
        let TSType::TSTypeReference(annotation) = &node.type_annotation else {
            return;
        };
        let TSTypeName::IdentifierReference(name) = &annotation.type_name else {
            return;
        };
        if name.name != self.nested_type {
            return;
        }
        let Some(table) = object(&node.expression) else {
            return;
        };
        for property in &table.properties {
            let ObjectPropertyKind::ObjectProperty(property) = property else {
                continue;
            };
            let key = match &property.key {
                PropertyKey::StaticIdentifier(name) => Some(name.name.to_string()),
                _ => None,
            };
            let Some(locales) = object(&property.value) else {
                continue;
            };
            for locale in &locales.properties {
                if let ObjectPropertyKind::ObjectProperty(locale) = locale
                    && !locale.shorthand
                {
                    self.values
                        .insert(locale.key.span().start as usize, key.clone());
                    self.values
                        .insert(locale.value.span().start as usize, key.clone());
                }
            }
        }
    }
}

fn nested_keys(source: &str, contract_type: &str) -> HashMap<usize, Option<String>> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
    let mut keys = Keys {
        nested_type: contract_type,
        values: HashMap::new(),
    };
    keys.visit_program(&parsed.program);
    keys.values
}
