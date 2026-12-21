mod boundaries;

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Output},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::Deserialize;
use serde_json::Value;
use shared_cache::{Cache, MarkerLocation, cache_key};
use tempfile::{Builder, TempDir};

const LOCK: &str = ".terraform.lock.hcl";
const INIT: &[&str] = &[
    "init",
    "-backend=false",
    "-input=false",
    "-lockfile=readonly",
    "-no-color",
];

#[derive(Parser)]
#[command(
    version,
    about = "Validate Terraform roots using an isolated provider mirror"
)]
struct Args {
    /// Path to the shared provider mirror cache
    #[arg(long)]
    mirror: PathBuf,
    /// Maximum number of roots to process at once
    #[arg(long, default_value = "1")]
    jobs: std::num::NonZeroUsize,
    /// Maximum number of ready cache generations to retain
    #[arg(long, default_value_t = 3)]
    keep: usize,
    /// Optional JSON declaration of isolated root boundaries
    #[arg(long)]
    boundaries: Option<PathBuf>,
    /// Require Terraform test files under these roots
    #[arg(long)]
    require_tests: Vec<PathBuf>,
    /// Terraform root directories to check
    #[arg(required = true, num_args = 1..)]
    roots: Vec<PathBuf>,
}

#[derive(Debug)]
struct ChildFailure {
    operation: String,
    root: PathBuf,
    code: u8,
}

impl std::fmt::Display for ChildFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "terraform {} in {} exited {}",
            self.operation,
            self.root.display(),
            self.code
        )
    }
}

impl std::error::Error for ChildFailure {}

fn terraform(root: &Path, data: &Path, cli_config: Option<&Path>, args: &[&str]) -> Command {
    let mut command = Command::new("terraform");
    command
        .current_dir(root)
        .env_remove("TF_PLUGIN_CACHE_DIR")
        .env_remove("TF_CLI_CONFIG_FILE")
        .env("TF_DATA_DIR", data)
        .env("TF_IN_AUTOMATION", "true")
        .args(args);
    if let Some(config) = cli_config {
        command.env("TF_CLI_CONFIG_FILE", config);
    }
    command
}

fn run(command: &mut Command, root: &Path, operation: &str) -> Result<Output> {
    let output = command
        .output()
        .with_context(|| format!("could not run terraform {operation} in {}", root.display()))?;
    io::stderr().write_all(&output.stderr)?;
    if !output.status.success() {
        io::stderr().write_all(&output.stdout)?;
        return Err(ChildFailure {
            operation: operation.to_owned(),
            root: root.to_owned(),
            code: output
                .status
                .code()
                .and_then(|code| code.try_into().ok())
                .unwrap_or(1),
        }
        .into());
    }
    Ok(output)
}

fn init(command: &mut Command, root: &Path) -> Result<()> {
    let output = run(command, root, "init")?;
    io::stdout().write_all(&output.stdout)?;
    ensure!(
        !has_text_warning(&output.stdout) && !has_text_warning(&output.stderr),
        "Terraform init produced a warning in {}",
        root.display()
    );
    Ok(())
}

fn has_text_warning(output: &[u8]) -> bool {
    String::from_utf8_lossy(output)
        .lines()
        .any(|line| line.trim_start().starts_with("Warning:"))
}

#[derive(Deserialize)]
struct Validation {
    format_version: String,
    valid: bool,
    warning_count: u64,
    error_count: u64,
    diagnostics: Vec<Value>,
}

fn validate(output: &Output, root: &Path) -> Result<()> {
    let result: Validation =
        serde_json::from_slice(&output.stdout).context("invalid terraform validate JSON")?;
    for diagnostic in result.diagnostics {
        eprintln!("{diagnostic}");
    }
    ensure!(
        result.format_version.starts_with("1.")
            && result.valid
            && result.warning_count == 0
            && result.error_count == 0
            && !has_text_warning(&output.stderr),
        "Terraform validation failed or produced warnings in {}",
        root.display()
    );
    println!("Terraform validated {}", root.display());
    Ok(())
}

#[derive(Deserialize)]
struct TestEvent {
    #[serde(rename = "@level")]
    level: String,
    #[serde(rename = "@message")]
    message: String,
    #[serde(rename = "type")]
    kind: String,
    diagnostic: Option<Value>,
    test_summary: Option<TestSummary>,
}

#[derive(Deserialize)]
struct TestSummary {
    status: String,
    passed: u64,
    failed: u64,
    errored: u64,
    skipped: u64,
}

