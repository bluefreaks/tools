use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::Deserialize;
use serde_json::{Value, json};
use wait_timeout::ChildExt;

use crate::review::Pending;

#[derive(Parser)]
pub struct Publish {
    #[arg(long)]
    repo: String,
    #[arg(long)]
    environment: String,
    #[arg(long)]
    name: String,
    #[arg(long)]
    receipt: PathBuf,
    #[arg(long)]
    previous_env: String,
    #[arg(long)]
    token_env: String,
    #[arg(long)]
    api_version: String,
}

#[derive(Parser)]
pub struct Record {
    #[arg(long)]
    repo: String,
    #[arg(long)]
    environment: String,
    #[arg(long)]
    sha: String,
    #[arg(long)]
    task: String,
    #[arg(long)]
    payload: Option<PathBuf>,
    #[arg(long)]
    confirm_success: bool,
    #[arg(long)]
    api_version: String,
}

fn api(version: &str) -> Command {
    let mut command = Command::new("gh");
    command.args(["api", "-H", &format!("X-GitHub-Api-Version: {version}")]);
    command
}

#[derive(Deserialize)]
struct User {
    login: String,
}

#[derive(Deserialize)]
pub struct Deployment {
    creator: Option<User>,
    environment: String,
    pub id: u64,
    #[serde(rename = "ref")]
    pub source_ref: String,
    pub sha: String,
    task: String,
    #[serde(default)]
    payload: Value,
}

impl Deployment {
    /// What this record left unapplied, or `None` when it covers its whole revision.
    pub fn pending(&self) -> Result<Option<Pending>> {
        self.payload
            .get("pending")
            .map(|pending| serde_json::from_value(pending.clone()))
            .transpose()
            .context("invalid pending changes in a Terraform deployment record")
    }
}

#[derive(Deserialize)]
struct Status {
    creator: Option<User>,
    state: String,
}

pub struct Deployments<'a> {
    pub repo: &'a str,
    pub version: &'a str,
    pub environment: &'a str,
    pub actor: &'a str,
}

impl Deployments<'_> {
    pub fn records(&self, task: &str) -> Result<Vec<Deployment>> {
        let endpoint = format!("repos/{}/deployments", self.repo);
        let pages: Vec<Vec<Deployment>> = serde_json::from_str(&read(
            self.version,
            &[
                &endpoint,
                "--method",
                "GET",
                "--paginate",
                "--slurp",
                "-f",
                &format!("environment={}", self.environment),
                "-f",
                &format!("task={task}"),
                "-F",
                "per_page=100",
            ],
        )?)
        .context("invalid Terraform deployment records")?;
        let mut records = Vec::new();
        for record in pages.into_iter().flatten() {
            if record
                .creator
                .as_ref()
                .is_some_and(|user| user.login == self.actor)
                && record.environment == self.environment
                && record.task == task
            {
                ensure!(record.id > 0, "invalid Terraform deployment id");
                records.push(record);
            }
        }
        Ok(records)
    }

    pub fn succeeded(&self, id: u64) -> Result<bool> {
        let endpoint = format!("repos/{}/deployments/{id}/statuses?per_page=1", self.repo);
        let statuses: Vec<Status> = serde_json::from_str(&read(self.version, &[&endpoint])?)
            .context("invalid Terraform deployment status")?;
        Ok(statuses.first().is_some_and(|status| {
            status.state == "success"
                && status
                    .creator
                    .as_ref()
                    .is_some_and(|user| user.login == self.actor)
        }))
    }
}

fn file_with_input(bytes: &[u8]) -> Result<File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(bytes)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

fn capture(command: &mut Command) -> Result<(bool, String, String)> {
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = command
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::from(stderr.try_clone()?))
        .spawn()
        .context("could not run gh")?;
    let Some(status) = child.wait_timeout(Duration::from_secs(60))? else {
        child.kill()?;
        child.wait()?;
        anyhow::bail!("gh timed out");
    };
    let buffer = |file: &mut File| -> Result<String> {
        let mut data = String::new();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_string(&mut data)?;
        Ok(data)
    };
    Ok((status.success(), buffer(&mut stdout)?, buffer(&mut stderr)?))
}

fn output(command: &mut Command) -> Result<String> {
    let (success, stdout, stderr) = capture(command)?;
    ensure!(success, "gh failed: {}", stderr.trim());
    Ok(stdout.trim().to_owned())
}

