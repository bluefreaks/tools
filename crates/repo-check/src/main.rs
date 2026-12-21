mod branch;
mod docs;
mod git;
mod hygiene;
mod secrets;
mod terms;
mod trailer;

use std::{fs, path::Path, process::ExitCode};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde::de::DeserializeOwned;

#[derive(Parser)]
#[command(about = "Validate repository files, terminology, commit metadata, and secret scan scope")]
struct Cli {
    #[command(subcommand)]
    command: Check,
}

#[derive(Subcommand)]
enum Check {
    /// Verify a branch name against Git and a caller-provided expression.
    Branch(branch::Args),
    /// Verify Markdown headings, table shape, and content limits.
    Docs(docs::Args),
    /// Verify paths, file sizes, modes, JSON, and text policies.
    Hygiene(hygiene::Args),
    /// Run Gitleaks over the selected Git range, index, or working tree.
    Secrets(secrets::Args),
    /// Check source and localization copy against terminology rules.
    Terms(terms::Args),
    /// Verify commit message rules in a file or a commit range.
    Trailers(trailer::Args),
}

fn config<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = fs::read_to_string(path).with_context(|| format!("open {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

fn report(errors: Vec<String>, success: &str) -> bool {
    if errors.is_empty() {
        if !success.is_empty() {
            println!("{success}");
        }
        return true;
    }
    for error in errors {
        eprintln!("{error}");
    }
    false
}

fn run(check: Check) -> Result<bool> {
    match check {
        Check::Branch(args) => branch::run(args),
        Check::Docs(args) => docs::run(args),
        Check::Hygiene(args) => hygiene::run(args),
        Check::Secrets(args) => secrets::run(args),
        Check::Terms(args) => terms::run(args),
        Check::Trailers(args) => trailer::run(args),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("repo-check: {error:#}");
            ExitCode::FAILURE
        }
    }
}
