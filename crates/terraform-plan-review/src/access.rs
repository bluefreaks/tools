use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::plan::{Attributes, Resource, regex};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessPolicy {
    pub always_review_create_types: Vec<String>,
    pub application_type: String,
    review_decisions: Vec<String>,
    callback_origin: String,
    #[serde(deserialize_with = "regex")]
    callback_path: Regex,
}

struct Registration<'a> {
    config: &'a Attributes,
    registration: &'a Attributes,
    uris: &'a [Value],
}

impl<'a> Registration<'a> {
    fn from(value: Option<&'a Value>) -> Option<Self> {
        let config = value?.as_object()?;
        let registration = config.get("dynamic_client_registration")?.as_object()?;
        let uris = registration.get("allowed_uris")?.as_array()?.as_slice();
        Some(Self {
            config,
            registration,
            uris,
        })
    }
}

fn unchanged_except(before: &Attributes, after: &Attributes, excluded: &str) -> bool {
    before
        .iter()
        .filter(|(key, _)| *key != excluded)
        .eq(after.iter().filter(|(key, _)| *key != excluded))
}

impl AccessPolicy {
    pub fn sensitive_create(&self, resource: &Resource) -> bool {
        if self.always_review_create_types.contains(&resource.kind) {
            return true;
        }
        if resource.kind != self.application_type {
            return false;
        }
        let change = &resource.change;
        let policies = change
            .after
            .as_ref()
            .and_then(|a| a.get("policies")?.as_array());
        change.unknown("policies")
            || policies.is_none_or(|items| items.iter().any(|item| self.bad_decision(item)))
    }

    fn bad_decision(&self, value: &Value) -> bool {
        let Some(policy) = value.as_object() else {
            return true;
        };
        match policy.get("decision") {
            None | Some(Value::Null) => false,
            Some(Value::String(decision)) => self.review_decisions.contains(decision),
            Some(_) => true,
        }
    }

    fn allowed_callback(&self, value: &Value, prior: &[Value]) -> bool {
        let Some(url) = value
            .as_str()
            .filter(|value| !value.contains('*'))
            .and_then(|value| Url::parse(value).ok())
        else {
            return false;
        };
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some_and(|password| !password.is_empty())
            || url.query().is_some_and(|query| !query.is_empty())
            || url.fragment().is_some_and(|fragment| !fragment.is_empty())
        {
            return false;
        }
        prior
            .iter()
            .filter_map(|uri| Url::parse(uri.as_str()?).ok())
            .any(|old| old.origin() == url.origin())
            || (url.origin().ascii_serialization() == self.callback_origin
                && self.callback_path.is_match(url.path()))
    }

    pub fn adds_only_callbacks(&self, before: Option<&Value>, after: Option<&Value>) -> bool {
        let (Some(before), Some(after)) = (Registration::from(before), Registration::from(after))
        else {
            return false;
        };
        before
            .uris
            .iter()
            .all(|uri| uri.is_string() && after.uris.contains(uri))
            && after
                .uris
                .iter()
                .all(|uri| before.uris.contains(uri) || self.allowed_callback(uri, before.uris))
            && unchanged_except(before.config, after.config, "dynamic_client_registration")
            && unchanged_except(before.registration, after.registration, "allowed_uris")
    }
}
