use std::{
    io::{self, Read, Write},
    path::PathBuf,
    process::{Command, ExitCode, Output, Stdio},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use wait_timeout::ChildExt;

#[derive(Parser)]
#[command(about = "Resolve, create and publish immutable GitHub release tags")]
struct Cli {
    #[arg(long)]
    repo: String,
    #[arg(long)]
    api_version: String,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long)]
    tag: String,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Resolve the remote lightweight tag and prove its ancestry.
    Resolve {
        #[arg(long)]
        reachable_from: String,
    },
    /// Create a lightweight tag or adopt it when it already names this commit.
    Create {
        #[arg(long)]
        commit: String,
    },
    /// Publish a Release for this existing tag, reading release notes on stdin.
    Publish {
        #[arg(long)]
        reachable_from: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        latest: bool,
    },
}

#[derive(Deserialize)]
struct Reference {
    #[serde(rename = "ref")]
    name: String,
    object: ReferenceObject,
}

#[derive(Deserialize)]
struct ReferenceObject {
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

fn is_sha(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
}

fn diagnostic(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_owned()
}

fn collect(command: &mut Command, input: Option<&[u8]>) -> Result<Output> {
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start gh")?;
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take().context("open gh stdout")?;
    let mut stderr = child.stderr.take().context("open gh stderr")?;
    thread::scope(|scope| {
        let write = scope.spawn(move || {
            if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
                pipe.write_all(bytes)?;
            }
            Ok::<(), io::Error>(())
        });
        let read_output = scope.spawn(move || {
            let mut data = Vec::new();
            stdout.read_to_end(&mut data)?;
            Ok::<_, io::Error>(data)
        });
        let read_error = scope.spawn(move || {
            let mut data = Vec::new();
            stderr.read_to_end(&mut data)?;
            Ok::<_, io::Error>(data)
        });
        let status = match child.wait_timeout(Duration::from_secs(60)) {
            Ok(Some(status)) => status,
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result.context("wait for gh")?;
                bail!("gh timed out");
            }
        };
        let written = write
            .join()
            .map_err(|_| anyhow::anyhow!("gh input worker failed"))?;
        if status.success() {
            written.context("write gh stdin")?;
        }
        Ok(Output {
            status,
            stdout: read_output
                .join()
                .map_err(|_| anyhow::anyhow!("gh output worker failed"))??,
            stderr: read_error
                .join()
                .map_err(|_| anyhow::anyhow!("gh error worker failed"))??,
        })
    })
}

impl Cli {
    fn api(&self, endpoint: &str) -> Command {
        let mut command = Command::new("gh");
        command.current_dir(&self.root).args([
            "api",
            "-H",
            &format!("X-GitHub-Api-Version: {}", self.api_version),
            &format!("repos/{}/{endpoint}", self.repo),
        ]);
        command
    }

    fn object(&self) -> Result<Option<String>> {
        let tag = utf8_percent_encode(&self.tag, NON_ALPHANUMERIC);
        let out = collect(
            &mut self.api(&format!("git/matching-refs/tags/{tag}")),
            None,
        )
        .context("read GitHub tag")?;
        ensure!(
            out.status.success(),
            "read GitHub tag: {}",
            diagnostic(&out)
        );
        let references: Vec<Reference> =
            serde_json::from_slice(&out.stdout).context("malformed GitHub tag response")?;
        let full_ref = format!("refs/tags/{}", self.tag);
        let Some(reference) = references
            .into_iter()
            .find(|reference| reference.name == full_ref)
        else {
            return Ok(None);
        };
        ensure!(
            reference.object.kind == "commit" && is_sha(&reference.object.sha),
            "tag {} does not identify a lightweight commit",
            self.tag
        );
        Ok(Some(reference.object.sha))
    }

    fn poll_object(&self) -> Result<Option<String>> {
        for ms in [0, 250, 500, 1000, 2000, 4000] {
            thread::sleep(Duration::from_millis(ms));
            if let Some(sha) = self.object()? {
                return Ok(Some(sha));
            }
        }
        Ok(None)
    }

