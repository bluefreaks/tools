use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread::sleep;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::git::{Upstream, git, git_command, reset, succeeds};
use crate::queue::{Entry, Outcome, enqueue, remove, waiting};
use crate::verification::{Verification, describe};

/// A waiting change re-created on the tree, with the resulting commit.
struct Stacked {
    entry: Entry,
    commit: String,
}

fn prepare_tree(repo: &Path, tree: &Path, base: &str) -> Result<()> {
    if !tree.join(".git").exists() {
        let path = tree.to_str().context("--tree must be valid UTF-8")?;
        git(repo, &["worktree", "prune"])?;
        git(
            repo,
            &["worktree", "add", "--quiet", "--detach", path, base],
        )?;
    }
    let common = |dir: &Path| {
        git(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
    };
    ensure!(
        common(tree)? == common(repo)?,
        "{} belongs to another repository",
        tree.display()
    );
    ensure!(
        git(tree, &["rev-parse", "--show-toplevel"])?
            != git(repo, &["rev-parse", "--show-toplevel"])?,
        "--tree must not be the worktree that holds the change"
    );
    Ok(())
}

/// Stack one change on the tree. Restores the tree and returns false on a conflict.
fn stack(tree: &Path, tip: &str, upstream: &str) -> Result<bool> {
    let before = git(tree, &["rev-parse", "HEAD"])?;
    let base = git(tree, &["merge-base", upstream, tip])?;
    if base == tip {
        return Ok(true);
    }
    let range = format!("{base}..{tip}");
    if succeeds(
        tree,
        &["cherry-pick", "--allow-empty", "--empty=drop", &range],
    )? {
        return Ok(true);
    }
    let conflicted = !git(tree, &["ls-files", "--unmerged"])?.is_empty();
    reset(tree, &before)?;
    ensure!(
        conflicted,
        "could not re-create {range}; check commit signing"
    );
    Ok(false)
}

/// Stack the changes that apply together. One that conflicts only with another waiting change stays for a later round.
fn stack_all(tree: &Path, base: &str, entries: Vec<Entry>) -> Result<(Vec<Stacked>, Vec<Entry>)> {
    reset(tree, base)?;
    let (mut batch, mut left) = (Vec::new(), Vec::new());
    for entry in entries {
        if stack(tree, &entry.tip, base)? {
            let commit = git(tree, &["rev-parse", "HEAD"])?;
            batch.push(Stacked { entry, commit });
        } else {
            left.push(entry);
        }
    }
    Ok((batch, left))
}

/// What one more run of a check says about the batch.
enum Checked {
    Passes,
    Rejected,
    Broken(Outcome),
}

enum Pushed {
    Landed,
    /// The rest needs another round.
    Again,
    Broken(Outcome),
}

struct Queue<'a> {
    path: PathBuf,
    tree: &'a Path,
    upstream: &'a Upstream<'a>,
    verify: &'a [OsString],
    recheck: Option<&'a str>,
}

