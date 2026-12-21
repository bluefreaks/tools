mod ci;
mod formal;
mod gradle;
mod lifecycle;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde::de::DeserializeOwned;
use walkdir::WalkDir;

#[derive(Parser)]
#[command(about = "Check repository development contracts")]
struct Args {
    #[command(subcommand)]
    command: Check,
}

#[derive(Subcommand)]
enum Check {
    /// Check workflow, tools, and task contracts.
    Ci {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        policy: PathBuf,
    },
    /// Check retirement policy, live registrations, and release history.
    Lifecycle {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        policy: PathBuf,
        #[arg(long)]
        today: Option<String>,
    },
    /// Compare a formal coverage manifest to models, sources, and task inputs.
    FormalSync {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        models: PathBuf,
        #[arg(long)]
        tasks: PathBuf,
        #[arg(long)]
        task: String,
    },
    /// Check cross-platform artifact coverage in Gradle dependency verification metadata.
    GradleParity {
        metadata: PathBuf,
        #[arg(long)]
        policy: PathBuf,
    },
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

fn parse_toml<T: DeserializeOwned>(path: &Path) -> Result<T> {
    toml::from_str(&read(path)?).with_context(|| format!("parsing {}", path.display()))
}

fn parse_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_str(&read(path)?).with_context(|| format!("parsing {}", path.display()))
}

fn glob(pattern: &str) -> Result<Glob> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .with_context(|| format!("invalid glob {pattern:?}"))
}

fn globs(patterns: &[String]) -> Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        set.add(glob(pattern)?);
    }
    Ok(set.build()?)
}

fn files(root: &Path, directory: &Path) -> Result<Vec<PathBuf>> {
    files_to_depth(root, directory, usize::MAX)
}

fn files_to_depth(root: &Path, directory: &Path, depth: usize) -> Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for entry in WalkDir::new(root.join(directory))
        .max_depth(depth)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| entry.file_name() != "node_modules")
    {
        let entry = entry.with_context(|| format!("walking {}", directory.display()))?;
        if entry.file_type().is_file() {
            result.push(entry.into_path().strip_prefix(root)?.to_path_buf());
        }
    }
    Ok(result)
}

fn findings(mut errors: Vec<String>, ok: impl std::fmt::Display) -> Result<()> {
    if !errors.is_empty() {
        errors.sort();
        bail!(errors.join("\n"));
    }
    println!("{ok}");
    Ok(())
}

fn run(args: Args) -> Result<()> {
    match args.command {
        Check::Ci { root, policy } => ci::check(&root, &policy),
        Check::Lifecycle {
            root,
            policy,
            today,
        } => lifecycle::check(&root, &policy, today.as_deref()),
        Check::FormalSync {
            root,
            manifest,
            models,
            tasks,
            task,
        } => formal::check(&root, &manifest, &models, &tasks, &task),
        Check::GradleParity { metadata, policy } => gradle::check(&metadata, &policy),
    }
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
