use std::ffi::OsString;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::{BorrowedFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, ExitStatus};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rustix::fs::{FlockOperation, flock};
use rustix::net::{AddressFamily, SocketType, bind, socket};
use rustix::process::{Pid, Signal, kill_process_group, setsid};

#[derive(Parser)]
#[command(version, about = "Run bounded and isolated Unix developer tooling")]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Run a command in its own process group within a time budget.
    Run {
        #[arg(value_parser = clap::value_parser!(u32).range(1..))]
        seconds: u32,
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// Start a new session and replace this process with the command.
    Session {
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// Acquire a lock on an inherited file descriptor and probe loopback ports.
    Lease {
        #[arg(value_parser = clap::value_parser!(i32).range(3..))]
        fd: RawFd,
        #[arg(required = true, num_args = 1.., value_parser = clap::value_parser!(u16).range(1..))]
        ports: Vec<u16>,
    },
    /// Print the number of seconds elapsed since a path's modification time.
    Age { path: PathBuf },
}

fn command(args: &[OsString]) -> Command {
    let mut builder = Command::new(&args[0]);
    builder.args(&args[1..]);
    builder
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
    let mut command = command(args);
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

fn lease(fd: RawFd, ports: Vec<u16>) -> Result<()> {
    // This single-threaded subcommand checks the inherited descriptor before borrowing it.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
        return Err(io::Error::last_os_error()).context("open inherited lease descriptor");
    }
    let file = unsafe { BorrowedFd::borrow_raw(fd) };
    flock(file, FlockOperation::NonBlockingLockExclusive).context("acquire lease")?;
    let result = ports
        .into_iter()
        .map(|port| {
            let socket = socket(AddressFamily::INET, SocketType::STREAM, None)?;
            bind(&socket, &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
            Ok(socket)
        })
        .collect::<rustix::io::Result<Vec<_>>>();
    if let Err(error) = result {
        flock(file, FlockOperation::Unlock)
            .context("release lease after unsuccessful port probe")?;
        return Err(error).context("bind loopback port");
    }
    Ok(())
}

fn run() -> Result<ExitCode> {
    match Cli::parse().action {
        Action::Run { seconds, command } => return run_bounded(&command, seconds),
        Action::Session { command: args } => {
            setsid().context("create command session")?;
            return Err(command(&args).exec()).context("execute command in new session");
        }
        Action::Lease { fd, ports } => lease(fd, ports)?,
        Action::Age { path } => println!("{}", path.metadata()?.modified()?.elapsed()?.as_secs()),
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("process-guard: {error:#}");
            ExitCode::FAILURE
        }
    }
}