impl Queue<'_> {
    /// Report progress, and keep it for whoever asks later why changes waited.
    fn note(&self, message: &str) -> Result<()> {
        eprintln!("git-trunk: {message}");
        let mut history = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path.with_extension("history"))?;
        writeln!(history, "{} {message}", jiff::Timestamp::now())?;
        Ok(())
    }

    /// Land what waits. Each change that fails a check leaves the batch, and the others go on.
    fn lead(&self, own: &Entry) -> Result<Outcome> {
        loop {
            let base = self.upstream.fetch(self.tree)?;
            let (mut batch, left) = stack_all(self.tree, &base, waiting(&self.path, own)?)?;
            for entry in &left {
                reset(self.tree, &base)?;
                if !stack(self.tree, &entry.tip, &base)? {
                    entry.settle("conflict")?;
                    if entry.path == own.path {
                        return Ok(Outcome::Conflict);
                    }
                }
            }
            let head = batch.last().map_or(&base, |stacked| &stacked.commit);
            reset(self.tree, head)?;
            if *head != base {
                if let Some(outcome) = self.settle_failures(own, &base, &mut batch)? {
                    return Ok(outcome);
                }
                if batch.is_empty() {
                    continue;
                }
                let mut withdrawn = false;
                for stacked in &batch {
                    withdrawn |= stacked.entry.abandoned()?;
                }
                if withdrawn {
                    self.note("a change was withdrawn during the verification")?;
                    continue;
                }
                match self.push(base, &mut batch)? {
                    Pushed::Landed => {}
                    Pushed::Broken(outcome) => return Ok(outcome),
                    Pushed::Again => match own.settled()? {
                        Some(outcome) => return Ok(outcome),
                        None => continue,
                    },
                }
                self.note(&format!("landed {} change(s)", batch.len()))?;
            }
            for stacked in &batch {
                stacked
                    .entry
                    .settle(&format!("landed {}", stacked.commit))?;
            }
            if let Some(outcome) = own.settled()? {
                return Ok(outcome);
            }
        }
    }

    /// Push the verified batch. On a new upstream, a change that conflicts or fails the recheck leaves it.
    /// `recheck` replaces another verification, which would never end on a busy branch.
    fn push(&self, mut base: String, batch: &mut Vec<Stacked>) -> Result<Pushed> {
        loop {
            let tip = self.upstream.fetch(self.tree)?;
            if tip != base {
                let Some(recheck) = self.recheck else {
                    return Ok(Pushed::Again);
                };
                let entries = std::mem::take(batch)
                    .into_iter()
                    .map(|stacked| stacked.entry);
                *batch = stack_all(self.tree, &tip, entries.collect())?.0;
                let command = ["sh", "-euc", recheck].map(OsString::from);
                let verification = self.verification(&command);
                loop {
                    match self.reject_culprit(&verification, recheck, &tip, batch)? {
                        Checked::Passes => break,
                        Checked::Rejected => {}
                        Checked::Broken(outcome) => return Ok(Pushed::Broken(outcome)),
                    }
                }
                if batch.is_empty() {
                    return Ok(Pushed::Again);
                }
                base = tip;
            }
            let head = git(self.tree, &["rev-parse", "HEAD"])?;
            let target = format!("{head}:refs/heads/{}", self.upstream.branch);
            let pushed = git_command(
                self.tree,
                &["push", "--quiet", self.upstream.remote, &target],
            )
            .stdout(Stdio::null())
            .status()
            .context("start git push")?
            .success();
            if pushed {
                return Ok(Pushed::Landed);
            }
            let tip = self.upstream.fetch(self.tree)?;
            if tip == base {
                bail!("git push was refused");
            }
            if succeeds(self.tree, &["merge-base", "--is-ancestor", &head, &tip])? {
                return Ok(Pushed::Landed);
            }
        }
    }

    fn verification<'a>(&'a self, command: &'a [OsString]) -> Verification<'a> {
        Verification {
            tree: self.tree,
            command,
            report: self.path.with_extension("failed"),
        }
    }

    /// Verify the batch, and reject changes until the rest passes. Returns the outcome when the own change is the culprit.
    fn settle_failures(
        &self,
        own: &Entry,
        base: &str,
        batch: &mut Vec<Stacked>,
    ) -> Result<Option<Outcome>> {
        let verification = self.verification(self.verify);
        loop {
            self.note(&format!("verifying {} change(s) on {base}", batch.len()))?;
            let failed = verification.failures(&[], None)?;
            if !failed.is_empty() {
                self.note(&format!("failed: {}", describe(&failed.join(" "))))?;
            }
            let mut rejected = false;
            // The quickest first: its culprit often fails the slower ones too.
            for check in failed {
                loop {
                    match self.reject_culprit(&verification, &check, base, batch)? {
                        Checked::Passes => break,
                        Checked::Rejected => rejected = true,
                        Checked::Broken(outcome) => return Ok(Some(outcome)),
                    }
                    if let Some(outcome) = own.settled()? {
                        return Ok(Some(outcome));
                    }
                }
            }
            if !rejected || batch.is_empty() {
                return Ok(None);
            }
        }
    }

    /// Run one check alone, since only a failure without the load of the others counts, and reject the change that fails it.
    fn reject_culprit(
        &self,
        verification: &Verification,
        check: &str,
        base: &str,
        batch: &mut Vec<Stacked>,
    ) -> Result<Checked> {
        let log = self.path.with_extension("log");
        if batch.is_empty()
            || verification
                .failures(&[check.to_owned()], Some(&log))?
                .is_empty()
        {
            return Ok(Checked::Passes);
        }
        let commits: Vec<&str> = batch
            .iter()
            .map(|stacked| stacked.commit.as_str())
            .collect();
        let Some(index) = verification.culprit(check, base, &commits, &log)? else {
            self.note(&format!("{} fails without any change", describe(check)))?;
            std::io::copy(&mut File::open(&log)?, &mut std::io::stderr())?;
            return Ok(Checked::Broken(Outcome::Broken(describe(check).to_owned())));
        };
        let culprit = batch.remove(index);
        self.note(&format!(
            "rejected {} for {}",
            culprit.entry.tip,
            describe(check)
        ))?;
        self.explain(&culprit, check, base, &batch[..index], &log)?;
        culprit.entry.settle("rejected")?;
        let rest = std::mem::take(batch)
            .into_iter()
            .map(|stacked| stacked.entry);
        *batch = stack_all(self.tree, base, rest.collect())?.0;
        Ok(Checked::Rejected)
    }

    fn explain(
        &self,
        culprit: &Stacked,
        check: &str,
        base: &str,
        before: &[Stacked],
        log: &Path,
    ) -> Result<()> {
        let mut text = format!("{} fails with this change on {base}", describe(check));
        if !before.is_empty() {
            text.push_str(", after these waiting changes that pass it:\n");
            for stacked in before {
                text.push_str(&git(
                    self.tree,
                    &["log", "-1", "--format=  %h %s", &stacked.entry.tip],
                )?);
                text.push('\n');
            }
        }
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&fs::read(log)?));
        fs::write(culprit.entry.log(), text)?;
        Ok(())
    }
}

