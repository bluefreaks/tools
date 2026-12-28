use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use regex::Regex;
use serde_json::Value;

mod archive;
mod bundle;
mod signing;
mod simulator;
mod sqlite;
mod with_simulator;

#[derive(Parser)]
#[command(about = "Validate and prepare local Xcode build inputs")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Render a numeric deployment version as an inherited xcconfig setting.
    DeploymentTarget {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        pointer: String,
        #[arg(long)]
        include_from: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        setting: String,
        #[arg(long)]
        header: String,
    },
    /// Resolve and verify provisioning profiles using asc and caller-supplied policy.
    ResolveSigningProfiles(Box<signing::ResolveSigningProfiles>),
    /// Check a built app and its extensions against a release policy.
    VerifyBundle(bundle::VerifyBundle),
    /// Compare archived Firebase and bundle metadata before symbol upload.
    VerifyFirebaseArchive(archive::VerifyFirebaseArchive),
    #[command(flatten)]
    Simulator(simulator::Command),
    /// Run a command with a new booted iPhone simulator and delete the simulator afterwards.
    WithSimulator(with_simulator::WithSimulator),
    #[command(flatten)]
    Sqlite(sqlite::Command),
}

fn main() -> Result<ExitCode> {
    match Cli::parse().command {
        Command::DeploymentTarget {
            input,
            pointer,
            include_from,
            output,
            setting,
            header,
        } => {
            ensure!(
                Regex::new(r"^[A-Z][A-Z0-9_]*$")?.is_match(&setting),
                "Invalid setting name"
            );
            ensure!(
                !header.contains(['\r', '\n']),
                "Header must be a single line"
            );
            let include = output
                .file_name()
                .and_then(|s| s.to_str())
                .context("Output needs a UTF-8 file name")?;
            let config = fs::read_to_string(&include_from)
                .with_context(|| format!("Read {}", include_from.display()))?;
            let include_pattern = Regex::new(&format!(
                r#"(?m)^#include[ \t]+"{}"[ \t]*(?://[^\r\n]*)?\r?$"#,
                regex::escape(include)
            ))?;
            let override_pattern = Regex::new(&format!(
                r"(?m)^[ \t]*{}(?:\[[^\]\r\n]*\])?[ \t]*=",
                setting
            ))?;
            ensure!(
                include_pattern.is_match(&config) && !override_pattern.is_match(&config),
                "{} must include {include} and inherit {setting}",
                include_from.display()
            );

            let input_json: Value = serde_json::from_slice(
                &fs::read(&input).with_context(|| format!("Read {}", input.display()))?,
            )?;
            let version = input_json
                .pointer(&pointer)
                .and_then(Value::as_str)
                .context("Deployment version must be a string")?;
            ensure!(
                Regex::new(r"^[1-9][0-9]*(?:\.[0-9]+){1,2}$")?.is_match(version),
                "Expected a major.minor[.patch] deployment version"
            );
            let contents = format!("// {header}\n{setting} = {version}\n");
            let permissions = fs::metadata(&output).map_or_else(
                |_| fs::Permissions::from_mode(0o644),
                |metadata| metadata.permissions(),
            );
            let mut temporary = tempfile::Builder::new()
                .permissions(permissions)
                .tempfile_in(
                    output
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .unwrap_or_else(|| std::path::Path::new(".")),
                )?;
            temporary.write_all(contents.as_bytes())?;
            temporary
                .persist(&output)
                .with_context(|| format!("Replace {}", output.display()))?;
        }
        Command::ResolveSigningProfiles(options) => options.run()?,
        Command::VerifyBundle(options) => options.run()?,
        Command::VerifyFirebaseArchive(options) => options.run()?,
        Command::Simulator(command) => command.run()?,
        Command::Sqlite(command) => command.run()?,
        Command::WithSimulator(options) => return options.run(),
    }
    io::stdout().flush()?;
    Ok(ExitCode::SUCCESS)
}
