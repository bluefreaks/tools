mod compact;
mod runtime;
mod seeded;

use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

static SIGNAL: OnceLock<Arc<AtomicUsize>> = OnceLock::new();

#[derive(Parser)]
#[command(about = "Prove PostgreSQL migration replay and baseline equivalence")]
struct Cli {
    #[command(flatten)]
    runtime: RuntimeArgs,
    #[command(subcommand)]
    proof: Proof,
}

#[derive(Args)]
struct RuntimeArgs {
    /// Executable for the application migration and scratch database API.
    #[arg(long)]
    runtime: PathBuf,
    #[arg(long, allow_hyphen_values = true)]
    runtime_arg: Vec<String>,
    #[arg(long)]
    template: String,
}

#[derive(Subcommand)]
enum Proof {
    Compact(Box<compact::Compact>),
    Seeded(seeded::Seeded),
}

#[derive(Deserialize, Serialize)]
struct Migration {
    id: u64,
    name: String,
    path: PathBuf,
}

fn check_interrupt() -> Result<()> {
    ensure!(
        SIGNAL.get().unwrap().load(Ordering::Relaxed) == 0,
        "Interrupted"
    );
    Ok(())
}

fn main() {
    let args = Cli::parse();
    let signal = SIGNAL.get_or_init(|| Arc::new(AtomicUsize::new(0)));
    let result = (|| -> Result<()> {
        for number in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            signal_hook::flag::register_usize(number, signal.clone(), number as usize)?;
        }
        match args.proof {
            Proof::Compact(proof) => proof.run(&args.runtime),
            Proof::Seeded(proof) => proof.run(&args.runtime),
        }
    })();
    if let Err(error) = &result {
        eprintln!("{error:#}");
    }
    let interrupted = signal.load(Ordering::Relaxed);
    if interrupted != 0 {
        std::process::exit(128 + interrupted as i32);
    }
    if result.is_err() {
        std::process::exit(1);
    }
}
