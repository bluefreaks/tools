mod constraints;
mod document;
mod model;
mod operation;
mod problem;
mod projection;
mod prove;
mod schema;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::Finding;
use crate::operation::{Decoder, Profile, Selection};

#[derive(Parser)]
#[command(about = "Check whether an OpenAPI server contract supports an existing client")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Compare a batch of clients against one server JSON value from standard input
    Batch {
        #[arg(long)]
        profile: Option<PathBuf>,
    },
    /// Compare one client contract with a server contract
    Compare {
        #[arg(long)]
        client: PathBuf,
        #[arg(long)]
        server: PathBuf,
        #[arg(long)]
        decoder: Option<PathBuf>,
        #[arg(long)]
        profile: Option<PathBuf>,
        #[arg(long)]
        operation: Option<String>,
        #[arg(long)]
        ids_extension: Option<String>,
        #[arg(long, value_enum, default_value = "text")]
        format: Format,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Json,
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let data = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_slice(&data).with_context(|| format!("invalid JSON in {}", path.display()))
}

fn optional_json<T: Default + DeserializeOwned>(path: Option<PathBuf>) -> Result<T> {
    path.as_deref().map_or_else(|| Ok(T::default()), read_json)
}

fn report(findings: &[Finding], format: Format) -> Result<bool> {
    let mut out = io::stdout().lock();
    match format {
        Format::Json => {
            serde_json::to_writer(&mut out, findings)?;
            writeln!(out)?;
        }
        Format::Text => {
            for finding in findings {
                if let Some(diagnostic) = finding.verdict.diagnostic() {
                    writeln!(out, "{diagnostic}")?;
                }
            }
        }
    }
    Ok(findings.iter().all(|finding| finding.verdict.proven()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    server: Value,
    clients: Vec<Client>,
    profile: Option<Profile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Client {
    contract: Value,
    #[serde(default)]
    decoder: Decoder,
    ids_extension: Option<String>,
    #[serde(default)]
    same_source: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum BatchResult {
    Compared { findings: Vec<Finding> },
    Unreadable { error: String },
}

fn batch(profile_path: Option<PathBuf>) -> Result<bool> {
    let Batch {
        server,
        clients,
        profile,
    } = serde_json::from_reader(io::stdin().lock())
        .context("invalid batch JSON on standard input")?;
    anyhow::ensure!(
        profile.is_none() || profile_path.is_none(),
        "specify profile in standard input or --profile"
    );
    let profile = profile.map_or_else(|| optional_json(profile_path), Ok)?;
    operation::validate(&server).context("server contract")?;
    anyhow::ensure!(!clients.is_empty(), "no client contracts supplied");
    let mut passed = true;
    let results: Vec<_> = clients
        .into_iter()
        .map(|client| {
            let selection = Selection {
                operation: None,
                ids_extension: client.ids_extension.as_deref(),
                same_source: client.same_source,
            };
            match operation::compare(
                &client.contract,
                &server,
                &client.decoder,
                &profile,
                selection,
            ) {
                Ok(findings) => {
                    passed &= findings.iter().all(|finding| finding.verdict.proven());
                    BatchResult::Compared { findings }
                }
                Err(error) => {
                    passed = false;
                    BatchResult::Unreadable {
                        error: format!("{error:#}"),
                    }
                }
            }
        })
        .collect();
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &results)?;
    writeln!(out)?;
    Ok(passed)
}

fn run(cli: Cli) -> Result<bool> {
    match cli.command {
        Command::Batch { profile } => batch(profile),
        Command::Compare {
            client,
            server,
            decoder,
            profile,
            operation,
            ids_extension,
            format,
        } => {
            let client: Value = read_json(&client)?;
            let server: Value = read_json(&server)?;
            let decoder: Decoder = optional_json(decoder)?;
            let profile: Profile = optional_json(profile)?;
            let selection = Selection {
                operation: operation.as_deref(),
                ids_extension: ids_extension.as_deref(),
                same_source: false,
            };
            report(
                &operation::compare(&client, &server, &decoder, &profile, selection)?,
                format,
            )
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(2)
        }
    }
}
