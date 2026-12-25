use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::git::{Upstream, git, git_command, succeeds};
use anyhow::{Context, Result, bail, ensure};

/// A change stays in the queue only while its process holds the file lock.
struct Entry {
    path: PathBuf,
    tip: String,
}

pub enum Outcome {
    Landed(String),
    Conflict,
    Rejected,
}

fn enqueue(queue: &Path, tip: &str) -> Result<(Entry, File)> {
    let arrived = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = queue.join(format!("{arrived:039}-{}", std::process::id()));
    // Lock before the entry becomes visible, so nobody takes it for an abandoned one.
    let hidden = queue.join(format!(".{}", std::process::id()));
    let mut file = File::create(&hidden)?;
    file.lock()?;
    file.write_all(tip.as_bytes())?;
    fs::rename(&hidden, &path)?;
    let tip = tip.to_owned();
    Ok((Entry { path, tip }, file))
}

/// Waiting changes in arrival order, with this process first. Abandoned entries are removed.
fn waiting(queue: &Path, own: &Entry) -> Result<Vec<Entry>> {
    let mut paths = fs::read_dir(queue)?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    let mut entries = vec![Entry {
        path: own.path.clone(),
        tip: own.tip.clone(),
    }];
    for path in paths {
        let hidden = path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
        if path == own.path || hidden {
            continue;
        }
        let Ok(mut file) = OpenOptions::new().read(true).open(&path) else {
            continue; // Its process finished since the directory was read.
        };
        match file.try_lock() {
            // Its process may be removing the entry at this moment.
            Ok(()) => match fs::remove_file(&path) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            },
            Err(TryLockError::WouldBlock) => {
                let mut tip = String::new();
                file.read_to_string(&mut tip)?;
                if !tip.starts_with("landed ") {
                    entries.push(Entry { path, tip });
                }
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    Ok(entries)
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

fn reset(tree: &Path, commit: &str) -> Result<()> {
    if succeeds(
        tree,
        &["rev-parse", "--verify", "--quiet", "CHERRY_PICK_HEAD"],
    )? {
        git(tree, &["cherry-pick", "--abort"])?;
    }
    git(
        tree,
        &["checkout", "--quiet", "--force", "--detach", commit],
    )?;
    // Ignored files stay: they are the caches that make the next run fast.
    git(tree, &["clean", "--quiet", "--force", "-d"])?;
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

fn verified(tree: &Path, verify: &[OsString]) -> Result<bool> {
    // Standard output is reserved for the landed commit.
    let status = Command::new(&verify[0])
        .args(&verify[1..])
        .current_dir(tree)
        .stdin(Stdio::null())
        .stdout(std::io::stderr())
        .status()
        .with_context(|| format!("start {}", verify[0].display()))?;
    Ok(status.success())
}

/// Push the verified batch. Returns false when it conflicts with commits that arrived meanwhile.
/// With `recheck`, that quick command replaces another verification, which would never end on a busy branch.
fn push(
    tree: &Path,
    upstream: &Upstream,
    mut base: String,
    batch: &mut [(Entry, String)],
    recheck: Option<&str>,
) -> Result<bool> {
    loop {
        let tip = upstream.fetch(tree)?;
        if tip != base {
            let Some(recheck) = recheck else {
                return Ok(false);
            };
            reset(tree, &tip)?;
            for (entry, commit) in batch.iter_mut() {
                if !stack(tree, &entry.tip, &tip)? {
                    return Ok(false);
                }
                *commit = git(tree, &["rev-parse", "HEAD"])?;
            }
            if !verified(tree, &["sh", "-euc", recheck].map(OsString::from))? {
                return Ok(false);
            }
            base = tip;
        }
        let head = git(tree, &["rev-parse", "HEAD"])?;
        let target = format!("{head}:refs/heads/{}", upstream.branch);
        let pushed = git_command(tree, &["push", "--quiet", upstream.remote, &target])
            .stdout(Stdio::null())
            .status()
            .context("start git push")?
            .success();
        if pushed {
            return Ok(true);
        }
        let tip = upstream.fetch(tree)?;
        if tip == base {
            bail!("git push was refused");
        }
        if succeeds(tree, &["merge-base", "--is-ancestor", &head, &tip])? {
            return Ok(true);
        }
    }
}

fn lead(
    tree: &Path,
    queue: &Path,
    own: &Entry,
    upstream: &Upstream,
    verify: &[OsString],
    recheck: Option<&str>,
) -> Result<Outcome> {
    let mut limit = usize::MAX;
    loop {
        let base = upstream.fetch(tree)?;
        reset(tree, &base)?;
        let mut batch: Vec<(Entry, String)> = Vec::new();
        for entry in waiting(queue, own)? {
            if batch.len() >= limit {
                break;
            }
            if stack(tree, &entry.tip, &base)? {
                batch.push((entry, git(tree, &["rev-parse", "HEAD"])?));
            } else if batch.is_empty() {
                return Ok(Outcome::Conflict);
            }
            // A change that conflicts only with this batch leads its own turn later.
        }
        let head = git(tree, &["rev-parse", "HEAD"])?;
        if head != base {
            eprintln!("git-trunk: verifying {} change(s) on {base}", batch.len());
            if !verified(tree, verify)? {
                if batch.len() == 1 {
                    return Ok(Outcome::Rejected);
                }
                limit = batch.len() / 2;
                continue;
            }
            ensure!(
                git(tree, &["rev-parse", "HEAD"])? == head,
                "the verification command moved HEAD"
            );
            let changed = git(tree, &["status", "--porcelain"])?;
            ensure!(
                changed.is_empty(),
                "the verification command changed files:\n{changed}"
            );
            if !push(tree, upstream, base, &mut batch, recheck)? {
                continue;
            }
        }
        for (entry, commit) in &batch[1..] {
            // Its process may have stopped meanwhile. The change has landed either way.
            if let Ok(mut file) = OpenOptions::new().write(true).open(&entry.path) {
                write!(file, "landed {commit}")?;
            }
        }
        return Ok(Outcome::Landed(batch.swap_remove(0).1));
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
    let queue = Path::new(&common)
        .join("git-trunk")
        .join(upstream.name.replace('/', "-"));
    fs::create_dir_all(&queue)?;
    let (own, held) = enqueue(&queue, &tip)?;
    let turn = File::create(queue.with_extension("lock"))?;
    turn.lock()?;

    let state = fs::read_to_string(&own.path)?;
    let outcome = if let Some(commit) = state.strip_prefix("landed ") {
        Ok(Outcome::Landed(commit.to_owned()))
    } else {
        prepare_tree(repo, tree, &base)
            .and_then(|()| lead(tree, &queue, &own, upstream, verify, recheck))
    };
    fs::remove_file(&own.path)?;
    drop(held);
    outcome
}
