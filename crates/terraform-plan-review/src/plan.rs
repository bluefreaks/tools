use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

pub type Attributes = Map<String, Value>;

#[derive(Deserialize)]
pub struct Plan {
    pub applyable: bool,
    pub complete: bool,
    pub errored: bool,
    pub format_version: String,
    pub prior_state: Option<PriorState>,
    #[serde(default)]
    pub resource_changes: Vec<Resource>,
    #[serde(default)]
    pub resource_drift: Vec<Resource>,
}

#[derive(Deserialize)]
pub struct PriorState {
    #[serde(default, deserialize_with = "optional_value")]
    values: Option<PriorValues>,
}

#[derive(Deserialize)]
struct PriorValues {
    #[serde(default, deserialize_with = "optional_value")]
    root_module: Option<PriorModule>,
}

#[derive(Deserialize)]
struct PriorModule {
    #[serde(default)]
    resources: Vec<Value>,
}

impl Plan {
    pub fn prior_resources(&self) -> &[Value] {
        self.prior_state
            .as_ref()
            .and_then(|state| state.values.as_ref()?.root_module.as_ref())
            .map_or(&[], |module| module.resources.as_slice())
    }
}

#[derive(Deserialize)]
pub struct Resource {
    pub address: String,
    pub mode: String,
    #[serde(default, deserialize_with = "optional_value")]
    pub provider_name: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub change: Change,
}

#[derive(Deserialize)]
pub struct Change {
    pub actions: Vec<Action>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub before: Option<Attributes>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub after: Option<Attributes>,
    #[serde(default)]
    after_unknown: BTreeMap<String, Unknown>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    NoOp,
    Create,
    Read,
    Update,
    Delete,
    Forget,
}

impl Resource {
    pub fn mutates(&self) -> bool {
        self.mode == "managed"
            && self
                .change
                .actions
                .iter()
                .any(|action| !matches!(action, Action::NoOp | Action::Read))
    }

    pub fn google_managed(&self, kind: &str) -> bool {
        self.mode == "managed" && self.is_google(kind)
    }

    pub fn is_google(&self, kind: &str) -> bool {
        self.kind == kind
            && self.provider_name.as_deref() == Some("registry.terraform.io/hashicorp/google")
    }
}

impl Change {
    pub fn unknown(&self, key: &str) -> bool {
        self.after_unknown
            .get(key)
            .is_some_and(Unknown::contains_unknown)
    }

    pub fn entirely_unknown(&self, key: &str) -> bool {
        matches!(self.after_unknown.get(key), Some(Unknown::Flag(true)))
    }

    pub fn known(&self, fields: &[&str]) -> bool {
        fields.iter().all(|key| !self.unknown(key))
    }

    pub fn valid_actions(&self) -> bool {
        use Action::{Create, Delete, Forget, NoOp, Read, Update};

        matches!(
            self.actions.as_slice(),
            [NoOp]
                | [Create]
                | [Read]
                | [Update]
                | [Delete]
                | [Forget]
                | [Create, Delete]
                | [Delete, Create]
                | [Create, Forget]
                | [Forget, Create]
        )
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Unknown {
    Flag(bool),
    Object(BTreeMap<String, Unknown>),
    Array(Vec<Unknown>),
}

impl Unknown {
    fn contains_unknown(&self) -> bool {
        match self {
            Self::Flag(value) => *value,
            Self::Object(object) => object.values().any(Self::contains_unknown),
            Self::Array(array) => array.iter().any(Self::contains_unknown),
        }
    }
}

fn optional_value<'de, T, D>(d: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(d).map(Some)
}

pub fn regex<'de, D: Deserializer<'de>>(d: D) -> Result<regex::Regex, D::Error> {
    regex::Regex::new(&String::deserialize(d)?).map_err(serde::de::Error::custom)
}
