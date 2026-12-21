use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Mutex;
use std::thread;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use regex::Regex;
use serde::Deserialize;

#[derive(Parser)]
#[command(about = "Run a linter over ordered, caller-defined affected scopes")]
struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    all: bool,
    #[arg(long)]
    base: Option<String>,
    #[arg(long, default_value = "HEAD")]
    head: String,
    #[arg(long)]
    include_worktree: bool,
    #[arg(long)]
    ci: bool,
    #[arg(long)]
    jobs: Option<String>,
    #[arg(long)]
    jobs_per_cpus: usize,
    #[arg(long)]
    min_jobs: usize,
    #[arg(long)]
    max_jobs: usize,
    #[arg(long)]
    ci_jobs: usize,
    #[arg(long)]
    threads: Option<String>,
    #[arg(long)]
    default_threads: usize,
    #[arg(last = true, required = true, num_args = 1..)]
    command: Vec<OsString>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    full_run_pattern: String,
    fallback_pattern: String,
    scopes: Vec<Scope>,
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    name: String,
    directory: String,
    #[serde(default)]
    exclude_other_scopes: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    pattern: String,
    scopes: Vec<String>,
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<bool> {
    ensure!(
        args.jobs_per_cpus > 0
            && args.min_jobs > 0
            && args.max_jobs >= args.min_jobs
            && args.ci_jobs > 0
            && args.default_threads > 0,
        "invalid concurrency limits"
    );
    let config: Config = toml::from_str(
        &fs::read_to_string(&args.config)
            .with_context(|| format!("read {}", args.config.display()))?,
    )
    .with_context(|| format!("parse {}", args.config.display()))?;
    let names: HashSet<_> = config
        .scopes
        .iter()
        .map(|scope| scope.name.as_str())
        .collect();
    ensure!(
        !names.is_empty() && names.len() == config.scopes.len(),
        "scope names must be present and unique"
    );
    let mut rules = Vec::new();
    for rule in &config.rules {
        ensure!(
            !rule.scopes.is_empty() && rule.scopes.iter().all(|name| names.contains(name.as_str())),
            "rule {} references an unknown or empty scope list",
            rule.pattern
        );
        rules.push((Regex::new(&rule.pattern)?, &rule.scopes));
    }
    let full = Regex::new(&config.full_run_pattern)?;
    let fallback = Regex::new(&config.fallback_pattern)?;
    let mut affected = HashSet::new();
    let base = args.base.as_deref().unwrap_or_default();
    if args.all || base.bytes().all(|byte| byte == b'0') {
        affected.clone_from(&names);
    } else {
        let changed = changed_files(base, &args.head, args.include_worktree)?;
        if changed.is_empty() {
            affected.clone_from(&names);
        }
        for raw in changed {
            let raw = raw.replace('\\', "/");
            let file = raw.strip_prefix("./").unwrap_or(&raw);
            if full.is_match(file) {
                affected.clone_from(&names);
                break;
            }
            if let Some((_, scopes)) = rules.iter().find(|(rule, _)| rule.is_match(file)) {
                affected.extend(scopes.iter().map(String::as_str));
            } else if fallback.is_match(file) {
                affected.clone_from(&names);
                break;
            }
        }
    }
    let scopes: Vec<_> = config
        .scopes
        .iter()
        .filter(|scope| affected.contains(scope.name.as_str()))
        .collect();
    if scopes.is_empty() {
        println!("scoped-lint: no affected scopes.");
        return Ok(true);
    }
    let jobs = positive_number(args.jobs.as_deref()).unwrap_or_else(|| {
        if args.ci {
            args.ci_jobs
        } else {
            let cpus = thread::available_parallelism().map_or(1, |value| value.get());
            scopes
                .len()
                .min((cpus / args.jobs_per_cpus).clamp(args.min_jobs, args.max_jobs))
        }
    });
    let threads = positive_number(args.threads.as_deref()).unwrap_or(args.default_threads);
    let labels: Vec<_> = scopes.iter().map(|scope| scope.name.as_str()).collect();
    println!(
        "scoped-lint: running {} scope(s) [{}] (parallel={jobs}, threads={threads})",
        scopes.len(),
        labels.join(", ")
    );
    let workers = jobs.min(scopes.len());
    let remaining = Mutex::new(scopes.into_iter());
    Ok(thread::scope(|group| {
        let mut pending = Vec::new();
        for _ in 0..workers {
            pending.push(group.spawn(|| {
                let mut all_passed = true;
                loop {
                    let scope = remaining.lock().expect("scope queue poisoned").next();
                    let Some(scope) = scope else {
                        return all_passed;
                    };
                    let mut command = Command::new(&args.command[0]);
                    command
                        .args(&args.command[1..])
                        .arg(format!("--threads={threads}"))
                        .arg(&scope.directory);
                    if scope.exclude_other_scopes {
                        command.args(
                            config
                                .scopes
                                .iter()
                                .filter(|other| other.name != scope.name)
                                .map(|other| format!("--ignore-pattern=/{}/", other.directory)),
                        );
                    }
                    match command.status() {
                        Ok(status) => all_passed &= status.success(),
                        Err(error) => {
                            all_passed = false;
                            eprintln!(
                                "{}: failed to start {}: {error}",
                                scope.name,
                                Path::new(&args.command[0]).display()
                            );
                        }
                    }
                }
            }));
        }
        pending.into_iter().fold(true, |passed, worker| {
            passed & worker.join().expect("linter worker panicked")
        })
    }))
}

fn positive_number(value: Option<&str>) -> Option<usize> {
    let value = value?.trim();
    for (prefixes, radix) in [(["0x", "0X"], 16), (["0o", "0O"], 8), (["0b", "0B"], 2)] {
        if let Some(number) = prefixes
            .iter()
            .find_map(|prefix| value.strip_prefix(prefix))
        {
            return usize::from_str_radix(number, radix)
                .ok()
                .filter(|value| *value > 0);
        }
    }
    let number: f64 = value.parse().ok()?;
    (number.is_finite() && number.fract() == 0.0 && number > 0.0).then_some(number as usize)
}

fn changed_files(base: &str, head: &str, include_worktree: bool) -> Result<HashSet<String>> {
    let diff = ["diff", "--name-only", "-z", "--no-renames"];
    let range = format!("{base}...{head}");
    let mut files = git_paths(&[&diff[..], &["--end-of-options", &range]].concat())?;
    if include_worktree {
        files.extend(git_paths(&[&diff[..], &["HEAD"]].concat())?);
        files.extend(git_paths(&[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
        ])?);
    }
    Ok(files)
}

fn git_paths(args: &[&str]) -> Result<HashSet<String>> {
    let output = Command::new("git")
        .args(args)
        .output()
        .context("start git")?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}
