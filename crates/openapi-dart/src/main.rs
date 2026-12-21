mod client;
mod emit_models;
mod lowering;
mod model;
mod operations;
mod output;
mod problems;
mod registry;
mod schema_checks;
mod values;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde::de::DeserializeOwned;
use std::{
    fs::File,
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(about = "Generate Dart sources from a resolved OpenAPI document")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Emit Dart REST clients and model files
    Client {
        #[arg(long)]
        contract: PathBuf,
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Print the OpenAPI path declared in the contract manifest
    SchemaPath {
        #[arg(long)]
        contract: PathBuf,
    },

    /// Emit problem constants and per-operation enums to stdout
    Problems {
        #[arg(long)]
        central_codes: PathBuf,
        #[arg(long)]
        contract: PathBuf,
        #[arg(long)]
        source_dir: PathBuf,
        #[arg(long)]
        exception_import: String,
        #[arg(long)]
        exception_type: String,
    },
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let source = File::open(path).with_context(|| format!("open {}", path.display()))?;
    serde_json::from_reader(BufReader::new(source))
        .with_context(|| format!("read JSON {}", path.display()))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::SchemaPath { contract } => client::read_schema_path(&contract)?,
        Command::Client {
            contract,
            config,
            output,
        } => {
            let document =
                serde_json::from_reader(io::stdin().lock()).context("read OpenAPI JSON")?;
            client::generate(
                &document,
                read_json(&contract)?,
                read_json(&config)?,
                &output,
            )?;
        }

        Command::Problems {
            central_codes,
            contract,
            source_dir,
            exception_import,
            exception_type,
        } => {
            let document =
                serde_json::from_reader(io::stdin().lock()).context("read OpenAPI JSON")?;
            let source = problems::generate(
                &document,
                read_json(&central_codes)?,
                read_json(&contract)?,
                &source_dir,
                &exception_import,
                &exception_type,
            )?;
            io::stdout().lock().write_all(source.as_bytes())?;
        }
    }
    Ok(())
}
