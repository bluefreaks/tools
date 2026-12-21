use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use wait_timeout::ChildExt;

#[derive(Parser)]
#[command(about = "Find and verify GitHub Actions baselines")]
struct Cli {
    #[arg(long, global = true, default_value = ".")]
    root: PathBuf,
    #[command(subcommand)]
    command: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Print the newest eligible first-parent ancestor or an all-zero SHA.
    Base {
        #[command(flatten)]
        workflow: Workflow,
        #[arg(long, value_parser = parse_sha)]
        head: String,
        #[arg(long)]
        invalidate_on_failure: Option<String>,
    },
    /// Print whether the latest eligible run for a SHA has a successful job.
    Has {
        #[command(flatten)]
        workflow: Workflow,
        #[arg(long, value_parser = parse_sha)]
        head: String,
        #[arg(long)]
        job: String,
    },
    /// Print the newest first-parent SHA with a successful job, if present.
    Latest {
        #[command(flatten)]
        workflow: Workflow,
        #[arg(long)]
        job: String,
        #[arg(long, requires = "compare_path")]
        compare_ref: Vec<String>,
        #[arg(long, requires = "compare_ref")]
        compare_path: Vec<String>,
    },
}

#[derive(Args)]
struct Workflow {
    #[arg(long)]
    repo: String,
    #[arg(long)]
    branch: String,
    #[arg(long)]
    workflow: String,
    #[arg(long, required = true)]
    event: Vec<String>,
    #[arg(long)]
    ignore: Vec<String>,
}

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    event: String,
    status: String,
    head_sha: String,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    name: String,
    conclusion: Option<String>,
}

fn main() -> Result<()> {
    let Cli { root, command } = Cli::parse();
    match command {
        Mode::Base {
            workflow,
            head,
            invalidate_on_failure,
        } => {
            let ancestors = first_parents(&root, &format!("{head}^"))?;
            let runs = workflow.runs(None)?;
            let cutoff = invalidate_on_failure.as_ref().and_then(|event| {
                runs.iter()
                    .filter(|run| {
                        run.event == *event
                            && matches!(run.conclusion.as_deref(), Some("success" | "failure"))
                    })
                    .max_by_key(|run| run.id)
                    .filter(|run| !run.success())
                    .map(|run| run.id)
            });
            let latest = workflow.latest_per_sha(&runs);
            let baseline = ancestors.iter().find(|sha| {
                latest
                    .get(sha.as_str())
                    .is_some_and(|run| run.success() && cutoff.is_none_or(|id| run.id > id))
            });
            println!(
                "{}",
                baseline.map_or("0000000000000000000000000000000000000000", String::as_str)
            );
        }
        Mode::Has {
            workflow,
            head,
            job,
        } => {
            let runs = workflow.runs(Some(&head))?;
            let latest = workflow.latest_per_sha(&runs);
            let success = if let Some(run) = latest.get(head.as_str()) {
                workflow.job_passed(run.id, &job)?
            } else {
                false
            };
            println!("{success}");
        }
        Mode::Latest {
            workflow,
            job,
            compare_ref,
            compare_path,
        } => {
            let runs = workflow.runs(None)?;
            let latest = workflow.latest_per_sha(&runs);
            for sha in first_parents(&root, "HEAD")? {
                if let Some(run) = latest.get(sha.as_str())
                    && workflow.job_passed(run.id, &job)?
                {
                    if paths_match(&root, &sha, &compare_ref, &compare_path)? {
                        println!("{sha}");
                    }
                    break;
                }
            }
        }
    }
    Ok(())
}

impl Run {
    fn success(&self) -> bool {
        self.conclusion.as_deref() == Some("success")
    }
}

impl Workflow {
    fn runs(&self, head: Option<&str>) -> Result<Vec<Run>> {
        let valid_component = |s: &str| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        };
        ensure!(
            self.repo
                .split_once('/')
                .is_some_and(|(owner, repo)| { valid_component(owner) && valid_component(repo) }),
            "expected --repo OWNER/REPO"
        );
        ensure!(valid_component(&self.workflow), "invalid workflow name");
        let endpoint = format!(
            "repos/{}/actions/workflows/{}/runs",
            self.repo, self.workflow
        );
        let mut args = vec![
            endpoint,
            "--raw-field".to_owned(),
            format!("branch={}", self.branch),
            "--raw-field".to_owned(),
            "per_page=100".to_owned(),
        ];
        if let [event] = self.event.as_slice() {
            args.extend(["--raw-field".to_owned(), format!("event={event}")]);
        }
        if let Some(head) = head {
            args.extend(["--raw-field".to_owned(), format!("head_sha={head}")]);
        }