pub fn read(version: &str, arguments: &[&str]) -> Result<String> {
    let mut command = api(version);
    command.args(arguments).stdin(Stdio::null());
    for retry in [Some(1), Some(2), Some(4), None] {
        match capture(&mut command) {
            Ok((true, stdout, _)) => return Ok(stdout.trim().to_owned()),
            Ok((false, _, stderr)) => {
                let transient = [429, 500, 502, 503, 504]
                    .iter()
                    .any(|status| stderr.contains(&format!("HTTP {status}")));
                let seconds = retry
                    .filter(|_| transient)
                    .with_context(|| format!("gh failed: {}", stderr.trim()))?;
                thread::sleep(Duration::from_secs(seconds));
            }
            Err(error) if retry.is_some() => {
                let seconds = retry.context("missing retry delay")?;
                eprintln!("Retrying GitHub read: {error:#}");
                thread::sleep(Duration::from_secs(seconds));
            }
            Err(error) => return Err(error),
        }
    }
    anyhow::bail!("GitHub read failed")
}

pub fn environment_token(name: &str) -> Result<OsString> {
    env::var_os(name)
        .filter(|token| !token.is_empty())
        .context("missing GitHub Environment token")
}

pub fn environment_variable(
    version: &str,
    repo: &str,
    environment: &str,
    name: &str,
    token: &OsStr,
) -> Result<String> {
    let endpoint = format!("repos/{repo}/environments/{environment}/variables/{name}");
    output(
        api(version)
            .args([&endpoint, "--jq", ".value"])
            .env("GH_TOKEN", token)
            .stdin(Stdio::null()),
    )
}

pub fn publish(args: Publish) -> Result<()> {
    let receipt = super::read_json(&args.receipt)?;
    let manifest = receipt
        .get("manifest")
        .and_then(Value::as_object)
        .context("receipt has no object manifest")?;
    let previous: Option<Value> = env::var(&args.previous_env)
        .ok()
        .and_then(|value| serde_json::from_str(&value).ok());
    let token = environment_token(&args.token_env)?;
    if previous.as_ref().and_then(Value::as_object) != Some(manifest) {
        let serialized = format!("{}\n", serde_json::to_string(manifest)?);
        let mut command = Command::new("gh");
        command
            .args([
                "variable",
                "set",
                &args.name,
                "--env",
                &args.environment,
                "--repo",
                &args.repo,
            ])
            .env("GH_TOKEN", &token)
            .stdin(Stdio::from(file_with_input(serialized.as_bytes())?));
        let status = command.status().context("could not run gh variable set")?;
        ensure!(status.success(), "gh variable set exited {status}");
    }
    let published = environment_variable(
        &args.api_version,
        &args.repo,
        &args.environment,
        &args.name,
        &token,
    )?;
    let stored: Value = serde_json::from_str(&published).context("stored manifest is invalid")?;
    ensure!(
        stored.as_object() == Some(manifest),
        "Stored manifest mismatch"
    );
    Ok(())
}

pub fn record(args: Record) -> Result<()> {
    let endpoint = format!("repos/{}/deployments", args.repo);
    let mut body = json!({
        "auto_merge": false,
        "environment": args.environment,
        "ref": args.sha,
        "required_contexts": [],
        "task": args.task,
    });
    if let Some(payload) = args.payload.as_ref() {
        body["payload"] = super::read_json(payload)?;
    }
    let response = output(
        api(&args.api_version)
            .args([&endpoint, "--input", "-", "--jq", ".id"])
            .stdin(Stdio::from(file_with_input(
                serde_json::to_vec(&body)?.as_slice(),
            )?)),
    )?;
    let response_id: u64 = response.parse().context("invalid deployment id")?;
    ensure!(
        response_id > 0 && response == response_id.to_string(),
        "invalid deployment id"
    );
    if args.confirm_success {
        let endpoint = format!("{endpoint}/{response_id}/statuses");
        let mut command = api(&args.api_version);
        command
            .args([
                &endpoint,
                "-F",
                "auto_inactive=false",
                "-f",
                "state=success",
                "--jq",
                ".state",
            ])
            .stdin(Stdio::null());
        for (attempt, retry) in [Some(1), Some(2), Some(4), None].into_iter().enumerate() {
            let (success, stdout, stderr) = capture(&mut command)?;
            if success {
                ensure!(
                    stdout.trim() == "success",
                    "Terraform deployment status not confirmed"
                );
                break;
            }
            let transient = [429, 500, 502, 503]
                .iter()
                .any(|status| stderr.contains(&format!("HTTP {status}")));
            let seconds = retry.filter(|_| transient).with_context(|| {
                format!(
                    "gh status update failed on attempt {}: {}",
                    attempt + 1,
                    stderr.trim()
                )
            })?;
            thread::sleep(Duration::from_secs(seconds));
        }
    }
    Ok(())
}
