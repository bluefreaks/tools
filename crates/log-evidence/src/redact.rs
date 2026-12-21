use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::io::Write;
use std::process::Command;

use aho_corasick::{AhoCorasick, MatchKind};
use anyhow::{Context, Result, ensure};
use regex::bytes::Regex;

const MIN_LOOKBEHIND: usize = 256;

pub struct Redactor {
    secrets: Vec<String>,
    replacements: BTreeMap<Vec<u8>, Vec<u8>>,
    matches: Option<AhoCorasick>,
    discover: Option<(Regex, Vec<u8>)>,
    keep: usize,
}

impl Redactor {
    pub fn new(entries: &[String], discover: Option<(&str, &str)>) -> Result<Self> {
        let discover = discover
            .map(|(pattern, replacement)| -> Result<_> {
                let pattern = Regex::new(pattern).context("invalid discovery pattern")?;
                ensure!(
                    pattern.captures_len() > 1,
                    "discovery pattern requires capture group 1"
                );
                Ok((pattern, replacement.as_bytes().to_vec()))
            })
            .transpose()?;
        let mut redactor = Self {
            secrets: Vec::new(),
            replacements: BTreeMap::new(),
            matches: None,
            discover,
            keep: MIN_LOOKBEHIND,
        };
        for entry in entries {
            let (name, replacement) = entry.split_once('=').context("expected NAME=REPLACEMENT")?;
            ensure!(
                !name.is_empty() && !name.contains('\0'),
                "invalid environment variable name"
            );
            redactor.secrets.push(name.to_string());
            match env::var(name) {
                Ok(value) if !value.is_empty() => {
                    for form in variants(&value) {
                        redactor
                            .replacements
                            .insert(form, replacement.as_bytes().to_vec());
                    }
                }
                Err(env::VarError::NotUnicode(_)) => {
                    anyhow::bail!("redaction variable is not UTF-8")
                }
                _ => {}
            }
        }
        redactor.refresh()?;
        Ok(redactor)
    }

    pub fn without_secrets<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        for name in &self.secrets {
            command.env_remove(name);
        }
        command
    }

    fn refresh(&mut self) -> Result<()> {
        self.keep = self
            .replacements
            .keys()
            .map(Vec::len)
            .max()
            .unwrap_or(1)
            .saturating_sub(1)
            .max(MIN_LOOKBEHIND);
        self.matches = if self.replacements.is_empty() {
            None
        } else {
            Some(
                AhoCorasick::builder()
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(self.replacements.keys())?,
            )
        };
        Ok(())
    }

    pub fn observe(&mut self, data: &[u8]) -> Result<()> {
        let Some((pattern, replacement)) = &self.discover else {
            return Ok(());
        };
        let mut changed = false;
        for capture in pattern
            .captures_iter(data)
            .filter_map(|capture| capture.get(1))
        {
            if capture.is_empty() || self.replacements.contains_key(capture.as_bytes()) {
                continue;
            }
            let value =
                std::str::from_utf8(capture.as_bytes()).context("discovered value is not UTF-8")?;
            for form in variants(value) {
                self.replacements
                    .entry(form)
                    .or_insert_with(|| replacement.clone());
            }
            changed = true;
        }
        if changed {
            self.refresh()?;
        }
        Ok(())
    }

    pub fn contains(&self, bytes: &[u8]) -> bool {
        self.matches
            .as_ref()
            .is_some_and(|matches| matches.is_match(bytes))
    }

    pub fn retain_tail_index(&self, length: usize) -> usize {
        length.saturating_sub(self.keep)
    }

    pub fn retain_tail(&self, pending: &mut Vec<u8>) {
        pending.drain(..self.retain_tail_index(pending.len()));
    }

    pub fn write(
        &mut self,
        pending: &mut Vec<u8>,
        output: &mut impl Write,
        complete: bool,
    ) -> Result<()> {
        self.observe(pending)?;
        let cut = if complete {
            pending.len()
        } else {
            pending.len().saturating_sub(self.keep)
        };
        let mut offset = 0;
        let mut cut = cut;
        if let Some(matches) = &self.matches {
            for found in matches
                .find_iter(&*pending)
                .take_while(|found| found.start() < cut)
            {
                output.write_all(&pending[offset..found.start()])?;
                output.write_all(&self.replacements[&pending[found.start()..found.end()]])?;
                offset = found.end();
            }
            cut = cut.max(offset);
        }
        output.write_all(&pending[offset..cut])?;
        pending.drain(..cut);
        Ok(())
    }
}

fn variants(value: &str) -> Vec<Vec<u8>> {
    let quoted = serde_json::to_string(value).expect("strings serialize as JSON");
    let json = &quoted[1..quoted.len() - 1];
    let mut ascii = String::new();
    for unit in json.encode_utf16() {
        if unit < 0x7f {
            ascii.push(char::from_u32(unit.into()).expect("ASCII character"));
        } else {
            write!(ascii, "\\u{unit:04x}").expect("write to a string");
        }
    }
    let xml = value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;");
    let mut url = String::new();
    let mut url_lower = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            url.push(char::from(byte));
            url_lower.push(char::from(byte));
        } else {
            write!(url, "%{byte:02X}").expect("write to a string");
            write!(url_lower, "%{byte:02x}").expect("write to a string");
        }
    }
    [
        value.to_owned(),
        json.to_owned(),
        ascii.replace('/', "\\/"),
        ascii,
        xml.replace("&#x27;", "&apos;"),
        xml.replace("&#x27;", "&#39;"),
        xml,
        url.replace("%20", "+"),
        url_lower.replace("%20", "+"),
        url,
        url_lower,
    ]
    .into_iter()
    .map(String::into_bytes)
    .collect()
}
