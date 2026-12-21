use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;

#[derive(Parser)]
#[command(about = "Record a closed or merged GitHub pull request in a Markdown file")]
struct Args {
    #[arg(long, help = "Markdown file to update")]
    output: PathBuf,
    #[arg(
        long,
        help = "Directory containing referenced Markdown pages, relative to the output file"
    )]
    link_dir: String,
    #[arg(help = "HTTPS GitHub pull request URL")]
    pr_url: String,
    #[arg(help = "Filename stem of an existing Markdown page")]
    reference: String,
}

#[derive(Deserialize)]
struct PullRequest {
    state: String,
    closed_at: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    merged_at: Option<String>,
    html_url: String,
    title: String,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let parent = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure!(
        args.link_dir.split('/').all(valid_link_component) && valid_link_component(&args.reference),
        "invalid relative Markdown link: {}/{}.md",
        args.link_dir,
        args.reference,
    );
    let link = format!("{}/{}.md", args.link_dir, args.reference);
    ensure!(
        parent.join(&link).is_file(),
        "unknown reference: {}",
        parent.join(&link).display()
    );

    let request = fetch_pull_request(&args.pr_url)?;
    let state = match request.state.as_str() {
        "closed" if request.merged_at.is_some() => "MERGED",
        "closed" => "CLOSED",
        "open" => bail!("PR is still open: {}", args.pr_url),
        other => bail!("unexpected PR state: {other}"),
    };
    let closed_at = request
        .closed_at
        .filter(|value| !value.is_empty() && !value.contains(char::is_whitespace))
        .context("invalid closed_at in GitHub response")?;
    pull_request_parts(&request.html_url).context("invalid html_url in GitHub response")?;
    ensure!(
        !request.title.trim().is_empty() && !request.title.contains(['\r', '\n']),
        "invalid title in GitHub response"
    );
    let event = format!(
        "- {closed_at} {state} [{}]({link}) {} ",
        args.reference, request.html_url,
    );
    append_event(&args.output, parent, &event, &request.title)
        .with_context(|| format!("could not update {}", args.output.display()))
}

fn valid_link_component(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn pull_request_parts(url: &str) -> Result<(&str, &str, &str, u64)> {
    let parse = || {
        let mut parts = url
            .strip_prefix("https://")?
            .split(['?', '#'])
            .next()?
            .split('/');
        let host = parts.next()?;
        let owner = parts.next()?;
        let repo = parts.next()?;
        if parts.next()? != "pull" {
            return None;
        }
        let number = parts.next()?;
        if !host.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        }) || ![owner, repo]
            .iter()
            .all(|value| value.is_ascii() && valid_link_component(value))
            || !number.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let number = number.parse().ok()?;
        (number > 0).then_some((host, owner, repo, number))
    };
    parse().with_context(|| format!("invalid GitHub pull request URL: {url}"))
}

fn fetch_pull_request(url: &str) -> Result<PullRequest> {
    let (host, owner, repo, number) = pull_request_parts(url)?;
    let endpoint = format!("repos/{owner}/{repo}/pulls/{number}");
    let response = Command::new("gh")
        .args(["api", "--method", "GET", "--hostname", host, &endpoint])
        .stdin(Stdio::null())
        .env("GH_PROMPT_DISABLED", "1")
        .output()
        .context("could not run GitHub CLI (gh)")?;
    ensure!(
        response.status.success(),
        "gh api failed ({}): {}",
        response.status,
        String::from_utf8_lossy(&response.stderr).trim()
    );
    serde_json::from_slice(&response.stdout).context("invalid pull request response from gh")
}

fn append_event(output: &Path, parent: &Path, event: &str, title: &str) -> Result<()> {
    let name = output.file_name().context("output must name a file")?;
    let directory = File::open(parent)?;
    directory.lock()?;
    let mut pending_name = OsString::from(".");
    pending_name.push(name);
    pending_name.push(".pr-outcome.pending");
    let pending = parent.join(pending_name);
    match fs::remove_file(&pending) {
        Ok(()) => (),
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }

    let metadata = match fs::symlink_metadata(output) {
        Ok(metadata) if metadata.is_file() => Some(metadata),
        Ok(_) => bail!("output must be a regular file"),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let mut contents = if metadata.is_some() {
        fs::read_to_string(output)?
    } else {
        String::new()
    };
    if contents.lines().any(|line| line.starts_with(event)) {
        return Ok(());
    }
    if !contents.is_empty() && !contents.ends_with('\n') {
        contents.push('\n');
    }
    let mut replacement = File::create_new(&pending)?;
    if let Some(metadata) = metadata {
        replacement.set_permissions(metadata.permissions())?;
    }
    writeln!(replacement, "{contents}{event}{title}")?;
    replacement.sync_all()?;
    drop(replacement);
    fs::rename(&pending, output)?;
    directory.sync_all()?;
    Ok(())
}
