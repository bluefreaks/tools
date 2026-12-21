use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Parser)]
#[command(about = "Verify that tagged mise tasks leave their declared Git outputs up to date")]
struct Args {
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long)]
    tag: String,
    #[arg(long)]
    task_prefix: String,
    #[arg(long)]
    clean_on_ci: bool,
}

#[derive(Deserialize)]
struct Task {
    name: String,
    outputs: Vec<String>,
}

#[derive(PartialEq, Eq)]
enum FileState {
    Missing,
    Symlink(PathBuf),
    File { mode: u32, digest: [u8; 32] },
    Other { mode: u32 },
}

#[derive(PartialEq, Eq)]
struct Entry {
    status: Vec<u8>,
    file: FileState,
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        !args.task_prefix.is_empty(),
        "expected a nonempty task prefix"
    );
    let tasks = run(Command::new("mise")
        .current_dir(&args.root)
        .args(["tasks", "ls", "--tag", &args.tag, "--json"]))?;
    let tasks: Vec<Task> = serde_json::from_slice(&tasks.stdout).context("read mise task list")?;
    ensure!(!tasks.is_empty(), "no mise tasks tagged {}", args.tag);
    let mut pathspecs = Vec::new();
    for task in tasks {
        ensure!(
            task.name.starts_with(&args.task_prefix) && !task.outputs.is_empty(),
            "tagged task {} must have prefix {} and declare outputs",
            task.name,
            args.task_prefix
        );
        for pattern in task.outputs {
            if let Some(exclusion) = pattern.strip_prefix('!') {
                ensure!(!exclusion.is_empty(), "empty exclusion in {}", task.name);
                pathspecs.push(format!(":(exclude,glob){exclusion}"));
            } else {
                ensure!(!pattern.is_empty(), "empty output in {}", task.name);
                pathspecs.push(format!(":(glob){pattern}"));
            }
        }
    }
    ensure!(
        pathspecs
            .iter()
            .any(|pattern| pattern.starts_with(":(glob)")),
        "expected an included output"
    );
    let before = snapshot(&args.root, &pathspecs)?;
    let status = Command::new("mise")
        .current_dir(&args.root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args([
            "run",
            "--force",
            "--tag",
            &args.tag,
            &format!("{}*", args.task_prefix),
        ])
        .status()
        .context("start tagged mise tasks")?;
    ensure!(status.success(), "tagged mise tasks failed ({status})");
    let after = snapshot(&args.root, &pathspecs)?;
    if before != after || (args.clean_on_ci && is_ci() && !after.is_empty()) {
        let status = git(&args.root)
            .args(["status", "--short", "--"])
            .args(&pathspecs)
            .status()
            .context("print generated output status")?;
        ensure!(status.success(), "git status failed ({status})");
        anyhow::bail!(
            "Generated outputs for {} are out of date. Commit updated generator outputs.",
            args.tag
        );
    }
    Ok(())
}

fn is_ci() -> bool {
    std::env::var("CI")
        .is_ok_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1"))
}

fn git(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    command
}

fn run(command: &mut Command) -> Result<Output> {
    let output = command
        .output()
        .with_context(|| format!("start {command:?}"))?;
    ensure!(
        output.status.success(),
        "{command:?} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output)
}

fn snapshot(root: &Path, pathspecs: &[String]) -> Result<Vec<Entry>> {
    let output = run(git(root)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--",
        ])
        .args(pathspecs))?;
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
        .map(|row| {
            ensure!(
                row.len() >= 4 && row[2] == b' ',
                "invalid Git porcelain status"
            );
            let path = root.join(OsStr::from_bytes(&row[3..]));
            Ok(Entry {
                status: row.to_owned(),
                file: file_state(&path).with_context(|| format!("inspect {}", path.display()))?,
            })
        })
        .collect()
}

fn file_state(path: &Path) -> Result<FileState> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(FileState::Missing),
        Err(error) => return Err(error.into()),
    };
    if metadata.is_symlink() {
        return Ok(FileState::Symlink(fs::read_link(path)?));
    }
    if metadata.is_file() {
        let mut hash = Sha256::new();
        io::copy(&mut File::open(path)?, &mut hash)?;
        return Ok(FileState::File {
            mode: metadata.mode(),
            digest: hash.finalize().into(),
        });
    }
    Ok(FileState::Other {
        mode: metadata.mode(),
    })
}