fn validate_test(output: &Output, root: &Path) -> Result<()> {
    let stdout = std::str::from_utf8(&output.stdout)?;
    let mut failed = false;
    let mut summary = false;
    for line in stdout.lines() {
        let event: TestEvent = serde_json::from_str(line).context("invalid terraform test JSON")?;
        println!("{}", event.message);
        if let Some(diagnostic) = event.diagnostic {
            eprintln!("{diagnostic}");
        }
        failed |= matches!(event.level.as_str(), "warn" | "error");
        if event.kind == "test_summary" {
            let outcome = event
                .test_summary
                .context("missing Terraform test summary")?;
            summary = outcome.status == "pass"
                && outcome.passed > 0
                && outcome.failed == 0
                && outcome.errored == 0
                && outcome.skipped == 0;
        }
    }
    ensure!(
        summary && !failed && !has_text_warning(&output.stderr),
        "Terraform test failed or produced warnings in {}",
        root.display()
    );
    Ok(())
}

fn has_tests(root: &Path) -> Result<bool> {
    let tests = root.join("tests");
    let files = match tests.read_dir() {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot list {}", tests.display()));
        }
    };
    for file in files {
        let name = file?.file_name();
        if name
            .to_str()
            .is_some_and(|name| name.ends_with(".tftest.hcl"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn check(root: &Path, needs_tests: bool, cache: &Cache) -> Result<()> {
    let scratch = TempDir::new()?;
    let key = cache_key(root, &[LOCK], false)?;
    let lease = cache.lease(&key, Duration::from_secs(300), |stage, lock| {
        let mut last_error = None;
        for _ in 0..2 {
            let attempt = Builder::new().prefix("init-").tempdir_in(stage)?;
            let data = attempt.path().join("data");
            let mut command = terraform(root, &data, None, INIT);
            lock.protect(&mut command)?;
            match init(&mut command, root) {
                Ok(()) => {
                    let providers = data.join("providers");
                    ensure!(
                        providers.is_dir(),
                        "Terraform init produced no providers directory in {}",
                        root.display()
                    );
                    fs::rename(providers, stage.join("entry"))?;
                    return Ok(());
                }
                Err(error) if error.is::<ChildFailure>() => last_error = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last_error.context("Terraform mirror initialization did not run")?)
    })?;

    let mirror_path = lease.path().to_str().context("mirror path is not UTF-8")?;
    let mirror_path =
        serde_json::to_string(&mirror_path.replace("${", "$${").replace("%{", "%%{"))?;
    let config = scratch.path().join("mirror.tfrc");
    fs::write(
        &config,
        format!(
            "provider_installation {{\n  filesystem_mirror {{\n    path = {mirror_path}\n  }}\n}}\n"
        ),
    )?;

    let data = scratch.path().join("data");
    let mut command = terraform(root, &data, Some(&config), INIT);
    lease.protect(&mut command)?;
    init(&mut command, root)?;

    let mut command = terraform(root, &data, Some(&config), &["validate", "-json"]);
    lease.protect(&mut command)?;
    validate(&run(&mut command, root, "validate")?, root)?;

    if needs_tests {
        let mut command = terraform(root, &data, Some(&config), &["test", "-json"]);
        lease.protect(&mut command)?;
        validate_test(&run(&mut command, root, "test")?, root)?;
    }
    Ok(())
}

fn check_all(args: Args) -> Result<()> {
    let required: Vec<_> = args
        .require_tests
        .iter()
        .map(fs::canonicalize)
        .collect::<io::Result<_>>()?;
    let mut roots = Vec::with_capacity(args.roots.len());
    for root in args.roots {
        let root = fs::canonicalize(&root)
            .with_context(|| format!("Terraform root {}", root.display()))?;
        ensure!(
            !roots.iter().any(|(prior, _)| prior == &root),
            "duplicate Terraform root {}",
            root.display()
        );
        let tests = has_tests(&root)?;
        ensure!(
            !required.contains(&root) || tests,
            "missing Terraform tests under {}",
            root.display()
        );
        roots.push((root, tests));
    }
    for root in &required {
        ensure!(
            roots.iter().any(|(path, _)| path == root),
            "required test root {} was not selected",
            root.display()
        );
    }

    if let Some(file) = args.boundaries {
        boundaries::check(&file, &roots)?;
    }

    fs::create_dir_all(&args.mirror)?;
    let cache = Cache::new(fs::canonicalize(args.mirror)?, MarkerLocation::Sibling);
    let cursor = AtomicUsize::new(0);
    let results = thread::scope(|scope| {
        let workers: Vec<_> = (0..args.jobs.get().min(roots.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut results = Vec::new();
                    while let Some((root, tests)) =
                        roots.get(cursor.fetch_add(1, Ordering::Relaxed))
                    {
                        results.push((root, check(root, *tests, &cache)));
                    }
                    results
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("terraform worker panicked"))
            .collect::<Vec<_>>()
    });
    for (root, result) in results {
        result.with_context(|| format!("Terraform verification of {}", root.display()))?;
    }
    cache.prune(args.keep)?;
    Ok(())
}

fn main() -> ExitCode {
    match check_all(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(
                error
                    .downcast_ref::<ChildFailure>()
                    .map_or(1, |err| err.code),
            )
        }
    }
}
