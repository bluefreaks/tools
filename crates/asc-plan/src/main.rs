use std::{
    env,
    fs::File,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Parser)]
#[command(about = "Plan App Store Connect version and TestFlight metadata changes")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Select the intended version from an asc versions list response on stdin.
    Version {
        #[arg(long)]
        target: String,
        #[arg(long, required = true, value_delimiter = ',')]
        live: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        settled: Vec<String>,
        #[arg(long, required = true, value_delimiter = ',')]
        editable: Vec<String>,
    },
    /// Compare asc TestFlight localization input with the supplied field values.
    Metadata {
        #[arg(long)]
        review: PathBuf,
        #[arg(long, required = true)]
        review_field: Vec<Field>,
        #[arg(long, required = true)]
        localization_field: Vec<Field>,
    },
}

#[derive(Debug, Clone)]
struct Field {
    attribute: String,
    flag: String,
    variable: String,
}

impl std::str::FromStr for Field {
    type Err = anyhow::Error;

    fn from_str(spec: &str) -> Result<Self> {
        let fields = spec.split(':').collect::<Vec<_>>();
        let [attribute, flag, variable] = fields.as_slice() else {
            anyhow::bail!("field must be ATTRIBUTE:--FLAG:ENV");
        };
        ensure!(
            !attribute.is_empty()
                && flag.starts_with("--")
                && flag.len() > 2
                && !variable.is_empty()
                && variable
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "invalid field descriptor {spec}"
        );
        Ok(Self {
            attribute: (*attribute).to_owned(),
            flag: (*flag).to_owned(),
            variable: (*variable).to_owned(),
        })
    }
}

#[derive(Deserialize)]
struct List<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct Resource<T> {
    id: String,
    attributes: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    version_string: String,
    app_version_state: Option<String>,
    app_store_state: Option<String>,
}

impl Version {
    fn state(&self) -> &str {
        self.app_version_state
            .as_deref()
            .filter(|state| !state.is_empty())
            .or(self.app_store_state.as_deref())
            .unwrap_or_default()
    }
}

fn describe<'a>(versions: impl IntoIterator<Item = &'a Resource<Version>>) -> String {
    let results = versions
        .into_iter()
        .map(|item| {
            format!(
                "{} ({}, {})",
                item.attributes.version_string,
                item.attributes.state(),
                item.id
            )
        })
        .collect::<Vec<_>>();
    if results.is_empty() {
        "none".into()
    } else {
        results.join(", ")
    }
}

fn plan_version(
    all: &[Resource<Version>],
    target: &str,
    live: &[String],
    settled: &[String],
    editable: &[String],
) -> Result<Value> {
    ensure!(!target.is_empty(), "empty target version");
    ensure!(
        all.iter().all(|version| !version.id.is_empty()
            && !version.attributes.version_string.is_empty()
            && !version.attributes.state().is_empty()),
        "App Store version is missing an ID, version or state"
    );
    let is_live =
        |item: &Resource<Version>| live.iter().any(|state| state == item.attributes.state());
    let is_settled =
        |item: &Resource<Version>| settled.iter().any(|state| state == item.attributes.state());
    let is_editable = |item: &Resource<Version>| {
        editable
            .iter()
            .any(|state| state == item.attributes.state())
    };
    let unreleased = all
        .iter()
        .filter(|item| !is_live(item) && !is_settled(item))
        .collect::<Vec<_>>();
    let matching = all
        .iter()
        .filter(|item| item.attributes.version_string == target)
        .collect::<Vec<_>>();
    let candidates = unreleased
        .iter()
        .copied()
        .filter(|item| is_editable(item))
        .collect::<Vec<_>>();
    let only_editable = candidates.len() == unreleased.len();
    let has_live = all.iter().any(is_live);
    let (action, selected, reason) = match (matching.as_slice(), candidates.as_slice()) {
        ([item], _) if is_editable(item) && unreleased.iter().all(|other| other.id == item.id) => {
            ("update", Some(*item), String::new())
        }
        ([], [item]) if only_editable => ("adopt", Some(*item), String::new()),
        ([], []) if only_editable && has_live => ("create", None, String::new()),
        _ => (
            "stop",
            None,
            format!(
                "Cannot safely promote App Store version {target}; existing IOS versions: {}",
                describe(all)
            ),
        ),
    };
    Ok(json!({
        "action": action,
        "versionId": selected.map_or("", |item| item.id.as_str()),
        "fromVersion": selected.map_or("", |item| item.attributes.version_string.as_str()),
        "fromState": selected.map_or("", |item| item.attributes.state()),
        "reason": reason,
        "hasLive": has_live,
        "nonLiveSummary": describe(all.iter().filter(|item| !is_live(item))),
    }))
}

