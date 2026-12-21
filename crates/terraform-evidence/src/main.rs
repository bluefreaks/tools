mod check_inputs;
mod github;
mod manifest;
mod plan;
mod reconcile;
mod snapshot;
mod sources;

use std::{
    io,
    path::Path,
    process::{Command, ExitCode, Output, Stdio},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    version,
    about = "Collect Terraform plan, public output, and state snapshot evidence"
)]
struct Args {
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Run Terraform init and a plan, and record its outcome
    Plan(plan::Args),
    /// Confirm a Terraform source revision against CI and deployment records
    Reconcile(reconcile::Args),
    /// Compare a deploy revision with the applied revision and caller pathspecs on stdin
    SourcesSatisfied(sources::Compare),
    /// Check receipt ancestry and a pending write fence using receipt metadata on stdin
    CheckReceipt(sources::ReceiptArgs),
    /// Verify the build-time Terraform manifest on stdin and check for a pending write
    CheckInputs(check_inputs::Args),
    /// Validate a single public Terraform output from terraform output -json
    Manifest(manifest::Args),
    /// Create and verify an immutable snapshot of remote Terraform state
    Snapshot(snapshot::Args),
    /// Publish a public manifest in a GitHub environment and verify its stored value
    Publish(github::Publish),
    /// Record a deployment with an optional verified-success status
    Record(github::Record),
}

fn command_output(command: &mut Command, operation: &str) -> Result<Output> {
    let output = command
        .output()
        .with_context(|| format!("could not run {operation}"))?;
    if !output.stderr.is_empty() {
        use io::Write;
        io::stderr().write_all(&output.stderr)?;
    }
    ensure!(
        output.status.success(),
        "{operation} exited {}",
        output.status
    );
    Ok(output)
}

fn command_status(command: &mut Command, operation: &str) -> Result<()> {
    let status = command
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("could not run {operation}"))?;
    ensure!(status.success(), "{operation} exited {status}");
    Ok(())
}

fn read_json(path: &Path) -> Result<serde_json::Value> {
    serde_json::from_reader(
        std::fs::File::open(path).with_context(|| format!("cannot read {}", path.display()))?,
    )
    .with_context(|| format!("invalid JSON at {}", path.display()))
}

fn main() -> ExitCode {
    let result = match Args::parse().command {
        Operation::Plan(args) => plan::run(args),
        Operation::Reconcile(args) => reconcile::run(args).map(|()| 0),
        Operation::SourcesSatisfied(args) => sources::compare(args).map(|()| 0),
        Operation::CheckReceipt(args) => sources::receipt(args).map(|()| 0),
        Operation::CheckInputs(args) => check_inputs::run(args).map(|()| 0),
        Operation::Manifest(args) => manifest::run(args).map(|()| 0),
        Operation::Snapshot(args) => snapshot::run(args).map(|()| 0),
        Operation::Publish(args) => github::publish(args).map(|()| 0),
        Operation::Record(args) => github::record(args).map(|()| 0),
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
