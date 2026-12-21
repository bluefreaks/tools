use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use clap::Parser;

#[derive(Parser)]
#[command(about = "Initialize, synchronize, or rebuild a local CodeGraph index")]
struct Cli {
    path: PathBuf,
}

fn codegraph(action: &str, path: &Path) -> Command {
    let mut command = Command::new("codegraph");
    command.arg(action).arg(path);
    command
}

fn run(cli: Cli) -> Result<()> {
    let status = codegraph("init", &cli.path).arg("--yes").status()?;
    ensure!(
        status.success(),
        "CodeGraph initialization failed: {status}"
    );
    let result = codegraph("status", &cli.path).arg("--json").output()?;
    ensure!(
        result.status.success(),
        "CodeGraph status failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let status: serde_json::Value =
        serde_json::from_slice(&result.stdout).context("invalid CodeGraph status JSON")?;
    let rebuild = status["index"]["reindexRecommended"]
        .as_bool()
        .context("CodeGraph status lacks index.reindexRecommended")?;
    let pending = ["added", "modified", "removed"].map(|kind| {
        status["pendingChanges"][kind]
            .as_u64()
            .with_context(|| format!("CodeGraph status lacks pendingChanges.{kind}"))
    });
    let [added, modified, removed] = pending;
    let changed = [added?, modified?, removed?] != [0, 0, 0];
    if !rebuild && !changed {
        println!("CodeGraph index is up to date");
        return Ok(());
    }
    let action = if rebuild { "index" } else { "sync" };
    let status = codegraph(action, &cli.path).status()?;
    ensure!(status.success(), "CodeGraph {action} failed: {status}");
    Ok(())
}

fn main() -> Result<()> {
    run(Cli::parse())
}
