use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    pub checkout: Vec<String>,
    pub environment: BTreeMap<String, Vec<String>>,
}

#[derive(Parser)]
pub struct Compare {
    #[arg(long)]
    root: PathBuf,
    #[arg(long)]
    main_ref: String,
    #[arg(long)]
    candidate: String,
    #[arg(long)]
    applied: String,
}

#[derive(Parser)]
pub struct ReceiptArgs {
    #[arg(long)]
    root: PathBuf,
    #[arg(long)]
    main_ref: String,
    #[arg(long)]
    environment: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: u64,
    sha: String,
    #[serde(rename = "ref")]
    source_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    receipt: Option<Receipt>,
    intent_id: Option<u64>,
}

pub fn sha(text: &str) -> Result<&str> {
    ensure!(
        (text.len() == 40 || text.len() == 64)
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "invalid Git revision"
    );
    Ok(text)
}

pub fn is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let status = Command::new("git")
        .current_dir(root)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .stdin(Stdio::null())
        .status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("git merge-base failed for {ancestor} and {descendant}"),
    }
}

pub fn inputs_unchanged(root: &Path, before: &str, after: &str, specs: &[String]) -> Result<bool> {
    ensure!(
        !specs.is_empty(),
        "no pathspecs supplied for Terraform input comparison"
    );
    let out = super::command_output(
        Command::new("git")
            .current_dir(root)
            .args(["diff", "--name-only", "--no-renames", before, after, "--"])
            .args(specs),
        "git diff",
    )?;
    Ok(out.stdout.is_empty())
}

pub fn satisfied(
    root: &Path,
    main_ref: &str,
    candidate: &str,
    applied: &str,
    specs: &[String],
) -> Result<bool> {
    Ok(is_ancestor(root, candidate, applied)?
        || (is_ancestor(root, candidate, main_ref)?
            && inputs_unchanged(root, applied, candidate, specs)?))
}

pub fn compare(args: Compare) -> Result<()> {
    validate_main_ref(&args.main_ref)?;
    let specs: Vec<String> = serde_json::from_reader(io::stdin().lock())
        .context("expected Terraform input pathspecs as a JSON array")?;
    ensure!(
        !specs.is_empty(),
        "no pathspecs supplied for Terraform input comparison"
    );
    println!(
        "{}",
        satisfied(
            &args.root,
            &args.main_ref,
            sha(&args.candidate)?,
            sha(&args.applied)?,
            &specs,
        )?
    );
    Ok(())
}

pub fn write_pending(receipt: Option<u64>, intent_id: Option<u64>) -> bool {
    intent_id.is_some_and(|intent| receipt.is_none_or(|receipt| intent > receipt))
}

pub fn receipt(args: ReceiptArgs) -> Result<()> {
    validate_main_ref(&args.main_ref)?;
    let observation: Observation = serde_json::from_reader(io::stdin().lock())
        .context("invalid Terraform receipt evidence")?;
    let receipt = observation.receipt;
    ensure!(
        !write_pending(
            receipt.as_ref().map(|receipt| receipt.id),
            observation.intent_id
        ),
        "Terraform write in progress in {}",
        args.environment
    );
    let receipt = receipt.filter(|record| record.id > 0 && record.source_ref == record.sha);
    if let Some(receipt) = receipt
        && is_ancestor(&args.root, sha(&receipt.sha)?, &args.main_ref)?
    {
        return Ok(());
    }
    bail!(
        "No successful Terraform receipt on main in {}",
        args.environment
    )
}

fn validate_main_ref(main_ref: &str) -> Result<()> {
    ensure!(
        main_ref.starts_with("refs/"),
        "expected a full Git reference"
    );
    Ok(())
}
