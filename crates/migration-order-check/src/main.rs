use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    process::{Command, ExitCode},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use rustix::process::{Pid, Signal, kill_process};

#[derive(Parser)]
#[command(about = "Check Git migration ordering and verify replacements of obsolete prefixes")]
struct Args {
    #[arg(long, default_value = ".")]
    repository: PathBuf,
    #[arg(long)]
    directory: PathBuf,
    #[arg(long, conflicts_with_all = ["working_tree", "head"])]
    staged: bool,
    #[arg(long, conflicts_with = "head")]
    working_tree: bool,
    #[arg(long, requires = "baseline_source_prefix")]
    baseline_proof: Option<PathBuf>,
    #[arg(long, requires = "baseline_proof")]
    baseline_source_prefix: Option<String>,
    #[arg(long, default_value_t = 180)]
    baseline_timeout_seconds: u64,
    base: String,
    head: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Migration {
    path: String,
    id: Option<u64>,
    blob: String,
}

impl Migration {
    fn new(path: String, blob: String) -> Self {
        let id = path
            .strip_suffix(".sql")
            .and_then(|name| name.split_once('_'))
            .filter(|(number, name)| {
                !number.is_empty()
                    && number.bytes().all(|byte| byte.is_ascii_digit())
                    && !name.is_empty()
                    && !name.contains('/')
            })
            .and_then(|(number, _)| number.parse::<u64>().ok())
            .filter(|id| *id < (1_u64 << 53));
        Self { path, id, blob }
    }
}

struct Repository<'a> {
    path: &'a Path,
    directory: &'a Path,
}

impl Repository<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(self.path)
            .args(["--no-replace-objects", "--literal-pathspecs"]);
        command
    }

    fn read(command: &mut Command) -> Result<String> {
        let output = command.output().context("Running Git")?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
        String::from_utf8(output.stdout).context("Git output is not UTF-8")
    }

    fn resolve(&self, reference: &str) -> Result<String> {
        Ok(Self::read(self.command().args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ]))?
        .trim_end()
        .to_owned())
    }

    fn catalog(&self, commit: Option<&str>) -> Result<Vec<Migration>> {
        let mut command = self.command();
        if let Some(commit) = commit {
            command.args(["ls-tree", "-r", "-z", "--full-tree", commit, "--"]);
        } else {
            command.args(["ls-files", "--stage", "--full-name", "-z", "--"]);
        }
        let output = Self::read(command.arg(self.directory))?;
        let mut files = Vec::new();
        for record in output.split_terminator('\0') {
            let (header, path) = record.split_once('\t').context("Malformed Git entry")?;
            if !path.ends_with(".sql") {
                continue;
            }
            let path = Path::new(path)
                .strip_prefix(self.directory)?
                .to_str()
                .context("SQL path is not UTF-8")?
                .to_owned();
            let fields: Vec<_> = header.split(' ').collect();
            let blob = match (commit, fields.as_slice()) {
                (Some(_), [_, "blob", blob]) => *blob,
                (Some(_), [_, "commit", _]) => continue,
                (None, [_, blob, "0"]) => *blob,
                (None, [_, _, _]) => bail!("{path} has unresolved index stages"),
                _ => bail!("Malformed Git entry for {path}"),
            };
            files.push(Migration::new(path, blob.to_owned()));
        }
        Ok(files)
    }

    fn working_tree(&self) -> Result<Vec<Migration>> {
        let directory = self.path.join(self.directory);
        let mut paths = Vec::new();
        if directory.try_exists()? {
            sql_files(&directory, &mut paths)?;
        }
        paths.sort_unstable();
        let mut files = Vec::with_capacity(paths.len());
        for chunk in paths.chunks(128) {
            let output = Self::read(
                self.command()
                    .args(["hash-object", "--no-filters", "--"])
                    .args(chunk),
            )?;
            let ids: Vec<_> = output.lines().collect();
            ensure!(ids.len() == chunk.len(), "Incomplete Git blob identities");
            for (path, blob) in chunk.iter().zip(ids) {
                let name = path
                    .strip_prefix(&directory)?
                    .to_str()
                    .context("SQL path is not UTF-8")?;
                files.push(Migration::new(name.to_owned(), blob.to_owned()));
            }
        }
        Ok(files)
    }

    fn renumbered<'a>(
        &self,
        base_commit: Option<&str>,
        base: &'a [Migration],
        head: &[Migration],
    ) -> Result<BTreeSet<&'a str>> {
        let mut groups: BTreeMap<u64, Vec<&Migration>> = BTreeMap::new();
        for migration in base {
            if let Some(id) = migration.id {
                groups.entry(id).or_default().push(migration);
            }
        }
        let mut renumbered = BTreeSet::new();
        let base_paths = paths(base);
        let head_paths = paths(head);
        let Some(base_commit) = base_commit else {
            return Ok(renumbered);
        };
        for (id, group) in groups.into_iter().filter(|(_, group)| group.len() > 1) {
            let revisions = Self::read(
                self.command()
                    .args(["log", "--first-parent", "--format=%H", base_commit, "--"])
                    .args(
                        group
                            .iter()
                            .map(|migration| self.directory.join(&migration.path)),
                    ),
            )?;
            let mut incumbent = None;
            for revision in revisions.lines() {
                let files = self.catalog(Some(revision))?;
                let matching: Vec<_> = files
                    .into_iter()
                    .filter(|file| file.id == Some(id))
                    .collect();
                if matching.len() <= 1 {
                    incumbent = matching.into_iter().next();
                    break;
                }
            }
            let Some(incumbent) = incumbent.filter(|file| group.contains(&file)) else {
                continue;
            };
            for file in group {
                if *file == incumbent || head_paths.contains_key(file.path.as_str()) {
                    continue;
                }
                let candidates = head
                    .iter()
                    .filter(|candidate| !base_paths.contains_key(candidate.path.as_str()))
                    .filter(|candidate| {
                        candidate.blob == file.blob && suffix(&candidate.path) == suffix(&file.path)
                    });
                if candidates.count() == 1 {
                    renumbered.insert(file.path.as_str());
                }
            }
        }
        Ok(renumbered)
    }
}

