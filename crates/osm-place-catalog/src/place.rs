use crate::policy::{Kind, Policy, Tags, tag};
use geo::Point;
use icu_casemap::CaseMapper;
use regex::Regex;
use std::{collections::HashSet, rc::Rc, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

static FORMAT_CHARACTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Cf}").unwrap());
static DECIMAL_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\p{Nd}\z").unwrap());

#[derive(Clone)]
pub struct Node {
    pub id: i64,
    pub tags: Rc<Tags>,
    pub location: Point,
}

#[derive(Clone)]
pub struct Place {
    pub kind: Kind,
    pub name: String,
    pub entrance: String,
    pub locality: String,
    pub hint: String,
    pub aliases: Vec<String>,
    pub node: Node,
    pub mapped_building: bool,
    pub mapped_address: bool,
}

impl Place {
    pub fn new(
        kind: Kind,
        node: &Node,
        name: String,
        entrance: String,
        locality: String,
        aliases: Vec<String>,
    ) -> Self {
        Self {
            kind,
            name,
            entrance,
            locality,
            aliases,
            hint: String::new(),
            node: node.clone(),
            mapped_building: false,
            mapped_address: false,
        }
    }

    pub fn owned_fields(&self) -> [String; 7] {
        [
            self.name.clone(),
            self.entrance.clone(),
            self.locality.clone(),
            self.hint.clone(),
            self.aliases.join("|"),
            coordinate(self.node.location.y()),
            coordinate(self.node.location.x()),
        ]
    }

    pub fn richness(&self, other: &Self) -> std::cmp::Ordering {
        (
            !self.hint.is_empty(),
            !self.locality.is_empty(),
            self.aliases.len(),
            &self.locality,
        )
            .cmp(&(
                !other.hint.is_empty(),
                !other.locality.is_empty(),
                other.aliases.len(),
                &other.locality,
            ))
            .then_with(|| self.owned_fields().cmp(&other.owned_fields()))
    }
}

fn coordinate(value: f64) -> String {
    format!("{value:.7}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

pub fn normalized(value: &str) -> String {
    let compatible = value.nfkc().collect::<String>();
    CaseMapper::new().fold_string(&compatible).replace(' ', "")
}

pub fn decimal(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|char| DECIMAL_DIGIT.is_match(char.encode_utf8(&mut [0; 4])))
}

pub fn first_tag<'a>(tags: &'a Tags, keys: &[String]) -> &'a str {
    keys.iter()
        .map(|key| tag(tags, key))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

impl Policy {
    pub fn clean(&self, text: &str) -> String {
        FORMAT_CHARACTER
            .replace_all(text, "")
            .split(|char: char| char.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&char))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .replace('|', &self.text_delimiter_replacement)
    }

    pub fn name(&self, tags: &Tags) -> String {
        self.clean(first_tag(tags, &self.names))
    }

    pub fn aliases(&self, tags: &[&Tags], exclude: &[&str]) -> Vec<String> {
        let mut seen = exclude
            .iter()
            .map(|text| normalized(text))
            .collect::<HashSet<_>>();
        self.alias_keys
            .iter()
            .filter_map(|key| {
                tags.iter().find_map(|source| {
                    let alias = self.clean(tag(source, key));
                    (!alias.is_empty() && seen.insert(normalized(&alias))).then_some(alias)
                })
            })
            .take(self.alias_limit)
            .collect()
    }

    pub fn locality(&self, tags: &Tags) -> String {
        let mut parts: Vec<String> = Vec::new();
        for key in &self.locality_keys {
            let part = self.clean(tag(tags, key));
            if part.is_empty()
                || part
                    .chars()
                    .last()
                    .is_some_and(|char| decimal(char.encode_utf8(&mut [0; 4])))
                || parts.iter().any(|earlier| earlier.contains(&part))
            {
                continue;
            }
            if let Some(last) = parts
                .last_mut()
                .filter(|last| part.starts_with(last.as_str()))
            {
                *last = part;
            } else {
                parts.push(part);
            }
        }
        parts.join(&self.locality_joiner)
    }
}
