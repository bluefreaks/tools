use std::ffi::OsString;
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitCode, ExitStatus};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use rustix::process::{Pid, Signal, kill_process_group, setsid};

#[derive(Parser)]
#[command(about = "Run a command in its own process group within a time budget")]
struct Cli {
    #[arg(value_parser = clap::value_parser!(u32).range(1..))]
    seconds: u32,
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

fn wait_for(child: &mut Child, duration: Duration) -> io::Result<Option<ExitStatus>> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let Some(remaining) = duration.checked_sub(start.elapsed()) else {
            return Ok(None);
        };
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
}

fn run_bounded(args: &[OsString], seconds: u32) -> Result<ExitCode> {
    let mut command = Command::new(&args[0]);
    command.args(&args[1..]);
    // The child only calls the async-signal-safe setsid syscall before exec.
    unsafe {
        command.pre_exec(|| setsid().map(|_| ()).map_err(Into::into));
    }
    let mut child = command.spawn().context("start command")?;
    if let Some(status) = wait_for(&mut child, Duration::from_secs(seconds.into()))? {
        return Ok(ExitCode::from(
            status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)) as u8,
        ));
    }
    let group = Pid::from_child(&child);
    let _ = kill_process_group(group, Signal::TERM);
    if wait_for(&mut child, Duration::from_secs(3))?.is_none() {
        let _ = kill_process_group(group, Signal::KILL);
        let _ = wait_for(&mut child, Duration::from_secs(5))?;
    }
    eprintln!("process-guard: command timed out after {seconds}s");
    Ok(ExitCode::from(124))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run_bounded(&cli.command, cli.seconds) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("process-guard: {error:#}");
            ExitCode::FAILURE
        }
    }
}
