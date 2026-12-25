mod constraints;
mod document;
mod model;
mod operation;
mod problem;
mod projection;
mod prove;
mod schema;

use std::io::{self, Write};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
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
    Batch,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    server: Value,
    clients: Vec<Client>,
    #[serde(default)]
    profile: Profile,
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

fn batch() -> Result<bool> {
    let Batch {
        server,
        clients,
        profile,
    } = serde_json::from_reader(io::stdin().lock())
        .context("invalid batch JSON on standard input")?;
    operation::validate(&server).context("server contract")?;
    anyhow::ensure!(!clients.is_empty(), "no client contracts supplied");
    let mut passed = true;
    let results: Vec<_> = clients
        .into_iter()
        .map(|client| {
            let selection = Selection {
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

fn main() -> ExitCode {
    let Command::Batch = Cli::parse().command;
    match batch() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(2)
        }
    }
}
