mod exceptions;
mod publish;
mod record;
mod redact;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::atomic::AtomicBool;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use redact::Redactor;

#[derive(Parser)]
#[command(
    version,
    about = "Redact evidence and summarize Android exception logs"
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Publish a sanitized copy of a staged evidence tree.
    Publish {
        #[command(flatten)]
        redaction: Redaction,
        source: PathBuf,
        destination: PathBuf,
    },
    /// Record a subprocess's redacted stdout and stderr.
    Record {
        #[command(flatten)]
        redaction: Redaction,
        output: PathBuf,
        ready: PathBuf,
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// Save a line count, or summarize exceptions after the saved position.
    Exceptions {
        #[arg(long)]
        mark: bool,
        #[arg(long)]
        capture_running: bool,
        #[arg(long, default_value = "exceptions")]
        label: String,
        log: PathBuf,
        cursor: PathBuf,
    },
}

#[derive(Args)]
struct Redaction {
    /// Redact the value of this environment variable with this replacement.
    #[arg(long, value_name = "NAME=REPLACEMENT")]
    secret_env: Vec<String>,
    /// Discover additional secrets in capture group 1 of this regex.
    #[arg(long, requires = "discover_replacement")]
    discover_pattern: Option<String>,
    #[arg(long, requires = "discover_pattern")]
    discover_replacement: Option<String>,
    /// Command to probe for discovered values before processing evidence.
    #[arg(long, requires = "discover_pattern")]
    probe: Option<OsString>,
    #[arg(long, requires = "probe", allow_hyphen_values = true)]
    probe_arg: Vec<OsString>,
    #[arg(long, requires = "probe", default_value_t = 15, value_parser = clap::value_parser!(u32).range(1..))]
    probe_timeout: u32,
}

impl Redaction {
    fn redactor(&self, stop: &AtomicBool) -> Result<Redactor> {
        let mut redactor = Redactor::new(
            &self.secret_env,
            self.discover_pattern
                .as_deref()
                .zip(self.discover_replacement.as_deref()),
        )?;
        if let Some(program) = &self.probe {
            let mut command = Command::new(program);
            command.args(&self.probe_arg);
            let output = record::probe(
                redactor.without_secrets(&mut command),
                self.probe_timeout,
                stop,
            )?;
            redactor.observe(&output)?;
        }
        Ok(redactor)
    }
}

fn run() -> Result<ExitCode> {
    match Cli::parse().command {
        Action::Publish {
            redaction,
            source,
            destination,
        } => {
            let stop = record::stop_signals()?;
            let path = publish::publish(&source, &destination, redaction.redactor(&stop)?, &stop)?;
            println!("{}", path.display());
        }
        Action::Record {
            redaction,
            output,
            ready,
            command,
        } => {
            let stop = record::stop_signals()?;
            return record::record(&command, &output, &ready, redaction.redactor(&stop)?, &stop);
        }
        Action::Exceptions {
            mark,
            capture_running,
            label,
            log,
            cursor,
        } => {
            exceptions::report(&log, &cursor, mark, capture_running, &label)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("log-evidence: {error:#}");
            ExitCode::FAILURE
        }
    }
}
