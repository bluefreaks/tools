use std::{
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;

use crate::{
    review::approvals,
    sources::{Paths, inputs_unchanged, sha},
};

#[derive(Parser)]
pub struct Args {
    #[arg(long)]
    repo: String,
    /// Workflow that plans a revision, started from the default branch with the inputs
    /// `environment`, `mode=plan` and `revision`
    #[arg(long)]
    workflow: String,
    #[arg(long)]
    branch: String,
    /// JSON file with checkout pathspecs and environment-specific input pathspecs
    #[arg(long)]
    paths: PathBuf,
    /// Commit trailer that carries the digest of an approved change
    #[arg(long, value_name = "KEY")]
    approval_trailer: String,
    #[arg(long, default_value = "HEAD")]
    revision: String,
    #[arg(long, default_value = "origin")]
    remote: String,
    #[arg(long)]
    api_version: String,
    #[arg(long, default_value_t = 900)]
    timeout_seconds: u64,
}

#[derive(Deserialize)]
struct Dispatched {
    workflow_run_id: u64,
}

#[derive(Deserialize)]
struct Run {
    status: String,
    conclusion: Option<String>,
    html_url: String,
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
}

#[derive(Deserialize)]
struct Annotation {
    annotation_level: String,
    title: Option<String>,
    message: String,
}

/// A remote ref that lets the workflow fetch a commit no branch has, deleted on every exit.
struct Published<'a> {
    remote: &'a str,
    name: String,
}

impl Drop for Published<'_> {
    fn drop(&mut self) {
        let _ = Command::new("git")
            .args([
                "push",
                "--quiet",
                "--no-verify",
                self.remote,
                "--delete",
                &self.name,
            ])
            .status();
    }
}

fn git(arguments: &[&str]) -> Result<String> {
    let output = super::command_output(Command::new("git").args(arguments), "git")?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Whether a revision that already passed has the same inputs and approvals as this one.
fn passed_before(record: &Path, revision: &str, specs: &[String], key: &str) -> Result<bool> {
    let Ok(previous) = std::fs::read_to_string(record) else {
        return Ok(false);
    };
    let previous = previous.trim();
    if sha(previous).is_err()
        || git(&["cat-file", "-e", &format!("{previous}^{{commit}}")]).is_err()
    {
        return Ok(false);
    }
    Ok(inputs_unchanged(Path::new("."), previous, revision, specs)?
        && approvals(key, &format!("{previous}..{revision}"))?.is_empty())
}

pub fn run(args: Args) -> Result<()> {
    let paths: Paths = serde_json::from_value(super::read_json(&args.paths)?)?;
    let revision = git(&["rev-parse", &format!("{}^{{commit}}", args.revision)])?;
    sha(&revision)?;
    let upstream = git(&[
        "merge-base",
        &format!("{}/{}", args.remote, args.branch),
        &revision,
    ])?;
    let record = PathBuf::from(git(&["rev-parse", "--git-common-dir"])?).join("terraform-preview");
    let mut environments = Vec::new();
    for (environment, specs) in &paths.environment {
        if !inputs_unchanged(Path::new("."), &upstream, &revision, specs)? {
            environments.push((environment, specs));
        }
    }
    let mut unseen = Vec::new();
    for (environment, specs) in environments {
        let record = record.with_extension(environment);
        if !passed_before(&record, &revision, specs, &args.approval_trailer)? {
            unseen.push((environment, record));
        }
    }
    if unseen.is_empty() {
        return Ok(());
    }

    let published = Published {
        remote: &args.remote,
        name: format!("refs/terraform-preview/{revision}"),
    };
    super::command_status(
        Command::new("git").args([
            "push",
            "--quiet",
            "--no-verify",
            &args.remote,
            &format!("+{revision}:{}", published.name),
        ]),
        "git push",
    )?;
    let mut runs = Vec::new();
    for (environment, record) in unseen {
        let endpoint = format!(
            "repos/{}/actions/workflows/{}/dispatches",
            args.repo, args.workflow
        );
        let response = super::github::read(
            &args.api_version,
            &[
                &endpoint,
                "--method",
                "POST",
                "-f",
                &format!("ref={}", args.branch),
                "-f",
                &format!("inputs[environment]={environment}"),
                "-f",
                "inputs[mode]=plan",
                "-f",
                &format!("inputs[revision]={revision}"),
            ],
        )?;
        let dispatched: Dispatched =
            serde_json::from_str(&response).context("workflow dispatch returned no run")?;
        runs.push((environment, record, dispatched.workflow_run_id));
    }

    let deadline = Instant::now() + Duration::from_secs(args.timeout_seconds);
    let mut held = Vec::new();
    for (environment, record, id) in runs {
        let run = finished(&args, id, deadline)?;
        if run.conclusion.as_deref() == Some("success") {
            std::fs::write(&record, &revision)?;
            println!("{environment}: nothing in this plan needs approval");
            continue;
        }
        println!("{environment}: {}", run.html_url);
        report(&args, id)?;
        held.push(environment.as_str());
    }
    ensure!(
        held.is_empty(),
        "The plan for {} did not pass.",
        held.join(" and ")
    );
    Ok(())
}

fn finished(args: &Args, id: u64, deadline: Instant) -> Result<Run> {
    let endpoint = format!("repos/{}/actions/runs/{id}", args.repo);
    loop {
        let run: Run = serde_json::from_str(&super::github::read(&args.api_version, &[&endpoint])?)
            .context("invalid workflow run")?;
        if run.status == "completed" {
            return Ok(run);
        }
        if Instant::now() >= deadline {
            bail!("{} did not finish in time", run.html_url);
        }
        thread::sleep(Duration::from_secs(5));
    }
}

fn report(args: &Args, id: u64) -> Result<()> {
    let endpoint = format!("repos/{}/actions/runs/{id}/jobs", args.repo);
    let jobs: Jobs = serde_json::from_str(&super::github::read(&args.api_version, &[&endpoint])?)
        .context("invalid workflow jobs")?;
    for job in jobs.jobs {
        let endpoint = format!("repos/{}/check-runs/{}/annotations", args.repo, job.id);
        let annotations: Vec<Annotation> =
            serde_json::from_str(&super::github::read(&args.api_version, &[&endpoint])?)
                .context("invalid job annotations")?;
        // GitHub adds an untitled one for the exit status.
        let titled = |one: &Annotation| one.title.as_ref().is_some_and(|title| !title.is_empty());
        let named = annotations.iter().any(titled);
        for annotation in annotations.iter().filter(|annotation| {
            annotation.annotation_level == "failure" && titled(annotation) == named
        }) {
            println!(
                "  {}{}",
                annotation
                    .title
                    .as_ref()
                    .map_or_else(String::new, |title| format!("[{title}] ")),
                annotation.message
            );
        }
    }
    Ok(())
}
