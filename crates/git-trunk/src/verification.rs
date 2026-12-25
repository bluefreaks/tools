use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};

use crate::git::{git, reset};
use crate::queue::remove;

/// The caller's verification. It splits into named checks when the command supports the two variables.
pub struct Verification<'a> {
    pub tree: &'a Path,
    pub command: &'a [OsString],
    /// The command writes the names of failed checks here, the quickest first.
    pub report: PathBuf,
}

/// Stands for the whole command when it fails without naming a check.
const WHOLE: &str = "";

impl Verification<'_> {
    /// Run the given checks, or all that the changes need, and return the ones that fail.
    pub fn failures(&self, checks: &[String], log: Option<&Path>) -> Result<Vec<String>> {
        let head = git(self.tree, &["rev-parse", "HEAD"])?;
        remove(&self.report)?;
        let mut command = Command::new(&self.command[0]);
        command
            .args(&self.command[1..])
            .current_dir(self.tree)
            .env("GIT_TRUNK_CHECKS", checks.join(" "))
            .env("GIT_TRUNK_FAILED", &self.report)
            .stdin(Stdio::null());
        if let Some(log) = log {
            let file = File::create(log)?;
            command.stdout(file.try_clone()?).stderr(file);
        } else {
            // Standard output is reserved for the landed commit.
            command.stdout(std::io::stderr());
        }
        let passed = command
            .status()
            .with_context(|| format!("start {}", self.command[0].display()))?
            .success();
        ensure!(
            git(self.tree, &["rev-parse", "HEAD"])? == head,
            "the verification command moved HEAD"
        );
        if passed {
            let changed = git(self.tree, &["status", "--porcelain"])?;
            ensure!(
                changed.is_empty(),
                "the verification command changed files:\n{changed}"
            );
            return Ok(Vec::new());
        }
        let named = fs::read_to_string(&self.report).unwrap_or_default();
        let named: Vec<String> = named.lines().map(str::to_owned).collect();
        Ok(if named.is_empty() {
            vec![WHOLE.to_owned()]
        } else {
            named
        })
    }

    /// Find the first change with which the check fails. None means that it fails without any of them.
    /// The log already holds a failure on the whole batch, and ends with the one that names the culprit.
    pub fn culprit(
        &self,
        check: &str,
        base: &str,
        commits: &[&str],
        log: &Path,
    ) -> Result<Option<usize>> {
        let checks = [check.to_owned()];
        let attempt = log.with_extension("attempt");
        let fails = |commit: &str| -> Result<bool> {
            reset(self.tree, commit)?;
            let fails = !self.failures(&checks, Some(&attempt))?.is_empty();
            if fails {
                fs::rename(&attempt, log)?;
            } else {
                remove(&attempt)?;
            }
            Ok(fails)
        };
        let suspects = self.suspects(base, commits, log)?;
        let (mut passing, mut failing) = (0, commits.len());
        while failing - passing > 1 {
            let middle = passing.midpoint(failing);
            // A suspect is confirmed or cleared by the runs just before and just after it.
            let middle = suspects
                .iter()
                .flat_map(|index| [*index, index + 1])
                .filter(|count| passing < *count && *count < failing)
                .min_by_key(|count| count.abs_diff(middle))
                .unwrap_or(middle);
            if fails(commits[middle - 1])? {
                failing = middle;
            } else {
                passing = middle;
            }
        }
        if passing == 0 && fails(base)? {
            return Ok(None);
        }
        Ok(Some(failing - 1))
    }

    /// The changes that touch a file named in the log. They only decide which runs come first.
    fn suspects(&self, base: &str, commits: &[&str], log: &Path) -> Result<Vec<usize>> {
        let log = fs::read(log)?;
        let log = String::from_utf8_lossy(&log);
        let mut suspects = Vec::new();
        let mut before = base;
        for (index, commit) in commits.iter().enumerate() {
            let files = git(self.tree, &["diff", "--name-only", "-z", before, commit])?;
            if files
                .split_terminator('\0')
                .filter_map(|file| file.rsplit('/').next())
                .any(|name| log.contains(name))
            {
                suspects.push(index);
            }
            before = commit;
        }
        Ok(suspects)
    }
}

pub fn describe(check: &str) -> &str {
    if check == WHOLE {
        "the verification"
    } else {
        check
    }
}
