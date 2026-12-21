mod batches;
mod evidence;

use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use serde::Serialize;

#[derive(Parser)]
#[command(
    version,
    about = "Read pinned Git source evidence and allocate review batches"
)]
struct Args {
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Read blob sizes and kinds for literal paths in a commit or tree.
    Inventory {
        #[arg(long)]
        repository: PathBuf,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        recursive: bool,
        #[arg(required = true, last = true)]
        paths: Vec<String>,
    },
    /// Read hunk ranges and optionally edited lines from a Git patch.
    Patch {
        #[arg(long)]
        repository: PathBuf,
        #[arg(long)]
        before: String,
        #[arg(long)]
        after: String,
        #[arg(long, default_value_t = 0)]
        context: u32,
        #[arg(long)]
        edits: bool,
        #[arg(required = true, last = true)]
        paths: Vec<String>,
    },
    /// Attribute selected source lines to Git commits.
    Blame {
        #[arg(long)]
        repository: PathBuf,
        #[arg(long)]
        revision: String,
        #[arg(long, required = true)]
        line: Vec<usize>,
        #[arg(last = true)]
        path: String,
    },
    /// Allocate JSON records from stdin into capacity-limited batches.
    Batch {
        #[arg(long)]
        max_bytes: u64,
        #[arg(long)]
        max_per_category: usize,
        /// Use input priority order and emit at most this many batches.
        #[arg(long)]
        limit: Option<usize>,
    },
}

fn print(value: impl Serialize) -> Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &value)?;
    output.write_all(b"\n")?;
    Ok(())
}

fn main() -> Result<()> {
    match Args::parse().command {
        Operation::Inventory {
            repository,
            revision,
            recursive,
            paths,
        } => print(evidence::inventory(
            &repository,
            &revision,
            recursive,
            &paths,
        )?),
        Operation::Patch {
            repository,
            before,
            after,
            context,
            edits,
            paths,
        } => print(evidence::patch(
            &repository,
            &before,
            &after,
            context,
            edits,
            &paths,
        )?),
        Operation::Blame {
            repository,
            revision,
            line,
            path,
        } => print(evidence::blame(&repository, &revision, &line, path)?),
        Operation::Batch {
            max_bytes,
            max_per_category,
            limit,
        } => {
            let entries = serde_json::from_reader(io::stdin().lock())?;
            print(batches::allocate(
                entries,
                max_bytes,
                max_per_category,
                limit,
            )?)
        }
    }
}
