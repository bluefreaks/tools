mod workspace;

use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use workspace::{Workspace, relative_path};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Runner {
    Dart,
    Flutter,
}

#[derive(Parser)]
#[command(about = "Select or run affected tests in a Dart Pub workspace")]
struct Args {
    /// Directory that contains the root pubspec.yaml.
    #[arg(long, default_value = ".")]
    workspace: PathBuf,
    #[arg(long, value_enum)]
    runner: Runner,
    /// Git revision or range. With a single revision the range ends at HEAD.
    #[arg(long)]
    diff: Option<String>,
    /// Include staged, unstaged, and untracked paths when selecting by diff.
    #[arg(long, requires = "diff")]
    working_tree: bool,
    /// UTF-8 file listing repository-relative paths that affect every member.
    #[arg(long)]
    shared_paths: Option<PathBuf>,
    /// Execute the selected tests (default: print the selected members).
    #[arg(long)]
    execute: bool,
    /// Maximum test concurrency per SDK invocation.
    #[arg(long, requires = "execute")]
    jobs: Option<NonZeroUsize>,
    /// Flutter working directory, relative to the workspace.
    #[arg(long, default_value = ".")]
    flutter_from: PathBuf,
    /// Restrict execution to these workspace-relative test directories.
    #[arg(long, requires = "execute")]
    test_path: Vec<PathBuf>,
    /// A dependency with a native hook that cannot share a Dart invocation.
    #[arg(long)]
    serial_dependency: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Dart,
    SerialDart,
    Flutter,
}

