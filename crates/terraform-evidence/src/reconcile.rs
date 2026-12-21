use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};

use crate::github::Deployments;
use crate::sources::{Paths, inputs_unchanged, is_ancestor, satisfied, sha, write_pending};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    Prepare,
    Confirm,
    Manual,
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
    applied: Option<String>,
    has_intent: bool,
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
    let receipt = deployments.records(&args.receipt_task)?.into_iter().next();
    let intent = deployments.records(&args.intent_task)?.into_iter().next();
    for record in receipt.iter().chain(&intent) {
        sha(&record.sha)?;
    }
    let mut applied = None;
    if let Some(receipt) = receipt.filter(|receipt| {
        receipt.source_ref == receipt.sha
            && !write_pending(Some(receipt.id), intent.as_ref().map(|intent| intent.id))
    }) && deployments.succeeded(receipt.id)?
    {
        applied = Some(receipt.sha);
    }
    Ok(State {
        applied,
        has_intent: intent.is_some(),
    })
}

fn converged(
    args: &Args,
    paths: &Paths,
    history: &BTreeMap<&str, usize>,
    candidate: &str,
    environment: &str,
    state: State,
) -> Result<bool> {
    let Some(applied) = state.applied else {
        return Ok(false);
    };
    ensure!(
        history.contains_key(applied.as_str()) || is_ancestor(Path::new("."), &applied, candidate)?,
        "Terraform receipt for {environment} is outside {}",
        args.branch
    );
    let specs = paths
        .environment
        .get(environment)
        .context("missing Terraform environment pathspecs")?;
    satisfied(Path::new("."), &args.remote_ref, candidate, &applied, specs)
}

fn notice(message: &str) -> Result<()> {
    eprintln!("::notice::{message}");
    Ok(())
}

pub fn run(args: Args) -> Result<()> {
    let paths: Paths = serde_json::from_value(super::read_json(&args.paths)?)?;
    let candidate = git(&["rev-parse", "HEAD"])?;
    sha(&candidate)?;
    let tip = main_sha(&args)?;
    let superseded = "Terraform checkout superseded.";
    if args.mode == Mode::Manual && candidate != tip {
        return notice(superseded);
    }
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
    if args.mode == Mode::Recover {
        let current = state(&args, &args.environment)?;
        if !current.has_intent || current.applied.is_some() {
            return Ok(());
        }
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
            state(&args, &args.environment)?,
        )?
    {
        return notice("Inputs already converged.");
    }
    if let Some(prerequisite) = args.prerequisite.as_ref()
        && !converged(
            &args,
            &paths,
            &history,
            &candidate,
            prerequisite,
            state(&args, prerequisite)?,
        )?
    {
        return notice(&format!("Wait for {prerequisite}."));
    }
    if tip != main_sha(&args)? {
        return notice(superseded);
    }
    super::plan::append(&args.output, &format!("sha={candidate}"))
}
