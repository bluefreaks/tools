mod reachability;
mod reduce;

use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(about = "Reduce release provenance and count revision reachability")]
struct Args {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Resolve ordered evidence from caller-supplied JSON on standard input
    Reduce,
    /// Count commits reachable from each tag with the supplied prefix
    CountTags {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        prefix: String,
    },
}

fn main() -> Result<()> {
    match Args::parse().command {
        Action::Reduce => {
            let input = serde_json::from_reader(io::stdin().lock()).context("read evidence")?;
            println!("{}", serde_json::to_string(&reduce::run(input)?)?);
        }
        Action::CountTags { root, prefix } => {
            println!(
                "{}",
                serde_json::to_string(&reachability::count_tags(&root, &prefix)?)?
            );
        }
    }
    Ok(())
}
