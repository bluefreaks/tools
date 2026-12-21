use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::{Command, ExitStatus, Stdio};

use anyhow::{Context, Result, bail, ensure};
use clap::{ArgAction, Parser, Subcommand};
use serde_json::json;

const GIT_CONTEXT: [&str; 4] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"];

#[derive(Parser)]
#[command(about = "Run affected tasks or verify revision evidence in a Git checkout")]
struct Cli {
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Run mise tasks against the merge base, including working-tree changes.
    WorkingTree {
        #[arg(long)]
        upstream: String,
        #[arg(long)]
        base_env: String,
        #[arg(long)]
        commit_check: String,
        #[arg(long, action = ArgAction::Set, default_value_t = false)]
        all: bool,
        #[arg(long, action = ArgAction::Set, default_value_t = false)]
        force: bool,
        #[arg(long, action = ArgAction::Set, default_value_t = false)]
        no_local: bool,
        #[arg(long)]
        extra_tasks: String,
        #[arg(long = "all-env", value_parser = assignment)]
        all_env: Vec<(String, String)>,
        #[arg(last = true, required = true, num_args = 1..)]
        tasks: Vec<OsString>,
    },
    /// Run committed-only mise tasks for the range supplied by a prek pre-push hook.
    PrePush {
        #[arg(long)]
        upstream: String,
        #[arg(last = true, required = true, num_args = 1..)]
        args: Vec<OsString>,
    },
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

fn assignment(value: &str) -> Result<(String, String), String> {
    let (name, value) = value.split_once('=').ok_or("expected NAME=value")?;
    if name.is_empty() {
        return Err("environment name must not be empty".into());
    }
    Ok((name.to_owned(), value.to_owned()))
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

fn merge_base(head: &str, upstream: &str) -> Result<String> {
    let upstream = commit(upstream)?;
    git(&["merge-base", head, &upstream])
}

fn mise_run() -> Command {
    let mut command = Command::new("mise");
    clear_git_context(&mut command).args(["run", "-c", "--output", "prefix"]);
    command
}

fn child_status(command: &mut Command) -> Result<ExitStatus> {
    command
        .status()
        .with_context(|| format!("start {}", command.get_program().to_string_lossy()))
}

fn is_zero_ref(rev: &str) -> bool {
    !rev.is_empty() && rev.bytes().all(|byte| byte == b'0')
}

fn pre_push(upstream: &str, args: &[OsString]) -> Result<ExitStatus> {
    let head = env::var("PRE_COMMIT_TO_REF")
        .ok()
        .filter(|rev| !rev.is_empty())
        .unwrap_or_else(|| "HEAD".to_owned());
    if is_zero_ref(&head) {
        return Ok(ExitStatus::default());
    }
    let head = commit(&head)?;
    let base = env::var("PRE_COMMIT_FROM_REF").unwrap_or_default();
    let base = if base.is_empty() || is_zero_ref(&base) {
        merge_base(&head, upstream)?
    } else {
        commit(&base)?
    };
    if base == head {
        return Ok(ExitStatus::default());
    }
    child_status(
        mise_run()
            .args(["--affected-base", &base, "--affected-head", &head])
            .args(args),
    )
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
        Mode::WorkingTree {
            upstream,
            base_env,
            commit_check,
            all,
            force,
            no_local,
            extra_tasks,
            all_env,
            tasks,
        } => {
            let mut command = mise_run();
            command.env_remove(&base_env);
            if all {
                command.envs(all_env);
            } else {
                let head = commit("HEAD")?;
                let base = merge_base(&head, &upstream)?;
                if base != head {
                    let status = child_status(
                        clear_git_context(&mut Command::new(commit_check))
                            .arg(format!("{base}..{head}")),
                    )?;
                    if !status.success() {
                        return Ok(status);
                    }
                }
                command.env(base_env, &base).args([
                    "--affected",
                    "--affected-base",
                    &base,
                    "--affected-head",
                    &head,
                ]);
            }
            if force {
                command.arg("--force");
            }
            command.args(tasks);
            if !no_local {
                command.args([":::", &extra_tasks]);
            }
            child_status(&mut command)
        }
        Mode::PrePush { upstream, args } => pre_push(&upstream, &args),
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
