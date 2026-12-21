use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{Read, Write, pipe};
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use signal_hook::consts::{SIGINT, SIGTERM};

use crate::redact::Redactor;

pub fn stop_signals() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGTERM, SIGINT] {
        signal_hook::flag::register(signal, Arc::clone(&stop))?;
    }
    Ok(stop)
}

pub fn record(
    command: &[OsString],
    output: &Path,
    ready: &Path,
    mut redactor: Redactor,
    stop: &AtomicBool,
) -> Result<ExitCode> {
    ensure!(!stop.load(Ordering::Relaxed), "capture startup interrupted");
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)?;
    let (mut reader, writer) = pipe()?;
    let mut process = Command::new(&command[0]);
    process
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0);
    let mut child = redactor
        .without_secrets(&mut process)
        .spawn()
        .context("start capture process")?;
    drop(process);
    let pid = Pid::from_child(&child);
    let mut pending = Vec::new();
    let result = (|| -> Result<_> {
        ensure!(
            child.try_wait()?.is_none(),
            "capture process exited before becoming ready"
        );
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(ready)?;
        let mut chunk = [0; 8192];
        let mut stopped_at = None;
        let mut escalated = false;
        let mut eof = false;
        loop {
            if stop.load(Ordering::Relaxed) && stopped_at.is_none() {
                let _ = kill_process_group(pid, Signal::TERM);
                stopped_at = Some(Instant::now());
            }
            if let Some(stopped_at) = stopped_at {
                if stopped_at.elapsed() >= Duration::from_secs(4) {
                    anyhow::bail!("capture process did not stop");
                }
                if !escalated && stopped_at.elapsed() >= Duration::from_secs(2) {
                    let _ = kill_process_group(pid, Signal::KILL);
                    escalated = true;
                }
            }
            if eof {
                if let Some(status) = child.try_wait()? {
                    redactor.write(&mut pending, &mut output, true)?;
                    output.flush()?;
                    return Ok(if stopped_at.is_some() {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(
                            status
                                .code()
                                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
                                as u8,
                        )
                    });
                }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            if !read_ready(&reader)? {
                continue;
            }
            let count = reader.read(&mut chunk)?;
            eof = count == 0;
            pending.extend_from_slice(&chunk[..count]);
            redactor.write(&mut pending, &mut output, false)?;
            output.flush()?;
        }
    })();
    if result.is_err() && child.try_wait().ok().flatten().is_none() {
        let _ = kill_process_group(pid, Signal::KILL);
        let _ = child.wait();
    }
    result
}

fn read_ready(reader: &impl AsFd) -> Result<bool> {
    let mut fds = [PollFd::new(reader, PollFlags::IN)];
    match poll(
        &mut fds,
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 50_000_000,
        }),
    ) {
        Ok(0) | Err(Errno::INTR) => Ok(false),
        Ok(_) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

pub fn probe(command: &mut Command, seconds: u32, stop: &AtomicBool) -> Result<Vec<u8>> {
    const MAX_OUTPUT: usize = 16 * 1024 * 1024;
    let deadline = Instant::now() + Duration::from_secs(seconds.into());
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .context("start discovery probe")?;
    let pid = Pid::from_child(&child);
    let mut reader = child.stdout.take().context("open discovery probe pipe")?;
    let result = (|| -> Result<_> {
        let mut output = Vec::new();
        let mut chunk = [0; 8192];
        let mut eof = false;
        while Instant::now() < deadline {
            ensure!(!stop.load(Ordering::Relaxed), "discovery probe interrupted");
            if eof {
                if let Some(status) = child.try_wait()? {
                    ensure!(status.success(), "discovery probe failed ({status})");
                    return Ok(output);
                }
                std::thread::sleep(Duration::from_millis(50));
            } else if read_ready(&reader)? {
                let count = reader.read(&mut chunk)?;
                eof = count == 0;
                ensure!(
                    output.len() + count <= MAX_OUTPUT,
                    "discovery probe output exceeds 16 MiB"
                );
                output.extend_from_slice(&chunk[..count]);
            }
        }
        anyhow::bail!("discovery probe exceeded {seconds} seconds")
    })();
    if result.is_err() && child.try_wait().ok().flatten().is_none() {
        let _ = kill_process_group(pid, Signal::KILL);
        let _ = child.wait();
    }
    result
}
