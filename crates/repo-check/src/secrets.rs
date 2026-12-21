use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::{config, git, report};

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    gitleaks_config: PathBuf,
    #[arg(long, default_value = "")]
    from_ref: String,
    #[arg(long, default_value = "HEAD")]
    to_ref: String,
    /// Also scan the index, unstaged changes, and untracked files.
    #[arg(long)]
    working_tree: bool,
    /// Use a merge base with this ref if no base was supplied.
    #[arg(long)]
    baseline_ref: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    pathspecs: Vec<String>,
    initial_history_exclusions: Vec<String>,
}

fn scan(config: &Path, mode: &str, arguments: &[&OsStr]) -> Result<bool> {
    let status = Command::new("gitleaks")
        .arg(mode)
        .args(arguments)
        .arg("--config")
        .arg(config)
        .args(["--redact", "--no-banner", "--verbose"])
        .status()
        .context("run gitleaks")?;
    Ok(status.success())
}

fn artifact_names(args: &[&str], patterns: &[String], heading: &str) -> Result<bool> {
    let paths = git::nul_paths(
        args.iter()
            .copied()
            .chain(patterns.iter().map(String::as_str)),
    )?;
    Ok(report(
        paths
            .into_iter()
            .map(|path| format!("{heading}: {path}"))
            .collect(),
        "",
    ))
}

fn archive(revision: &str, destination: &Path) -> Result<()> {
    let mut git = Command::new("git")
        .args(["archive", "--format=tar", revision])
        .stdout(Stdio::piped())
        .spawn()
        .context("create Git archive")?;
    let tar = Command::new("tar")
        .args(["-x", "-C"])
        .arg(destination)
        .stdin(git.stdout.take().context("missing archive stream")?)
        .status();
    ensure!(git.wait()?.success(), "git archive failed");
    ensure!(tar.context("extract Git archive")?.success(), "tar failed");
    Ok(())
}

fn snapshot_files(paths: BTreeSet<String>, destination: &Path) -> Result<bool> {
    let mut copied = false;
    for path in paths {
        let source = Path::new(&path);
        match fs::metadata(source) {
            Ok(metadata) if !metadata.is_file() => continue,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("inspect {path}")),
        }
        let target = destination.join(source);
        fs::create_dir_all(target.parent().context("snapshot path has no parent")?)?;
        fs::copy(source, &target).with_context(|| format!("snapshot {path}"))?;
        copied = true;
    }
    Ok(copied)
}

pub fn run(args: Args) -> Result<bool> {
    if git::zero_ref(&args.to_ref) {
        return Ok(true);
    }
    let policy: Policy = config(&args.config)?;
    let base = if args.from_ref.is_empty()
        && let Some(other) = args.baseline_ref
    {
        git::merge_base(&args.to_ref, &other)?.unwrap_or_default()
    } else {
        args.from_ref
    };
    let initial = git::zero_ref(&base);
    if !base.is_empty() {
        let head = git::commit(&args.to_ref)?;
        let revisions = if initial {
            head.clone()
        } else {
            let base = git::commit(&base)?;
            if base == head {
                String::new()
            } else {
                format!("{base}..{head}")
            }
        };
        if !revisions.is_empty() {
            let mut pathspecs = policy.pathspecs.clone();
            if initial {
                pathspecs.extend(policy.initial_history_exclusions);
            }
            let names = [
                "log",
                "--format=",
                "--root",
                "--full-history",
                "--diff-merges=first-parent",
                "--no-renames",
                "--diff-filter=ACMRT",
                "--name-only",
                "-z",
                &revisions,
                "--",
            ];
            if !artifact_names(&names, &pathspecs, "Secret artifact filenames")? {
                return Ok(false);
            }
            let clean = if initial {
                let snapshot = tempfile::tempdir()?;
                archive(&head, snapshot.path())?;
                scan(&args.gitleaks_config, "dir", &[snapshot.path().as_os_str()])?
            } else {
                let log_opts =
                    format!("--log-opts=--full-history --diff-merges=first-parent {revisions}");
                scan(&args.gitleaks_config, "git", &[OsStr::new(&log_opts)])?
            };
            if !clean {
                return Ok(false);
            }
        }
    }
    if !args.working_tree && !base.is_empty() {
        return Ok(true);
    }

    let diff = [
        "diff",
        "--no-renames",
        "--diff-filter=ACMRT",
        "--name-only",
        "-z",
    ];
    let staged = [
        "diff",
        "--cached",
        "--no-renames",
        "--diff-filter=ACMRT",
        "--name-only",
        "-z",
        "--",
    ];
    let heading = if args.working_tree {
        "Secret artifact filenames in working tree"
    } else {
        "Secret artifact filenames"
    };
    if !artifact_names(&staged, &policy.pathspecs, heading)? {
        return Ok(false);
    }
    if args.working_tree {
        let worktree = [
            "diff",
            "--no-renames",
            "--diff-filter=ACMRT",
            "--name-only",
            "-z",
            "HEAD",
            "--",
        ];
        let untracked = ["ls-files", "--others", "--exclude-standard", "-z", "--"];
        if !artifact_names(&worktree, &policy.pathspecs, heading)?
            || !artifact_names(&untracked, &policy.pathspecs, heading)?
        {
            return Ok(false);
        }
    }
    if !scan(
        &args.gitleaks_config,
        "git",
        &[OsStr::new("--staged"), OsStr::new("--pre-commit")],
    )? {
        return Ok(false);
    }
    if args.working_tree {
        let mut files: BTreeSet<_> = git::nul_paths(diff.into_iter().chain(["--"]))?
            .into_iter()
            .collect();
        files.extend(git::untracked()?);
        let snapshot = tempfile::tempdir()?;
        if snapshot_files(files, snapshot.path())? {
            return scan(&args.gitleaks_config, "dir", &[snapshot.path().as_os_str()]);
        }
    }
    Ok(true)
}
