use std::{
    collections::HashSet,
    ffi::OsStr,
    path::PathBuf,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use clap::Args;

pub fn output(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    command.args(args);
    let result = command
        .output()
        .with_context(|| format!("run {command:?}"))?;
    ensure!(
        result.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(result.stdout)
}

pub fn nul_paths(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Vec<String>> {
    String::from_utf8(output(args)?)
        .context("Git returned a filename that is not UTF-8")
        .map(|list| {
            list.split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect()
        })
}

pub fn untracked() -> Result<Vec<String>> {
    nul_paths(["ls-files", "--others", "--exclude-standard", "-z", "--"])
}

pub fn commit(ref_name: &str) -> Result<String> {
    let sha = output([
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{ref_name}^{{commit}}"),
    ])?;
    let sha = String::from_utf8(sha)?;
    Ok(sha.trim().to_owned())
}

pub fn zero_ref(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte == b'0')
}

pub fn merge_base(head: &str, other: &str) -> Result<Option<String>> {
    let head = commit(head)?;
    let other = Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{other}^{{commit}}"),
        ])
        .output()
        .context("resolve comparison ref")?;
    if other.status.code() == Some(1) {
        return Ok(None);
    }
    ensure!(other.status.success(), "could not resolve comparison ref");
    let other = String::from_utf8(other.stdout)?;
    let result = Command::new("git")
        .args(["merge-base", &head, other.trim()])
        .stderr(Stdio::inherit())
        .output()
        .context("find merge base")?;
    if result.status.code() == Some(1) {
        return Ok(None);
    }
    ensure!(result.status.success(), "git merge-base failed");
    Ok(Some(String::from_utf8(result.stdout)?.trim().to_owned()))
}

#[derive(Args)]
pub struct Targets {
    #[arg(long)]
    from_ref: Option<String>,
    #[arg(long, default_value = "HEAD")]
    to_ref: String,
    /// Include staged, unstaged, and untracked paths in a range.
    #[arg(long)]
    pub working_tree: bool,
    #[arg(last = true)]
    files: Vec<PathBuf>,
}

impl Targets {
    /// None means all files, while Some(empty) means an empty range.
    pub fn selected(&self, untracked: Option<&[String]>) -> Result<Option<Vec<String>>> {
        let base = self
            .from_ref
            .as_deref()
            .filter(|base| !base.is_empty() && !zero_ref(base));
        if let Some(base) = base {
            let range = format!("{}...{}", commit(base)?, commit(&self.to_ref)?);
            let diff = ["diff", "--name-only", "-z", "--diff-filter=ACMRT"];
            let mut files = nul_paths(diff.into_iter().chain([range.as_str(), "--"]))?;
            if self.working_tree {
                files.extend(nul_paths(diff.into_iter().chain(["HEAD", "--"]))?);
                match untracked {
                    Some(paths) => files.extend(paths.iter().cloned()),
                    None => files.extend(self::untracked()?),
                }
            }
            let mut seen = HashSet::new();
            files.retain(|file| seen.insert(file.clone()));
            return Ok(Some(files));
        }
        if self.files.is_empty() {
            return Ok(None);
        }
        let root = std::env::current_dir()?;
        self.files
            .iter()
            .map(|path| {
                let path = if path.is_absolute() {
                    path.strip_prefix(&root)
                        .context("file must be inside the working tree")?
                } else {
                    path.as_path()
                };
                ensure!(
                    !path
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir)),
                    "file must be inside the working tree: {}",
                    path.display()
                );
                path.to_str()
                    .map(|p| p.strip_prefix("./").unwrap_or(p).to_owned())
                    .context("file path is not UTF-8")
            })
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }
}