        let response: Runs = api(&args)?;
        Ok(response
            .workflow_runs
            .into_iter()
            .filter(|run| run.status == "completed" && self.event.contains(&run.event))
            .collect())
    }

    fn latest_per_sha<'a>(&self, runs: &'a [Run]) -> BTreeMap<&'a str, &'a Run> {
        let mut latest: BTreeMap<&str, &Run> = BTreeMap::new();
        for run in runs {
            if run
                .conclusion
                .as_ref()
                .is_some_and(|result| !self.ignore.contains(result))
                && latest
                    .get(run.head_sha.as_str())
                    .is_none_or(|before| run.id > before.id)
            {
                latest.insert(&run.head_sha, run);
            }
        }
        latest
    }

    fn job_passed(&self, run: u64, name: &str) -> Result<bool> {
        let pages: Vec<Jobs> = api(&[
            "--paginate".to_owned(),
            "--slurp".to_owned(),
            format!("repos/{}/actions/runs/{run}/jobs?per_page=100", self.repo),
        ])?;
        Ok(pages
            .into_iter()
            .flat_map(|page| page.jobs)
            .any(|job| job.name == name && job.conclusion.as_deref() == Some("success")))
    }
}

fn api<T: DeserializeOwned>(args: &[String]) -> Result<T> {
    for delay in [Some(1), Some(2), Some(4), None] {
        let mut gh = Command::new("gh");
        gh.args([
            "api",
            "--method",
            "GET",
            "-H",
            "X-GitHub-Api-Version: 2026-03-10",
        ]);
        gh.args(args);
        let output = capture(gh)?;
        if output.status.success() {
            return serde_json::from_slice(&output.stdout).context("invalid response from GitHub");
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if let Some(seconds) = delay
            && ["HTTP 429", "HTTP 500", "HTTP 502", "HTTP 503"]
                .iter()
                .any(|code| stderr.contains(code))
        {
            thread::sleep(Duration::from_secs(seconds));
        } else {
            bail!("gh api exited with {}: {}", output.status, stderr.trim());
        }
    }
    unreachable!("the final attempt returns success or an error")
}

fn capture(mut command: Command) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start gh")?;
    let mut stdout = child.stdout.take().context("capture gh stdout")?;
    let mut stderr = child.stderr.take().context("capture gh stderr")?;
    thread::scope(|scope| {
        let read_stdout = scope.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes)
        });
        let read_stderr = scope.spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes)
        });
        let status = match child.wait_timeout(Duration::from_secs(60))? {
            Some(status) => status,
            None => {
                let _ = child.kill();
                child.wait()?;
                bail!("gh api timed out after 60 seconds");
            }
        };
        Ok(Output {
            status,
            stdout: read_stdout
                .join()
                .map_err(|_| anyhow::anyhow!("gh stdout reader panicked"))??,
            stderr: read_stderr
                .join()
                .map_err(|_| anyhow::anyhow!("gh stderr reader panicked"))??,
        })
    })
}

fn first_parents(root: &Path, revision: &str) -> Result<Vec<String>> {
    Ok(
        git(root, ["rev-list", "--first-parent", "-n", "500", revision])?
            .lines()
            .map(str::to_owned)
            .collect(),
    )
}

fn paths_match(root: &Path, head: &str, refs: &[String], paths: &[String]) -> Result<bool> {
    for reference in refs {
        let output = git(
            root,
            ["diff", "--name-only", head, reference, "--"]
                .into_iter()
                .chain(paths.iter().map(String::as_str)),
        )?;
        if !output.trim().is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn git<'a>(root: &Path, args: impl IntoIterator<Item = &'a str>) -> Result<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .context("start git")?;
    ensure!(
        output.status.success(),
        "git exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8(output.stdout).context("invalid UTF-8 from git")
}

fn parse_sha(value: &str) -> Result<String, String> {
    if value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(value.to_owned())
    } else {
        Err("expected a 40-character lowercase Git SHA".to_owned())
    }
}
