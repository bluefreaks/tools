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
#[command(about = "Plan TestFlight metadata changes")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
