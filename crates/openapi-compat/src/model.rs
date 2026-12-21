use serde::Serialize;
use serde_json::{Map, Value};

pub const METHODS: [&str; 8] = [
    "delete", "get", "head", "options", "patch", "post", "put", "trace",
];

pub type Object = Map<String, Value>;

pub fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

pub fn values(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

pub fn has(value: &Value, key: &str) -> bool {
    value.get(key).is_some()
}

pub fn contains(value: &Value, name: &str) -> bool {
    values(value).iter().any(|item| item.as_str() == Some(name))
}

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub fn either<'a>(value: &'a Value, key: &str, default: &'a Value) -> &'a Value {
    value.get(key).unwrap_or(default)
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Failure {
    Refuted,
    Unknown,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Verdict {
    Proven,
    Refuted { at: String, reason: String },
    Unknown { at: String, reason: String },
}

#[derive(Serialize)]
pub struct Finding {
    pub operation: String,
    pub verdict: Verdict,
}

impl Verdict {
    pub fn fail(kind: Failure, at: impl Into<String>, reason: impl Into<String>) -> Self {
        match kind {
            Failure::Refuted => Self::Refuted {
                at: at.into(),
                reason: reason.into(),
            },
            Failure::Unknown => Self::Unknown {
                at: at.into(),
                reason: reason.into(),
            },
        }
    }

    pub fn reject(at: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::fail(Failure::Refuted, at, reason)
    }

    pub fn unknown(at: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::fail(Failure::Unknown, at, reason)
    }

    pub fn proven(&self) -> bool {
        matches!(self, Self::Proven)
    }

    pub fn refuted(&self) -> bool {
        matches!(self, Self::Refuted { .. })
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::Refuted { reason, .. } | Self::Unknown { reason, .. } => reason,
            Self::Proven => "",
        }
    }

    pub fn diagnostic(&self) -> Option<String> {
        match self {
            Self::Refuted { at, reason } => Some(format!("refuted: `{at}` {reason}")),
            Self::Unknown { at, reason } => Some(format!("unknown: `{at}` {reason}")),
            Self::Proven => None,
        }
    }

    pub fn then(self, next: impl FnOnce() -> Self) -> Self {
        if self.refuted() {
            return self;
        }
        let result = next();
        if self.proven() || result.refuted() {
            result
        } else {
            self
        }
    }
}

pub fn every<T>(
    items: impl IntoIterator<Item = T>,
    mut check: impl FnMut(T) -> Verdict,
) -> Verdict {
    let mut result = Verdict::Proven;
    for item in items {
        result = result.then(|| check(item));
        if result.refuted() {
            break;
        }
    }
    result
}

pub fn first_rejection<T, const N: usize>(checks: [(bool, T); N], at: &str) -> Verdict
where
    T: Into<String>,
{
    checks
        .into_iter()
        .find(|(bad, _)| *bad)
        .map_or(Verdict::Proven, |(_, reason)| Verdict::reject(at, reason))
}
