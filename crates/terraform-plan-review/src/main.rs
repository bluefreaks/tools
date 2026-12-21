mod access;
mod iam;
mod plan;
mod policy;
mod recovery;

use std::{
    fs::File,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use plan::Plan;
use policy::Policy;

#[derive(Parser)]
#[command(
    version,
    about = "Review Terraform plan JSON against caller-owned policy data"
)]
struct Args {
    /// Caller-owned JSON policy
    policy: PathBuf,
    /// Terraform plan exit code
    code: PlanExit,
    environment: String,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum PlanExit {
    #[value(name = "0")]
    NoChange,
    #[value(name = "2")]
    Change,
}

fn run(args: Args) -> Result<()> {
    let policy: Policy = serde_json::from_reader(
        File::open(&args.policy).context("cannot open Terraform review policy")?,
    )
    .context("invalid Terraform review policy")?;
    let input: serde_json::Value =
        serde_json::from_reader(io::stdin().lock()).context("invalid Terraform plan JSON")?;
    let plan = serde_json::from_value::<Plan>(input);
    let reasons = match plan {
        Ok(plan) => policy.review(&plan, args.code == PlanExit::Change, &args.environment)?,
        Err(_) => vec!["Terraform did not produce a recognized plan".to_owned()],
    };
    let mut stdout = io::stdout().lock();
    for reason in reasons {
        writeln!(stdout, "- {reason}")?;
    }
    Ok(())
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
