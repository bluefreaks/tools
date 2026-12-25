mod due;
mod git;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use git::Upstream;

#[derive(Parser)]
#[command(about = "Find work that is due on a shared branch")]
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
}

fn run(cli: &Cli) -> Result<ExitCode> {
    let upstream = Upstream::parse(&cli.upstream)?;
    let Mode::Due { repo, items } = &cli.mode;
    let found = due::run(repo, &upstream, items)?;
    for line in &found {
        println!("{line}");
    }
    Ok(ExitCode::from(u8::from(found.is_empty())))
}

fn main() -> ExitCode {
    run(&Cli::parse()).unwrap_or_else(|error| {
        eprintln!("git-trunk: {error:#}");
        ExitCode::from(2)
    })
}
