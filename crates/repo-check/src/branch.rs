use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use regex::Regex;

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    pattern: String,
    #[arg(long)]
    guidance: String,
    #[arg(long, default_value = "")]
    branch: String,
}

pub fn run(args: Args) -> Result<bool> {
    if args.branch.is_empty() {
        eprintln!("branch-name: pass the branch name as an argument or HEAD_REF");
        return Ok(false);
    }
    if Regex::new(&args.pattern)?.is_match(&args.branch)
        && Command::new("git")
            .args(["check-ref-format", "--branch", &args.branch])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("run git check-ref-format")?
            .success()
    {
        return Ok(true);
    }
    println!("::error::Branch '{}' {}", args.branch, args.guidance);
    Ok(false)
}