pub fn run(
    repo: &Path,
    commit: Option<&str>,
    upstream: &Upstream,
    tree: &Path,
    verify: &[OsString],
    recheck: Option<&str>,
) -> Result<Outcome> {
    if commit.is_none() {
        let changed = git(repo, &["status", "--porcelain"])?;
        ensure!(changed.is_empty(), "commit these changes first:\n{changed}");
    }
    let revision = format!("{}^{{commit}}", commit.unwrap_or("HEAD"));
    let tip = git(
        repo,
        &["rev-parse", "--verify", "--end-of-options", &revision],
    )?;
    let base = upstream.fetch(repo)?;
    let merges = git(
        repo,
        &["rev-list", "--merges", "--count", &format!("{base}..{tip}")],
    )?;
    ensure!(merges == "0", "rebase to remove merge commits first");
    if succeeds(repo, &["merge-base", "--is-ancestor", &tip, &base])? {
        return Ok(Outcome::Landed(tip));
    }

    let common = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let path = Path::new(&common)
        .join("git-trunk")
        .join(upstream.name.replace('/', "-"));
    fs::create_dir_all(&path)?;
    let (own, held) = enqueue(&path, &tip)?;
    let turn = File::create(path.with_extension("lock"))?;
    let queue = Queue {
        path,
        tree,
        upstream,
        verify,
        recheck,
    };
    let outcome = loop {
        if let Some(outcome) = own.settled()? {
            break Ok(outcome);
        }
        match turn.try_lock() {
            // The previous leader may have answered just before it finished.
            Ok(()) => {
                break match own.settled()? {
                    Some(outcome) => Ok(outcome),
                    None => prepare_tree(repo, tree, &base).and_then(|()| queue.lead(&own)),
                };
            }
            Err(TryLockError::WouldBlock) => sleep(Duration::from_secs(1)),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    };
    remove(&own.log())?;
    remove(&own.path)?;
    drop(held);
    outcome
}
