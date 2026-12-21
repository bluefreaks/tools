use std::ffi::OsString;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;

#[derive(Parser)]
#[command(about = "Run migration and deployment hooks, optionally with an admission fence")]
struct Args {
    #[arg(long)]
    fenced: bool,
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..), default_value_t = 60_000)]
    drain_timeout_ms: u64,
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..), default_value_t = 1_000)]
    poll_ms: u64,
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..), default_value_t = 3)]
    stable_checks: u64,
    #[arg(last = true, required = true, num_args = 1..)]
    hook: Vec<OsString>,
}

fn hook(args: &Args, phase: &str) -> Command {
    let mut command = Command::new(&args.hook[0]);
    command
        .args(&args.hook[1..])
        .arg(phase)
        .stdin(Stdio::null());
    command
}

fn invoke(args: &Args, phase: &str) -> Result<()> {
    let status = hook(args, phase)
        .status()
        .with_context(|| format!("could not run {phase} hook"))?;
    ensure!(status.success(), "{phase} hook failed ({status})");
    Ok(())
}

fn probe(args: &Args, remaining: Duration) -> Result<u64> {
    let remaining_ms = remaining.as_millis().max(1).to_string();
    let mut child = hook(args, "probe")
        .arg(remaining_ms)
        .stdout(Stdio::piped())
        .spawn()
        .context("could not run probe hook")?;
    let mut output = child.stdout.take().context("probe has no stdout")?;
    let started = Instant::now();
    let reader = thread::spawn(move || {
        let mut count = String::new();
        output.by_ref().take(129).read_to_string(&mut count)?;
        Ok::<_, std::io::Error>(count)
    });
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "probe hook failed ({status})");
            if reader.is_finished() {
                break;
            }
        }
        let left = remaining.saturating_sub(started.elapsed());
        if left.is_zero() {
            let _ = child.kill();
            child.wait()?;
            bail!("probe hook timed out");
        }
        thread::sleep(Duration::from_millis(10).min(left));
    }
    let count = reader
        .join()
        .map_err(|_| anyhow::anyhow!("probe output reader failed"))??;
    ensure!(count.len() <= 128, "probe output exceeds 128 bytes");
    let count = count.trim();
    ensure!(
        !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit()),
        "probe must print one nonnegative session count"
    );
    count.parse().context("invalid session count")
}

fn drain(args: &Args) -> Result<()> {
    let timeout = Duration::from_millis(args.drain_timeout_ms);
    let poll = Duration::from_millis(args.poll_ms);
    let start = Instant::now();
    let mut consecutive = 0;
    let mut last = None;
    while let Some(remaining) = timeout
        .checked_sub(start.elapsed())
        .filter(|t| !t.is_zero())
    {
        let count = probe(args, remaining).context("could not verify quiescence")?;
        consecutive = if count == 0 { consecutive + 1 } else { 0 };
        last = Some(count);
        if consecutive == args.stable_checks && start.elapsed() < timeout {
            return Ok(());
        }
        thread::sleep(poll.min(timeout.saturating_sub(start.elapsed())));
    }
    bail!("quiescence timed out (last={last:?}, stable={consecutive})")
}

fn run(args: &Args) -> Result<()> {
    invoke(args, "preflight")?;
    if !args.fenced {
        invoke(args, "migrate")?;
        return invoke(args, "deploy");
    }

    let setup = invoke(args, "hold")
        .and_then(|()| drain(args))
        .and_then(|()| invoke(args, "fence"));
    if let Err(error) = setup {
        if let Err(release) = invoke(args, "release") {
            eprintln!("release after failed preparation: {release:#}");
        }
        return Err(error);
    }

    invoke(args, "migrate")?;
    invoke(args, "unfence")?;
    invoke(args, "release")
}

fn main() -> Result<()> {
    run(&Args::parse())
}
