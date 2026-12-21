use std::{
    fmt,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    process::{Child, Command, ExitStatus, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use regex::Regex;

#[derive(Debug)]
pub(crate) struct ProcessError {
    pub(crate) code: u8,
    message: String,
}

impl fmt::Display for ProcessError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(&self.message)
    }
}

impl std::error::Error for ProcessError {}

pub(crate) fn check_status(status: ExitStatus, operation: &str) -> Result<()> {
    if !status.success() {
        return Err(ProcessError {
            code: status
                .code()
                .and_then(|code| u8::try_from(code).ok())
                .unwrap_or(1),
            message: format!("{operation} ({status})"),
        }
        .into());
    }
    Ok(())
}

fn spawn(command: &mut Command) -> Result<Child> {
    command
        .stdin(Stdio::null())
        .spawn()
        .with_context(|| format!("Running {}", command.get_program().to_string_lossy()))
}

fn read_output(mut file: File) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut output = Vec::new();
    file.read_to_end(&mut output)?;
    Ok(output)
}

pub(crate) fn bounded(command: &mut Command, seconds: u64) -> Result<Output> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    let mut child = spawn(
        command
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?),
    )?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Output {
                status,
                stdout: read_output(stdout)?,
                stderr: read_output(stderr)?,
            });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            return Err(ProcessError {
                code: 124,
                message: format!(
                    "{} timed out after {seconds}s",
                    command.get_program().to_string_lossy()
                ),
            }
            .into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn successful(output: Output, operation: &str) -> Result<Vec<u8>> {
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        check_status(
            output.status,
            &format!("{operation} failed: {}", detail.trim_end()),
        )?;
    }
    io::stderr().write_all(&output.stderr)?;
    Ok(output.stdout)
}

fn capture(command: &mut Command, stream: bool) -> Result<(ExitStatus, String)> {
    let file = tempfile::NamedTempFile::new()?;
    let mut reader = File::open(file.path())?;
    let mut child = spawn(
        command
            .stdout(file.as_file().try_clone()?)
            .stderr(file.as_file().try_clone()?),
    )?;
    let status = loop {
        if stream {
            io::copy(&mut reader, &mut io::stdout())?;
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(100));
    };
    if stream {
        io::copy(&mut reader, &mut io::stdout())?;
    }
    reader.seek(SeekFrom::Start(0))?;
    let mut result = Vec::new();
    reader.read_to_end(&mut result)?;
    Ok((status, String::from_utf8_lossy(&result).into_owned()))
}

pub(crate) fn retry(command: &mut Command, stream: bool) -> Result<ExitStatus> {
    let rate_limited = Regex::new(
        r"(?i)(?:^|[^0-9])429\s+too\s+many\s+requests|toomanyrequests|quota\s+exceeded",
    )?;
    let retry_after = Regex::new(r"(?i)retry[-]after[^0-9]{0,20}([0-9]{1,4})")?;
    let delays = [15, 45, 75];
    for attempt in 0..=delays.len() {
        let (status, output) = capture(command, stream)?;
        if status.success() {
            return Ok(status);
        }
        let Some(&fallback) = delays
            .get(attempt)
            .filter(|_| rate_limited.is_match(&output))
        else {
            return Ok(status);
        };
        let delay = retry_after
            .captures(&output)
            .and_then(|captures| captures.get(1)?.as_str().parse::<u64>().ok())
            .unwrap_or(fallback)
            .min(90);
        if stream {
            eprintln!(
                "Retrying image pull in {delay}s after a rate limit (retry {}/{})",
                attempt + 1,
                delays.len()
            );
        }
        thread::sleep(Duration::from_secs(delay));
    }
    unreachable!("The final attempt returns its status")
}
