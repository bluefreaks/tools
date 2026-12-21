use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct Pattern(Regex);

impl TryFrom<String> for Pattern {
    type Error = regex::Error;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Regex::new(&value).map(Self)
    }
}

impl std::ops::Deref for Pattern {
    type Target = Regex;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Hash, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Station,
    Exit,
    NamedExit,
    Facility,
    Park,
    Shop,
    Landmark,
}

impl Kind {
    pub fn rail(self) -> bool {
        matches!(self, Self::Station | Self::Exit)
    }
}

pub type Tags = HashMap<String, String>;
pub type TagValues = HashMap<String, Vec<String>>;

pub fn tag<'a>(tags: &'a Tags, key: &str) -> &'a str {
    tags.get(key).map_or("", String::as_str)
}

pub fn has_value(values: &[String], value: &str) -> bool {
    values.iter().any(|candidate| candidate == value)
}

pub fn matches_tag(tags: &Tags, values: &TagValues) -> bool {
    values
        .iter()
        .any(|(key, choices)| has_value(choices, tag(tags, key)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub names: Vec<String>,
    pub boundary_names: Vec<String>,
    pub alias_keys: Vec<String>,
    pub alias_limit: usize,
    pub text_delimiter_replacement: String,
    pub locality_keys: Vec<String>,
    pub locality_joiner: String,
    pub access: Access,
    pub stations: Stations,
    pub facilities: Facilities,
    pub landmarks: Landmarks,
    pub boundaries: Vec<Boundary>,
    pub selection: Selection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    pub restricted: Vec<String>,
    pub lifecycle: Vec<String>,
    pub closed: TagValues,
    pub non_ground: TagValues,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stations {
    pub localized_operator: String,
    pub localized_network: String,
    pub article_prefix: String,
    pub railway_types: Vec<String>,
    pub entrance_types: Vec<String>,
    pub entrance_roles: Vec<String>,
    pub name_suffix: String,
    pub name_required: Pattern,
    pub provisional_name: Pattern,
    pub area_name: Pattern,
    pub line_name: Pattern,
    pub operator_aliases: HashMap<String, String>,
    pub article_locality: Pattern,
    pub explicit_name: Pattern,
    pub number_name: Pattern,
    pub number: Pattern,
    pub number_suffix: Pattern,
    pub numeric_label_suffix: String,
    pub label_suffix: String,
    pub surface_exclusions: TagValues,
    pub alias_share: Pattern,
    pub alias_share_exclusion: Pattern,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Facilities {
    pub shops: TagValues,
    pub parks: TagValues,
    pub facilities: TagValues,
    pub standalone_name: Pattern,
    pub restricted_facility: Pattern,
    pub restricted_entrance: Pattern,
    pub named_entrance: Pattern,
    pub main_entrance_label: String,
    pub verified_exit_suffix: Pattern,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Landmarks {
    pub ignored_names: Vec<String>,
    pub excluded_features: TagValues,
    pub viewpoint_name: Pattern,
    pub monument_types: Vec<String>,
    pub statue_types: Vec<String>,
    pub statue_name: Pattern,
    pub meeting_artwork_name: Pattern,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub level: String,
    pub name: Pattern,
    pub code_key: Option<String>,
    pub code: Option<Pattern>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub station_duplicate_metres: f64,
    pub other_duplicate_metres: f64,
    pub station_entrance_metres: f64,
    pub other_entrance_metres: f64,
}

impl Policy {
    pub fn accessible(&self, tags: &Tags, customers: bool) -> bool {
        let access = tag(tags, "access");
        !has_value(&self.access.restricted, access)
            && (customers || access != "customers")
            && !has_value(&self.access.restricted, tag(tags, "foot"))
            && !matches_tag(tags, &self.access.closed)
            && !self
                .access
                .lifecycle
                .iter()
                .any(|key| tags.get(key).is_some_and(|value| value != "no"))
            && tag(tags, "end_date").is_empty()
    }

    pub fn ground(&self, tags: &Tags) -> bool {
        tags.get("indoor").is_none_or(|value| value == "no")
            && !matches_tag(tags, &self.access.non_ground)
            && !tag(tags, "level").contains('-')
    }

    pub fn entrance(&self, tags: &Tags) -> bool {
        has_value(&self.stations.entrance_types, tag(tags, "railway"))
            || matches!(tag(tags, "entrance"), "yes" | "main" | "exit" | "entrance")
            || matches!(tag(tags, "barrier"), "gate" | "ticket_gate")
    }
}