#[derive(Serialize)]
struct MetadataUpdate {
    id: String,
    flags: Vec<String>,
    missing: Vec<String>,
}

fn fields(resource: Resource<Map<String, Value>>, mapping: &[Field]) -> Result<MetadataUpdate> {
    ensure!(!resource.id.is_empty(), "resource is missing an ID");
    let mut update = MetadataUpdate {
        id: resource.id,
        flags: Vec::new(),
        missing: Vec::new(),
    };
    for field in mapping {
        let previous = match resource.attributes.get(&field.attribute) {
            None | Some(Value::Null) => "",
            Some(previous) => previous
                .as_str()
                .with_context(|| format!("{} is not a string", field.attribute))?,
        };
        let desired = env::var(&field.variable).unwrap_or_default();
        let trimmed = desired.trim();
        if trimmed.is_empty() && previous.is_empty() {
            update.missing.push(field.attribute.clone());
        } else if !trimmed.is_empty() && trimmed != previous {
            update.flags.push(field.flag.clone());
            update.flags.push(format!("@env:{}", field.variable));
        }
    }
    Ok(update)
}

fn plan_metadata(
    review_path: &Path,
    review_fields: &[Field],
    localization_fields: &[Field],
) -> Result<Value> {
    let review: Resource<Map<String, Value>> = serde_json::from_reader(
        File::open(review_path).with_context(|| format!("read {}", review_path.display()))?,
    )
    .context("decode TestFlight review details")?;
    let demo_missing = review.attributes.get("demoAccountRequired") == Some(&Value::Bool(true))
        && review
            .attributes
            .get("demoAccountName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .is_empty();
    let review = fields(review, review_fields)?;
    let listed: List<Resource<Map<String, Value>>> =
        serde_json::from_reader(io::stdin().lock()).context("decode TestFlight localizations")?;
    let mut localizations = Vec::new();
    let mut missing = review.missing.clone();
    if demo_missing {
        missing.push("demoAccountName".into());
    }
    for localization in listed.data {
        let locale = localization
            .attributes
            .get("locale")
            .and_then(Value::as_str)
            .context("localization is missing locale")?
            .to_owned();
        let mut update = fields(localization, localization_fields)?;
        for field in &mut update.missing {
            *field = format!("{field} ({locale})");
        }
        missing.extend(update.missing.iter().cloned());
        localizations.push(update);
    }
    if localizations.is_empty() {
        missing.push("beta app localization".into());
    }
    Ok(json!({
        "review": review,
        "localizations": localizations,
        "missing": missing.join(", "),
    }))
}

fn run(cli: Cli) -> Result<Value> {
    match cli.command {
        Command::Version {
            target,
            live,
            settled,
            editable,
        } => {
            let listed: List<Resource<Version>> =
                serde_json::from_reader(io::stdin().lock()).context("decode App Store versions")?;
            plan_version(&listed.data, &target, &live, &settled, &editable)
        }
        Command::Metadata {
            review,
            review_field,
            localization_field,
        } => plan_metadata(&review, &review_field, &localization_field),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(plan) => {
            println!("{plan}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
