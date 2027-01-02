use std::io;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde_json::Value;

use crate::{github::Deployments, sources::write_pending};

#[derive(Parser)]
pub struct Args {
    #[arg(long)]
    repo: String,
    #[arg(long)]
    environment: String,
    #[arg(long)]
    actor: String,
    #[arg(long)]
    receipt_task: String,
    #[arg(long)]
    intent_task: String,
    #[arg(long)]
    api_version: String,
}

pub fn run(args: Args) -> Result<()> {
    let expected: Value = serde_json::from_reader(io::stdin().lock())
        .context("invalid build-time Terraform inputs JSON")?;
    let expected = expected
        .get("manifest")
        .and_then(Value::as_object)
        .context("build-time Terraform inputs have no object manifest")?;
    ensure!(
        expected.values().all(Value::is_string),
        "build-time Terraform inputs contain a non-string value"
    );
    let deployments = Deployments {
        repo: &args.repo,
        version: &args.api_version,
        environment: &args.environment,
        actor: &args.actor,
    };
    let mut receipt = None;
    for record in deployments.records(&args.receipt_task)? {
        if deployments.succeeded(record.id)? {
            receipt = Some(record);
            break;
        }
    }
    let receipt = receipt
        .with_context(|| format!("no applied Terraform revision in {}", args.environment))?;
    let applied = receipt
        .payload
        .get("manifest")
        .and_then(Value::as_object)
        .context("Terraform deployment record has no object manifest")?;
    let mut changed = expected
        .iter()
        .filter(|(key, value)| applied.get(*key) != Some(*value))
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>();
    changed.sort_unstable();
    ensure!(
        changed.is_empty(),
        "Terraform inputs changed after the build in {}: {}",
        args.environment,
        changed.join(", ")
    );

    let intent_id = deployments
        .records(&args.intent_task)?
        .first()
        .map(|record| record.id);
    ensure!(
        !write_pending(Some(receipt.id), intent_id),
        "Terraform write pending ({} > {}) in {}.",
        intent_id.unwrap_or(0),
        receipt.id,
        args.environment
    );
    Ok(())
}
