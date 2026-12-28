use std::ffi::OsString;
use std::io::{self, Write};
use std::process::{Command, ExitStatus, Stdio};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde_json::json;

const GIT_CONTEXT: [&str; 4] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"];

#[derive(Parser)]
#[command(about = "Verify a revision range and emit evidence of it")]
struct Cli {
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Prove a clean linear revision, run validation, and emit evidence on success.
    Proof {
        #[arg(long, allow_hyphen_values = true)]
        base: String,
        #[arg(long)]
        upstream: String,
        #[arg(long)]
        validator: String,
        #[arg(long = "validator-arg", allow_hyphen_values = true)]
        validator_args: Vec<OsString>,
        #[arg(last = true, required = true, num_args = 1..)]
        verification: Vec<OsString>,
    },
}

fn clear_git_context(command: &mut Command) -> &mut Command {
    for name in GIT_CONTEXT {
        command.env_remove(name);
    }
    command
}

fn git_command(args: &[&str]) -> Command {
    let mut command = Command::new("git");
    clear_git_context(&mut command).args(args);
    command
}

fn git(args: &[&str]) -> Result<String> {
    let output = git_command(args).output().context("start git")?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

fn commit(rev: &str) -> Result<String> {
    git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{rev}^{{commit}}"),
    ])
}

fn child_status(command: &mut Command) -> Result<ExitStatus> {
    command
        .status()
        .with_context(|| format!("start {}", command.get_program().to_string_lossy()))
}

fn check_clean_revision(head: &str, base: &str, upstream: &str) -> Result<()> {
    let upstream = commit(upstream)?;
    ensure!(
        child_status(&mut git_command(&[
            "merge-base",
            "--is-ancestor",
            &upstream,
            base
        ]))?
        .success()
            && commit("HEAD")? == head
            && git(&["status", "--porcelain", "--untracked-files=normal"])?.is_empty(),
        "Stay on the clean verified revision based on the configured upstream."
    );
    Ok(())
}

fn proof(
    base: &str,
    upstream: &str,
    validator: &str,
    validator_args: &[OsString],
    verification: &[OsString],
) -> Result<ExitStatus> {
    let base = commit(base)?;
    let head = commit("HEAD")?;
    let range = format!("{base}..{head}");
    ensure!(
        child_status(&mut git_command(&[
            "merge-base",
            "--is-ancestor",
            &base,
            &head
        ]))?
        .success()
            && git(&["rev-list", "-1", "--merges", &range])?.is_empty(),
        "Select a linear revision range."
    );
    match child_status(&mut git_command(&["diff", "--quiet", &base, &head, "--"]))?.code() {
        Some(1) => (),
        Some(0) => bail!("Select a revision range with changes."),
        status => bail!("git diff failed: {status:?}"),
    }
    check_clean_revision(&head, &base, upstream)?;
    let commits = git(&["rev-list", "--reverse", &range])?;
    let revision = json!({"base": base, "commits": commits.lines().collect::<Vec<_>>(), "tree": git(&["rev-parse", &format!("{head}^{{tree}}")])?});
    let mut validator = clear_git_context(&mut Command::new(validator))
        .args(validator_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("start revision validator")?;
    let mut stdin = validator.stdin.take().context("open validator stdin")?;
    let revision = serde_json::to_vec(&revision)?;
    let (write_result, evidence) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(&revision));
        let evidence = validator.wait_with_output();
        (writer.join(), evidence)
    });
    let evidence = evidence.context("wait for revision validator")?;
    if !evidence.status.success() {
        return Ok(evidence.status);
    }
    write_result
        .map_err(|_| anyhow::anyhow!("revision writer panicked"))?
        .context("send revision to validator")?;
    let [program, args @ ..] = verification else {
        bail!("missing verification command")
    };
    let status = child_status(
        clear_git_context(&mut Command::new(program))
            .args(args)
            .stdout(io::stderr()),
    )?;
    if status.success() {
        check_clean_revision(&head, &base, upstream)?;
        ensure!(
            !evidence.stdout.is_empty(),
            "validator did not emit evidence"
        );
        io::stdout().write_all(&evidence.stdout)?;
    }
    Ok(status)
}

fn run(cli: Cli) -> Result<ExitStatus> {
    match cli.mode {
        Mode::Proof {
            base,
            upstream,
            validator,
            validator_args,
            verification,
        } => proof(&base, &upstream, &validator, &validator_args, &verification),
    }
}

fn main() -> Result<()> {
    let status = run(Cli::parse())?;
    use std::os::unix::process::ExitStatusExt;
    std::process::exit(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
    );
}
