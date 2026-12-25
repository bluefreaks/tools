use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};

pub fn git_command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(name);
    }
    command
        .current_dir(dir)
        .env("GIT_EDITOR", "true")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .args(args);
    command
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = git_command(dir, args).output().context("start git")?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

pub fn succeeds(dir: &Path, args: &[&str]) -> Result<bool> {
    Ok(git_command(dir, args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("start git")?
        .success())
}

pub struct Upstream<'a> {
    pub name: &'a str,
    pub remote: &'a str,
    pub branch: &'a str,
}

impl<'a> Upstream<'a> {
    pub fn parse(name: &'a str) -> Result<Self> {
        let (remote, branch) = name
            .split_once('/')
            .filter(|(remote, branch)| !remote.is_empty() && !branch.is_empty())
            .context("--upstream must look like origin/main")?;
        Ok(Self {
            name,
            remote,
            branch,
        })
    }

    /// Fetch and return the tip that the remote reports.
    pub fn fetch(&self, dir: &Path) -> Result<String> {
        let source = format!("refs/heads/{}", self.branch);
        let listed = git(dir, &["ls-remote", "--exit-code", self.remote, &source])?;
        let tip = listed
            .split_whitespace()
            .next()
            .context("git ls-remote printed nothing")?
            .to_owned();
        let refspec = format!("+{source}:refs/remotes/{}", self.name);
        // Simultaneous fetches compete for the ref lock. The loser still has the commit.
        let fetched = git(dir, &["fetch", "--quiet", self.remote, &refspec]);
        if !succeeds(dir, &["cat-file", "-e", &format!("{tip}^{{commit}}")])? {
            fetched?;
        }
        Ok(tip)
    }
}

pub fn reset(tree: &Path, commit: &str) -> Result<()> {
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