fn sql_files(directory: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    for entry in
        fs::read_dir(directory).with_context(|| format!("Reading {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            sql_files(&path, paths)?;
        } else if path.extension().is_some_and(|suffix| suffix == "sql") {
            paths.push(path);
        }
    }
    Ok(())
}

fn suffix(path: &str) -> Option<&str> {
    path.split_once('_').map(|(_, rest)| rest)
}

fn paths(files: &[Migration]) -> BTreeMap<&str, &str> {
    files
        .iter()
        .map(|file| (file.path.as_str(), file.blob.as_str()))
        .collect()
}

fn violations(base: &[Migration], head: &[Migration], minimum_id: u64) -> Vec<String> {
    let base_paths = paths(base);
    let head_paths = paths(head);
    let mut errors = Vec::new();
    for file in base {
        match head_paths.get(file.path.as_str()) {
            Some(blob) if *blob == file.blob => {}
            Some(_) => errors.push(format!("{} was edited", file.path)),
            None => errors.push(format!("{} was removed", file.path)),
        }
    }
    let newest = base
        .iter()
        .filter_map(|file| file.id)
        .max()
        .unwrap_or(0)
        .max(minimum_id);
    let mut seen = BTreeMap::new();
    for file in head {
        let Some(id) = file.id else {
            errors.push(format!("{} lacks numeric id", file.path));
            continue;
        };
        if !base_paths.contains_key(file.path.as_str()) && id <= newest {
            errors.push(format!("{} ({id}) <= base ({newest})", file.path));
        }
        if let Some(previous) = seen.get(&id) {
            errors.push(format!("{previous} and {} share id {id}", file.path));
        } else {
            seen.insert(id, &file.path);
        }
    }
    errors
}

struct Replacement<'a> {
    baseline: &'a Migration,
    boundary: u64,
}

fn replacement<'a>(base: &[Migration], head: &'a [Migration]) -> Option<Replacement<'a>> {
    let first = head.iter().min_by_key(|file| file.id.unwrap_or(0))?;
    let boundary = first.id?;
    let prior = base
        .iter()
        .filter(|file| file.id.unwrap_or(0) <= boundary)
        .count();
    let new = head
        .iter()
        .filter(|file| file.id.unwrap_or(0) <= boundary)
        .count();
    (suffix(&first.path) == Some("baseline.sql")
        && !base.iter().any(|file| file.path == first.path)
        && base.iter().any(|file| file.id == Some(boundary))
        && prior >= 2
        && new == 1)
        .then_some(Replacement {
            baseline: first,
            boundary,
        })
}