    fn resolve(&self, reachable_from: &str) -> Result<String> {
        let sha = self
            .poll_object()?
            .with_context(|| format!("release tag {} does not exist", self.tag))?;
        let status = Command::new("git")
            .current_dir(&self.root)
            .args(["merge-base", "--is-ancestor", "--", &sha, reachable_from])
            .status()
            .context("check release tag ancestor")?;
        match status.code() {
            Some(0) => Ok(sha),
            Some(1) => bail!(
                "release tag {} points at {sha}, outside {reachable_from}'s history",
                self.tag
            ),
            _ => bail!("git merge-base failed for release tag {}", self.tag),
        }
    }

    fn create(&self, commit: &str) -> Result<()> {
        ensure!(is_sha(commit), "invalid commit SHA");
        if let Some(found) = self.object()? {
            ensure!(found == commit, "tag {} points at {found}", self.tag);
            return Ok(());
        }
        let result = collect(
            self.api("git/refs").args([
                "--method",
                "POST",
                "--silent",
                "-f",
                &format!("ref=refs/tags/{}", self.tag),
                "-f",
                &format!("sha={commit}"),
            ]),
            None,
        );
        match self.poll_object()? {
            Some(found) => ensure!(found == commit, "tag {} points at {found}", self.tag),
            None => {
                let result = result.context("create GitHub tag")?;
                ensure!(
                    result.status.success(),
                    "create GitHub tag: {}",
                    diagnostic(&result)
                );
                bail!("new tag {} was not visible after creation", self.tag);
            }
        }
        Ok(())
    }

    fn publish(&self, reachable_from: &str, title: &str, latest: bool) -> Result<Value> {
        let mut notes = Vec::new();
        io::stdin()
            .read_to_end(&mut notes)
            .context("read GitHub Release notes")?;
        let sha = self.resolve(reachable_from)?;
        let tag = utf8_percent_encode(&self.tag, NON_ALPHANUMERIC);
        let endpoint = format!("releases/tags/{tag}");
        let out =
            collect(self.api(&endpoint).arg("--silent"), None).context("read GitHub Release")?;
        if out.status.success() {
            return Ok(Value {
                sha,
                outcome: "existing",
            });
        }
        let detail = diagnostic(&out);
        ensure!(
            detail.contains("HTTP 404)") || detail.contains("HTTP 404:"),
            "read GitHub Release: {detail}"
        );
        let mut command = Command::new("gh");
        command.current_dir(&self.root).args([
            "release",
            "create",
            "--verify-tag",
            "--repo",
            &self.repo,
            "--title",
            title,
            "--notes-file",
            "-",
        ]);
        if latest {
            command.arg("--latest");
        }
        let result = collect(command.args(["--", &self.tag]), Some(&notes))
            .context("create GitHub Release")?;
        ensure!(
            result.status.success(),
            "create GitHub Release: {}",
            diagnostic(&result)
        );
        Ok(Value {
            sha,
            outcome: "published",
        })
    }

    fn validate(&self) -> Result<()> {
        let parts: Vec<_> = self.repo.split('/').collect();
        ensure!(
            parts.len() == 2
                && parts.iter().all(|part| {
                    !part.is_empty()
                        && *part != "."
                        && *part != ".."
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                }),
            "repository must be owner/name"
        );
        let valid = Command::new("git")
            .current_dir(&self.root)
            .args(["check-ref-format", &format!("refs/tags/{}", self.tag)])
            .status()
            .context("validate release tag")?;
        ensure!(valid.success(), "invalid tag {}", self.tag);
        Ok(())
    }
}

#[derive(serde::Serialize)]
struct Value {
    sha: String,
    outcome: &'static str,
}

fn run(cli: Cli) -> Result<()> {
    cli.validate()?;
    match &cli.action {
        Action::Resolve { reachable_from } => println!("{}", cli.resolve(reachable_from)?),
        Action::Create { commit } => cli.create(commit)?,
        Action::Publish {
            reachable_from,
            title,
            latest,
        } => {
            let result = cli.publish(reachable_from, title, *latest)?;
            serde_json::to_writer(io::stdout().lock(), &result)?;
            io::stdout().lock().write_all(b"\n")?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
