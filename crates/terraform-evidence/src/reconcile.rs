use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};

use crate::github::Deployments;
use crate::review::{Pending, approvals};
use crate::sources::{Paths, inputs_unchanged, is_ancestor, satisfied, sha, write_pending};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    /// Report the approval range of a revision that nothing will apply
    Preview,
    Prepare,
    Confirm,
    Recover,
}

#[derive(Parser)]
pub struct Args {
    #[arg(long)]
    repo: String,
    #[arg(long)]
    branch: String,
    #[arg(long)]
    remote_ref: String,
    #[arg(long)]
    environment: String,
    /// Environment that must converge before this environment
    #[arg(long)]
    prerequisite: Option<String>,
    #[arg(long, value_enum)]
    mode: Mode,
    #[arg(long)]
    api_version: String,
    #[arg(long)]
    actor: String,
    /// Revision to preview; defaults to HEAD
    #[arg(long)]
    revision: Option<String>,
    /// Commit trailer that carries the digest of an approved change
    #[arg(long, value_name = "KEY")]
    approval_trailer: String,
    #[arg(long)]
    receipt_task: String,
    #[arg(long)]
    intent_task: String,
    /// JSON file with checkout pathspecs and environment-specific input pathspecs
    #[arg(long)]
    paths: PathBuf,
    /// Executable that checks whether a specific revision passed its prerequisite CI
    #[arg(long)]
    verdict_program: PathBuf,
    #[arg(long, allow_hyphen_values = true)]
    verdict_arg: Vec<OsString>,
    #[arg(long)]
    output: PathBuf,
}

struct State {
    applied: Option<Applied>,
    /// The last revision a record covers in full
    complete: Option<String>,
    has_intent: bool,
}

struct Applied {
    sha: String,
    pending: Option<Pending>,
}

fn git(arguments: &[&str]) -> Result<String> {
    let output = super::command_output(Command::new("git").args(arguments), "git")?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn main_sha(args: &Args) -> Result<String> {
    let endpoint = format!("repos/{}/git/ref/heads/{}", args.repo, args.branch);
    let response = super::github::read(&args.api_version, &[&endpoint, "--jq", ".object.sha"])?;
    sha(&response)?;
    Ok(response)
}

fn verdict(args: &Args, sha: &str) -> Result<bool> {
    let out = super::command_output(
        Command::new(&args.verdict_program)
            .args(&args.verdict_arg)
            .arg(sha),
        "Terraform prerequisite CI verdict",
    )?;
    match std::str::from_utf8(&out.stdout)?.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => bail!("invalid prerequisite CI verdict"),
    }
}

fn state(args: &Args, environment: &str) -> Result<State> {
    let deployments = Deployments {
        repo: &args.repo,
        version: &args.api_version,
        environment,
        actor: &args.actor,
    };
    let receipts = deployments.records(&args.receipt_task)?;
    let intent = deployments.records(&args.intent_task)?.into_iter().next();
    for record in receipts.iter().chain(&intent) {
        sha(&record.sha)?;
    }
    let mut applied = None;
    if let Some(receipt) = receipts.first()
        && receipt.source_ref == receipt.sha
        && !write_pending(Some(receipt.id), intent.as_ref().map(|intent| intent.id))
        && deployments.succeeded(receipt.id)?
    {
        applied = Some(Applied {
            sha: receipt.sha.clone(),
            pending: receipt.pending()?,
        });
    }
    let mut complete = None;
    for receipt in &receipts {
        if receipt.pending()?.is_none() && deployments.succeeded(receipt.id)? {
            complete = Some(receipt.sha.clone());
            break;
        }
    }
    Ok(State {
        applied,
        complete,
        has_intent: intent.is_some(),
    })
}

fn converged(
    args: &Args,
    paths: &Paths,
    history: &BTreeMap<&str, usize>,
    candidate: &str,
    environment: &str,
    applied: Option<&Applied>,
) -> Result<bool> {
    let Some(Applied { sha: applied, .. }) = applied else {
        return Ok(false);
    };
    ensure!(
        history.contains_key(applied.as_str()) || is_ancestor(Path::new("."), applied, candidate)?,
        "Terraform receipt for {environment} is outside {}",
        args.branch
    );
    let specs = paths
        .environment
        .get(environment)
        .context("missing Terraform environment pathspecs")?;
    satisfied(Path::new("."), &args.remote_ref, candidate, applied, specs)
}

fn notice(message: &str) -> Result<()> {
    eprintln!("::notice::{message}");
    Ok(())
}

pub fn run(args: Args) -> Result<()> {
    let paths: Paths = serde_json::from_value(super::read_json(&args.paths)?)?;
    let candidate = git(&["rev-parse", args.revision.as_deref().unwrap_or("HEAD")])?;
    sha(&candidate)?;
    let current_state = state(&args, &args.environment)?;
    let approval_range = current_state
        .complete
        .as_ref()
        .map_or_else(String::new, |complete| format!("{complete}..{candidate}"));
    super::plan::append(&args.output, &format!("approval_range={approval_range}"))?;
    if args.mode == Mode::Preview {
        let held = current_state
            .applied
            .and_then(|applied| applied.pending)
            .map_or_else(String::new, |pending| {
                pending.digests.into_iter().collect::<Vec<_>>().join(" ")
            });
        super::plan::append(&args.output, &format!("already_held={held}"))?;
        return Ok(());
    }
    let tip = main_sha(&args)?;
    let superseded = "Terraform checkout superseded.";
    let history_text = git(&["rev-list", "--first-parent", &args.remote_ref])?;
    let history: BTreeMap<_, _> = history_text
        .lines()
        .enumerate()
        .map(|(index, revision)| (revision, index))
        .collect();
    let (Some(tested), Some(current)) =
        (history.get(candidate.as_str()), history.get(tip.as_str()))
    else {
        return notice(superseded);
    };
    if tested < current
        || (candidate != tip
            && !inputs_unchanged(Path::new("."), &candidate, &tip, &paths.checkout)?)
    {
        return notice(superseded);
    }
    if args.mode == Mode::Recover && (!current_state.has_intent || current_state.applied.is_some())
    {
        return Ok(());
    }
    if !verdict(&args, &candidate)? {
        return notice("No Terraform CI verdict.");
    }
    if args.mode == Mode::Prepare
        && converged(
            &args,
            &paths,
            &history,
            &candidate,
            &args.environment,
            current_state.applied.as_ref(),
        )?
    {
        match &current_state.applied {
            Some(applied) if applied.pending.is_some() => {
                let since = format!("{}..{candidate}", applied.sha);
                if approvals(&args.approval_trailer, &since)?.is_empty() {
                    return notice("Changes are still held for approval.");
                }
            }
            _ => return notice("Inputs already converged."),
        }
    }
    let mut held = None;
    if let Some(prerequisite) = args.prerequisite.as_ref() {
        let earlier = state(&args, prerequisite)?.applied;
        if !converged(
            &args,
            &paths,
            &history,
            &candidate,
            prerequisite,
            earlier.as_ref(),
        )? {
            return notice(&format!("Wait for {prerequisite}."));
        }
        held = earlier.and_then(|applied| applied.pending);
    }
    if tip != main_sha(&args)? {
        return notice(superseded);
    }
    // The caller compares these with its own plan, because a held record applied nothing.
    let held = held.map_or_else(
        || Ok(String::new()),
        |pending| serde_json::to_string(&pending.addresses),
    )?;
    super::plan::append(&args.output, &format!("prerequisite_held={held}"))?;
    super::plan::append(&args.output, &format!("sha={candidate}"))
}