fn verify_replacement(
    repository: &Repository,
    base: &[Migration],
    base_commit: &str,
    replacement: Replacement,
    args: &Args,
) -> Result<()> {
    let file = replacement.baseline;
    let source = if args.working_tree {
        fs::read_to_string(repository.path.join(repository.directory).join(&file.path))?
    } else {
        Repository::read(repository.command().args(["cat-file", "blob", &file.blob]))?
    };
    let (Some(program), Some(prefix)) = (&args.baseline_proof, &args.baseline_source_prefix) else {
        bail!("{} requires a historical baseline verifier", file.path);
    };
    let historical = source
        .split_once('\n')
        .and_then(|(line, _)| line.strip_prefix(prefix))
        .filter(|commit| {
            commit.len() == base_commit.len()
                && commit
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        .with_context(|| format!("{} missing historical source in {}", file.path, args.base))?;
    ensure!(
        repository
            .command()
            .args(["merge-base", "--is-ancestor", historical, base_commit])
            .status()?
            .success(),
        "{} missing historical source in {}",
        file.path,
        args.base
    );
    let archived = repository.catalog(Some(historical))?;
    let before_boundary =
        |migration: &&Migration| migration.id.unwrap_or(0) <= replacement.boundary;
    let actual: Vec<_> = archived.iter().filter(before_boundary).collect();
    let expected: Vec<_> = base.iter().filter(before_boundary).collect();
    ensure!(
        actual == expected,
        "{} prefix mismatch with {}",
        file.path,
        args.base
    );

    let temporary = tempfile::tempdir()?;
    let candidate = temporary.path().join(&file.path);
    fs::write(&candidate, source.as_bytes())?;
    let mut child = Command::new(program)
        .current_dir(repository.path)
        .arg(historical)
        .arg("--verify")
        .arg(candidate)
        .spawn()
        .with_context(|| format!("Running {}", program.display()))?;
    let started = Instant::now();
    let timeout = Duration::from_secs(args.baseline_timeout_seconds);
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "Baseline verifier failed with {status}");
            break;
        }
        if started.elapsed() >= timeout {
            let _ = kill_process(Pid::from_child(&child), Signal::TERM);
            let grace = Instant::now() + Duration::from_secs(10);
            while child.try_wait()?.is_none() {
                if Instant::now() >= grace {
                    let _ = child.kill();
                    child.wait()?;
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            bail!("Baseline verifier timed out after {}s", timeout.as_secs());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn run(args: Args) -> Result<()> {
    ensure!(
        !args.directory.as_os_str().is_empty()
            && args
                .directory
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "--directory must be a path relative to the repository root"
    );
    let path = fs::canonicalize(&args.repository)?;
    let repository = Repository {
        path: &path,
        directory: &args.directory,
    };
    let root = Repository::read(repository.command().args(["rev-parse", "--show-prefix"]))?;
    ensure!(
        root.trim_end().is_empty(),
        "--repository must be the Git repository root"
    );

    let base_commit = if !args.base.is_empty() && args.base.bytes().all(|byte| byte == b'0') {
        None
    } else {
        Some(repository.resolve(&args.base)?)
    };
    let base = base_commit
        .as_deref()
        .map(|commit| repository.catalog(Some(commit)))
        .transpose()?
        .unwrap_or_default();
    let (head, label) = if args.staged {
        (repository.catalog(None)?, "staging")
    } else if args.working_tree {
        (repository.working_tree()?, "working tree")
    } else {
        let label = args.head.as_deref().unwrap_or("HEAD");
        (
            repository.catalog(Some(&repository.resolve(label)?))?,
            label,
        )
    };
    let result = replacement(&base, &head).filter(|_| base_commit.is_some());
    let errors = if let Some(result) = &result {
        let suffix = base
            .iter()
            .filter(|file| file.id.unwrap_or(0) > result.boundary)
            .cloned()
            .collect::<Vec<_>>();
        let remaining = head
            .iter()
            .filter(|file| *file != result.baseline)
            .cloned()
            .collect::<Vec<_>>();
        violations(&suffix, &remaining, result.boundary)
    } else {
        let renumbered = repository.renumbered(base_commit.as_deref(), &base, &head)?;
        let unchanged = base
            .iter()
            .filter(|file| !renumbered.contains(file.path.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        violations(&unchanged, &head, 0)
    };
    if !errors.is_empty() {
        bail!(
            "{}\nKeep migrations on {} unchanged.",
            errors.join("\n"),
            args.base
        );
    }
    if let (Some(result), Some(commit)) = (result, base_commit) {
        let path = &result.baseline.path;
        verify_replacement(&repository, &base, &commit, result, &args)?;
        println!("Migrations in {label} replace prefix through {path}");
    } else {
        println!("Migrations in {label} ok against {}", args.base);
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
