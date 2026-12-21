use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use tempfile::NamedTempFile;

mod audit;
mod policy;
mod sql;

#[derive(Parser)]
#[command(about = "Generate and audit a PostgreSQL sanitization plan")]
struct Cli {
    #[arg(long)]
    policy: PathBuf,
    #[arg(long)]
    sanitize_template: PathBuf,
    #[arg(long)]
    verify_template: PathBuf,
    #[arg(long)]
    sanitize_output: PathBuf,
    #[arg(long)]
    verify_output: PathBuf,
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    Generate,
    /// Read a PostgreSQL catalog snapshot as JSON from standard input.
    Audit,
}

fn write_pending(path: &Path, sql: &str) -> Result<NamedTempFile> {
    use std::io::Write;
    let directory = path.parent().filter(|part| !part.as_os_str().is_empty());
    let mut file = NamedTempFile::new_in(directory.unwrap_or_else(|| Path::new(".")))?;
    file.write_all(sql.as_bytes())?;
    Ok(file)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    ensure!(
        cli.sanitize_output != cli.verify_output,
        "output paths must be distinct"
    );
    let policy = policy::Policy::read(&cli.policy)?;
    let generated = sql::generate(
        &policy,
        &fs::read_to_string(&cli.sanitize_template)
            .with_context(|| format!("read {}", cli.sanitize_template.display()))?,
        &fs::read_to_string(&cli.verify_template)
            .with_context(|| format!("read {}", cli.verify_template.display()))?,
    )?;
    match cli.command {
        Operation::Generate => {
            let sanitize = write_pending(&cli.sanitize_output, &generated.sanitize)?;
            let verify = write_pending(&cli.verify_output, &generated.verify)?;
            sanitize.persist(&cli.sanitize_output)?;
            verify.persist(&cli.verify_output)?;
        }
        Operation::Audit => {
            let catalog =
                serde_json::from_reader(io::stdin().lock()).context("read catalog JSON")?;
            let mut violations = audit::inspect(&policy, &catalog)?;
            for (path, expected) in [
                (&cli.sanitize_output, &generated.sanitize),
                (&cli.verify_output, &generated.verify),
            ] {
                if fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?
                    != *expected
                {
                    violations.push(audit::Violation::drift(path));
                }
            }
            serde_json::to_writer(io::stdout().lock(), &violations)?;
            println!();
            if !violations.is_empty() {
                std::process::exit(1);
            }
        }
    }
    Ok(())
}
