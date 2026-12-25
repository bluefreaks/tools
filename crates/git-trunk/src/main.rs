mod due;
mod git;
mod land;
mod queue;
mod verification;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use git::Upstream;
use queue::Outcome;

#[derive(Parser)]
#[command(about = "Find work that is due on a shared branch and land verified commits on it")]
struct Cli {
    /// Remote-tracking branch, such as origin/main.
    #[arg(long, global = true, default_value = "origin/main")]
    upstream: String,
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// List items whose time has come or whose files changed upstream.
    Due {
        /// Checkout of the repository that the items refer to.
        #[arg(long)]
        repo: PathBuf,
        /// Directory with one Markdown file per item.
        items: PathBuf,
    },
    /// Verify waiting commits together and push them upstream.
    Land {
        /// Dedicated worktree for verification. Created when missing; uncommitted changes in it are discarded.
        #[arg(long)]
        tree: PathBuf,
        /// Change to land instead of the current worktree. The caller needs no worktree for it.
        #[arg(long)]
        commit: Option<String>,
        /// Quick shell command that decides whether verified commits may move onto a newer upstream. Without it, they are verified again.
        #[arg(long)]
        recheck: Option<String>,
        /// Command that verifies the integrated commits.
        #[arg(last = true, required = true, num_args = 1..)]
        verify: Vec<OsString>,
    },
}

fn run(cli: &Cli) -> Result<ExitCode> {
    let upstream = Upstream::parse(&cli.upstream)?;
    match &cli.mode {
        Mode::Due { repo, items } => {
            let found = due::run(repo, &upstream, items)?;
            for line in &found {
                println!("{line}");
            }
            Ok(ExitCode::from(u8::from(found.is_empty())))
        }
        Mode::Land {
            tree,
            commit,
            recheck,
            verify,
        } => {
            let repo = std::env::current_dir()?;
            Ok(
                match land::run(
                    &repo,
                    commit.as_deref(),
                    &upstream,
                    &std::path::absolute(tree)?,
                    verify,
                    recheck.as_deref(),
                )? {
                    Outcome::Landed(commit) => {
                        println!("{commit}");
                        ExitCode::SUCCESS
                    }
                    Outcome::Conflict => {
                        eprintln!(
                            "git-trunk: conflicts with {}; rebase and retry",
                            cli.upstream
                        );
                        ExitCode::from(3)
                    }
                    Outcome::Rejected(reason) => {
                        eprintln!(
                            "git-trunk: {reason}\ngit-trunk: fix this change on top of {}, then land it again",
                            cli.upstream
                        );
                        ExitCode::from(4)
                    }
                    Outcome::Broken(check) => {
                        eprintln!(
                            "git-trunk: {check} also fails on {} without any waiting change. Repair this machine or {} first, then land again",
                            cli.upstream, cli.upstream
                        );
                        ExitCode::from(5)
                    }
                },
            )
        }
    }
}

fn main() -> ExitCode {
    run(&Cli::parse()).unwrap_or_else(|error| {
        eprintln!("git-trunk: {error:#}");
        ExitCode::from(2)
    })
}
