use std::io;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde_json::Value;

use crate::{
    github::{Deployments, environment_token, environment_variable},
    sources::write_pending,
};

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
    manifest_name: String,
    #[arg(long)]
    manifest_token_env: String,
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
    let token = environment_token(&args.manifest_token_env)?;
    let deployments = Deployments {
        repo: &args.repo,
        version: &args.api_version,
        environment: &args.environment,
        actor: &args.actor,
    };
    // Reading the receipt after the manifest could pair stale inputs with a newer success.
    let mut receipt_id = None;
    for record in deployments.records(&args.receipt_task)? {
        if deployments.succeeded(record.id)? {
            receipt_id = Some(record.id);
            break;
        }
    }
    let published: Value = serde_json::from_str(&environment_variable(
        &args.api_version,
        &args.repo,
        &args.environment,
        &args.manifest_name,
        &token,
    )?)
    .context("invalid published Terraform manifest JSON")?;
    let published = published
        .as_object()
        .context("published Terraform manifest is not an object")?;
    let mut changed = expected
        .iter()
        .filter(|(key, value)| published.get(*key) != Some(*value))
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
        !write_pending(receipt_id, intent_id),
        "Terraform write pending ({} > {}) in {}.",
        intent_id.unwrap_or(0),
        receipt_id.unwrap_or(0),
        args.environment
    );
    Ok(())
}