fn git(dir: &Path, args: &[&str], paths: &[String]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(args)
        .args(paths)
        .output()
        .context("run git")?;
    ensure!(
        output.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

fn changed_files(args: &Args) -> Result<Option<Vec<PathBuf>>> {
    let shared_paths = match &args.shared_paths {
        Some(path) => fs::read_to_string(path)
            .with_context(|| format!("read {}", path.display()))?
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
            .map(|line| {
                let path = relative_path(Path::new(line))?;
                ensure!(!path.as_os_str().is_empty(), "empty shared path");
                Ok(path)
            })
            .collect::<Result<Vec<_>>>()?,
        None => vec![],
    };
    let Some(diff) = &args.diff else {
        return Ok(None);
    };
    let diff = diff.trim();
    ensure!(
        !diff.is_empty() && !diff.starts_with('-'),
        "invalid Git revision range {diff:?}"
    );
    let range = if diff.contains("..") {
        diff.to_owned()
    } else {
        format!("{diff}...HEAD")
    };
    let prefix = git(&args.workspace, &["rev-parse", "--show-prefix"], &[])?;
    let prefix = Path::new(std::str::from_utf8(&prefix)?.trim_end_matches('\n'));
    let mut pathspecs = vec!["--".to_owned(), ".".to_owned()];
    pathspecs.extend(
        shared_paths
            .iter()
            .map(|path| format!(":(top,literal){}", path.display())),
    );
    let mut changed = BTreeSet::new();
    let mut shared_change = false;
    let mut commands = vec![vec![
        "diff",
        "-z",
        "--name-only",
        "--no-relative",
        "--no-renames",
        "--end-of-options",
        &range,
    ]];
    if args.working_tree {
        commands.extend([
            vec![
                "diff",
                "-z",
                "--name-only",
                "--no-relative",
                "--no-renames",
                "HEAD",
            ],
            vec![
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--full-name",
            ],
        ]);
    }
    for command in commands {
        let bytes = git(&args.workspace, &command, &pathspecs)?;
        for file in bytes
            .split(|byte| *byte == 0)
            .filter(|file| !file.is_empty())
        {
            let file = Path::new(std::str::from_utf8(file).context("changed path is not UTF-8")?);
            if shared_paths.iter().any(|shared| file.starts_with(shared)) {
                shared_change = true;
            }
            if let Ok(workspace_file) = file.strip_prefix(prefix) {
                changed.insert(workspace_file.to_owned());
            }
        }
    }
    Ok((!shared_change).then(|| changed.into_iter().collect()))
}

fn select(args: &Args) -> Result<Vec<(Bucket, PathBuf)>> {
    let graph = Workspace::load(&args.workspace)?;
    let affected = changed_files(args)?.map(|files| graph.affected(&files));
    let native: Vec<_> = args.serial_dependency.iter().map(String::as_str).collect();
    let mut selected = Vec::new();
    for (name, package) in &graph.packages {
        if package.dir.as_os_str().is_empty()
            || affected
                .as_ref()
                .is_some_and(|names| !names.contains(name.as_str()))
        {
            continue;
        }
        let tests = args.workspace.join(&package.dir).join("test");
        match fs::metadata(&tests) {
            Ok(meta) => ensure!(
                meta.is_dir(),
                "{}: expected a test directory",
                tests.display()
            ),
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("read {}", tests.display())),
        }
        let bucket = if graph.depends_on(package, &["flutter", "flutter_test"]) {
            Bucket::Flutter
        } else if graph.depends_on(package, &native) {
            Bucket::SerialDart
        } else {
            Bucket::Dart
        };
        if (bucket == Bucket::Flutter) == (args.runner == Runner::Flutter) {
            selected.push((bucket, package.dir.clone()));
        }
    }
    selected.sort_by(|left, right| left.1.as_os_str().cmp(right.1.as_os_str()));
    Ok(selected)
}

fn print_selected(selected: &[(Bucket, PathBuf)]) -> Result<()> {
    let mut out = io::stdout().lock();
    for (bucket, dir) in selected {
        let dir = dir.to_str().context("selected path is not UTF-8")?;
        ensure!(
            !dir.contains(['\t', '\r', '\n']),
            "selected path contains a delimiter: {dir:?}"
        );
        let prefix = match bucket {
            Bucket::Dart => "dart\t",
            Bucket::SerialDart => "dart-native\t",
            Bucket::Flutter => "",
        };
        writeln!(out, "{prefix}{dir}")?;
    }
    Ok(())
}

fn status(command: &mut Command) -> Result<i32> {
    let status = command
        .status()
        .with_context(|| format!("execute {command:?}"))?;
    Ok(status.code().unwrap_or_else(|| signal_exit(status)))
}

#[cfg(unix)]
fn signal_exit(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    128 + status.signal().unwrap_or(0)
}

#[cfg(not(unix))]
fn signal_exit(_status: ExitStatus) -> i32 {
    1
}

fn run_selected(args: &Args, selected: &[(Bucket, PathBuf)]) -> Result<i32> {
    let jobs = args
        .jobs
        .map_or_else(
            || (std::thread::available_parallelism().map_or(4, NonZeroUsize::get) / 2).clamp(2, 6),
            NonZeroUsize::get,
        )
        .to_string();
    match args.runner {
        Runner::Dart => {
            ensure!(
                args.test_path.is_empty(),
                "--test-path requires the Flutter runner"
            );
            let regular: Vec<_> = selected
                .iter()
                .filter(|(bucket, _)| *bucket == Bucket::Dart)
                .map(|(_, dir)| dir.join("test"))
                .collect();
            if !regular.is_empty() {
                let code = status(
                    Command::new("dart")
                        .current_dir(&args.workspace)
                        .args(["test", "-j", &jobs])
                        .args(regular),
                )?;
                if code != 0 {
                    return Ok(code);
                }
            }
            for (_, dir) in selected
                .iter()
                .filter(|(bucket, _)| *bucket == Bucket::SerialDart)
            {
                let code = status(
                    Command::new("dart")
                        .current_dir(args.workspace.join(dir))
                        .args(["test", "-j", &jobs]),
                )?;
                if code != 0 {
                    return Ok(code);
                }
            }
            Ok(0)
        }
        Runner::Flutter => {
            let pkg_tests: Vec<_> = selected.iter().map(|(_, dir)| dir.join("test")).collect();
            let from = relative_path(&args.flutter_from)?;
            let paths = if args.test_path.is_empty() {
                pkg_tests
            } else {
                let mut paths = Vec::new();
                for path in &args.test_path {
                    let path = relative_path(path)?;
                    if pkg_tests.iter().any(|pkg| path.starts_with(pkg)) {
                        ensure!(
                            args.workspace.join(&path).is_dir(),
                            "missing test directory: {}",
                            path.display()
                        );
                        paths.push(path);
                    }
                }
                paths
            };
            if paths.is_empty() {
                return Ok(0);
            }
            let tests = paths
                .into_iter()
                .map(|path| match path.strip_prefix(&from) {
                    Ok(relative) => relative.to_owned(),
                    Err(_) => {
                        let parents: PathBuf = from.components().map(|_| "..").collect();
                        parents.join(path)
                    }
                });
            status(
                Command::new("flutter")
                    .current_dir(args.workspace.join(&from))
                    .args(["--no-version-check", "test", "--no-pub", "-j", &jobs])
                    .args(tests),
            )
        }
    }
}

fn run(args: Args) -> Result<i32> {
    let selected = select(&args)?;
    if args.execute {
        run_selected(&args, &selected)
    } else {
        print_selected(&selected)?;
        Ok(0)
    }
}

fn main() {
    match run(Args::parse()) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("pub-workspace-tests: {error:#}");
            std::process::exit(1);
        }
    }
}
