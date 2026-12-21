use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::BTreeMap, fmt, path::PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub directory: PathBuf,
    pub history: PathBuf,
    pub output: PathBuf,
    pub variable: String,
    pub header: String,
    pub lock: PathBuf,
    pub offset_minutes: i32,
    pub locales: Vec<String>,
    pub export: Vec<String>,
    pub documents: BTreeMap<String, Document>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Document {
    #[serde(default)]
    pub allow_unrecorded_baseline: bool,
    pub agreement_version_max: Option<usize>,
    pub changes: BTreeMap<String, Change>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    pub renews: bool,
    pub notice_days: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Edition {
    pub version: String,
    pub effective_on: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<Impact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agreement_version: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Impact {
    pub change: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_on: Option<String>,
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Version(u16, u8, BigUint);

impl Version {
    pub fn parse(raw: &str) -> Result<Self> {
        let [year, month, sequence] = raw.split('.').collect::<Vec<_>>()[..] else {
            anyhow::bail!("version {raw:?} is not YYYY.M.N");
        };
        let decimal = |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
        ensure!(
            year.len() == 4
                && decimal(year)
                && decimal(month)
                && decimal(sequence)
                && !month.starts_with('0')
                && !sequence.starts_with('0'),
            "version {raw:?} is not YYYY.M.N"
        );
        let month: u8 = month.parse()?;
        ensure!((1..=12).contains(&month), "invalid month in {raw:?}");
        Ok(Self(year.parse()?, month, sequence.parse()?))
    }

    pub fn next(published: Option<Self>, today: NaiveDate) -> Result<Self> {
        let mut next = Self::parse(&today.format("%Y.%-m.1").to_string())?;
        if let Some(version) = published {
            ensure!(
                (version.0, version.1) <= (next.0, next.1),
                "{version} is dated after {today}"
            );
            if (version.0, version.1) == (next.0, next.1) {
                next.2 = version.2 + 1u8;
            }
        }
        Ok(next)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}.{}.{}", self.0, self.1, self.2)
    }
}

pub fn date(value: &str) -> Result<NaiveDate> {
    let parsed = NaiveDate::parse_from_str(value, "%Y-%m-%d")?;
    ensure!(
        parsed.format("%Y-%m-%d").to_string() == value && value.len() == 10,
        "invalid ISO date {value:?}"
    );
    Ok(parsed)
}

impl Document {
    pub fn validate_version(&self, version: &str) -> Result<Version> {
        if let Some(max) = self.agreement_version_max {
            ensure!(
                version.len() <= max,
                "version exceeds the limit of {max} characters"
            );
        }
        Version::parse(version)
    }

    pub fn renews(&self, impact: &Impact, effective: NaiveDate) -> Result<bool> {
        let rule = self
            .changes
            .get(&impact.change)
            .with_context(|| format!("{} does not apply", impact.change))?;
        match (rule.notice_days, &impact.notice_on) {
            (Some(days), Some(notice)) => {
                ensure!(
                    (effective - date(notice)?).num_days() >= days,
                    "effective date must be at least {days} calendar day(s) after the notice date"
                );
            }
            (Some(_), None) => {
                anyhow::bail!("use --notice-on and --effective for substantive changes")
            }
            (None, Some(_)) => anyhow::bail!("{} must not include a notice date", impact.change),
            (None, None) => {}
        }
        Ok(rule.renews)
    }

    fn validate(&self, editions: &[Edition]) -> Result<()> {
        let has_agreement = self.agreement_version_max.is_some();
        ensure!(
            !editions.is_empty() || self.allow_unrecorded_baseline,
            "missing revision history"
        );
        let mut previous = None;
        for edition in editions {
            let version = self.validate_version(&edition.version)?;
            let effective = date(&edition.effective_on)?;
            let prior_agreement =
                if let Some((prior_version, prior_date, prior_agreement)) = &previous {
                    ensure!(
                        &version > prior_version && effective >= *prior_date,
                        "invalid revision {}",
                        edition.version
                    );
                    *prior_agreement
                } else {
                    None
                };
            let renew = edition
                .impact
                .as_ref()
                .map(|impact| self.renews(impact, effective))
                .transpose()?;
            let agreement = edition.agreement_version.as_deref();
            if has_agreement {
                let expected = match renew {
                    Some(true) => Some(edition.version.as_str()),
                    _ => prior_agreement,
                };
                let legacy_renewal = renew.is_none() && agreement == Some(edition.version.as_str());
                ensure!(
                    agreement.is_some() && (agreement == expected || legacy_renewal),
                    "invalid agreement version for revision {}",
                    edition.version
                );
            } else {
                ensure!(agreement.is_none(), "unexpected agreement version");
            }
            previous = Some((version, effective, agreement));
        }
        Ok(())
    }
}

pub struct History(Map<String, Value>);

impl History {
    pub fn parse(text: &str, policy: &Policy) -> Result<Self> {
        let mut history = Self(serde_json::from_str(text)?);
        for (name, rule) in &policy.documents {
            if rule.allow_unrecorded_baseline && !history.0.contains_key(name) {
                history.set(name, &[])?;
            }
        }
        ensure!(
            history.0.len() == policy.documents.len(),
            "unexpected revision history documents"
        );
        for (name, rule) in &policy.documents {
            let entries = history.get(name)?;
            rule.validate(&entries).with_context(|| name.clone())?;
        }
        Ok(history)
    }

    pub fn get(&self, name: &str) -> Result<Vec<Edition>> {
        let entries = self
            .0
            .get(name)
            .with_context(|| format!("missing history for {name}"))?;
        for entry in entries.as_array().context("expected revision array")? {
            for key in ["impact", "agreementVersion"] {
                ensure!(
                    !entry.get(key).is_some_and(Value::is_null),
                    "{name}: null {key}"
                );
            }
            if let Some(impact) = entry.get("impact") {
                ensure!(
                    !impact.get("noticeOn").is_some_and(Value::is_null),
                    "{name}: null noticeOn"
                );
            }
        }
        Ok(serde_json::from_value(entries.clone())?)
    }

    pub fn set(&mut self, name: &str, entries: &[Edition]) -> Result<()> {
        self.0
            .insert(name.to_owned(), serde_json::to_value(entries)?);
        Ok(())
    }

    pub fn render(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self.0)? + "\n")
    }
}
