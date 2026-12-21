use std::io;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use serde::Deserialize;

#[derive(Parser)]
#[command(about = "Select delivery targets from caller-supplied evidence")]
struct Args {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Read selection inputs as JSON from standard input
    Select,
    /// Calculate a strictly increasing calendar release version
    Version {
        #[arg(long)]
        year: u32,
        #[arg(long)]
        month: u32,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        previous: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum Selection {
    All,
    Changed,
    Only { name: String },
}

#[derive(Deserialize)]
struct Plan {
    selection: Selection,
    allow_pinned: bool,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    forward: bool,
    pinned: bool,
    current_digest: Option<String>,
    desired_digest: Option<String>,
    source_changed: bool,
}

fn select(plan: Plan) -> Vec<String> {
    let mut names = Vec::new();
    for target in plan.targets {
        let Some(digest) = target.desired_digest else {
            continue;
        };
        if !target.forward || (target.pinned && !plan.allow_pinned) {
            continue;
        }
        let selected = match &plan.selection {
            Selection::All => true,
            Selection::Only { name } => name == &target.name,
            Selection::Changed => {
                target
                    .current_digest
                    .is_some_and(|current| current != digest)
                    || target.source_changed
            }
        };
        if selected {
            names.push(target.name);
        }
    }
    names
}

fn version(year: u32, month: u32, revision: u64, previous: Option<String>) -> Result<String> {
    ensure!((1..=12).contains(&month), "invalid month");
    ensure!(revision > 0, "revision must be positive");
    let (year, month, revision) = match previous {
        Some(previous) => {
            let previous = previous
                .split('.')
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()?;
            let [last_year, last_month, last_revision] = previous.as_slice() else {
                anyhow::bail!("previous version must contain three components");
            };
            if (u64::from(year), u64::from(month)) > (*last_year, *last_month) {
                (u64::from(year), u64::from(month), revision)
            } else {
                let increment = last_revision.checked_add(1).context("revision overflow")?;
                (*last_year, *last_month, revision.max(increment))
            }
        }
        None => (year.into(), month.into(), revision),
    };
    Ok(format!("{year}.{month}.{revision}"))
}

fn main() -> Result<()> {
    match Args::parse().command {
        Action::Select => {
            let input = serde_json::from_reader(io::stdin().lock()).context("read plan")?;
            println!("{}", serde_json::to_string(&select(input))?);
        }
        Action::Version {
            year,
            month,
            revision,
            previous,
        } => {
            println!("{}", version(year, month, revision, previous)?);
        }
    }
    Ok(())
}
