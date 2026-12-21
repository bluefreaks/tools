use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use tempfile::{Builder, NamedTempFile, TempDir};

#[derive(Parser)]
#[command(about = "Capture a JSON fixture by running a probe against a Git revision")]
struct Args {
    /// Local Git repository
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// JSON recipe
    #[arg(long)]
    recipe: PathBuf,
    /// Fixture destination
    #[arg(long)]
    out: PathBuf,
    /// Reuse this worktree at the specified Git revision
    #[arg(long)]
    worktree: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    revision: String,
    metadata: Map<String, Value>,
    #[serde(default)]
    setup: Vec<Setup>,
    probe: Probe,
    captures: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    cwd: PathBuf,
    command: Vec<String>,
    #[serde(default)]
    skip_if_file: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    cwd: PathBuf,
    stage_parent: PathBuf,
    command: Vec<String>,
    entry: PathBuf,
    files: Vec<ProbeFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeFile {
    source: PathBuf,
    name: PathBuf,
}

fn checked(cmd: &mut Command) -> Result<()> {
    let status = cmd.status().with_context(|| format!("start {cmd:?}"))?;
    ensure!(status.success(), "{cmd:?} failed ({status})");
    Ok(())
}

fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR");
    cmd
}

fn git_read(dir: &Path, args: &[&str]) -> Result<String> {
    let output = git(dir)
        .args(args)
        .output()
        .with_context(|| format!("start git {args:?}"))?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    let value = String::from_utf8(output.stdout)?;
    Ok(value.trim_end_matches('\n').to_owned())
}

struct OwnedCheckout<'a> {
    repo: &'a Path,
    path: PathBuf,
    removed: bool,
    _temp: TempDir,
}

impl<'a> OwnedCheckout<'a> {
    fn create(repo: &'a Path, commit: &str) -> Result<Self> {
        let temp = Builder::new().prefix("git-replay-").tempdir()?;
        let path = temp.path().join("worktree");
        checked(
            git(repo)
                .args(["worktree", "add", "--detach"])
                .arg(&path)
                .arg(commit),
        )?;
        Ok(Self {
            repo,
            path,
            removed: false,
            _temp: temp,
        })
    }

    fn close(&mut self) -> Result<()> {
        checked(
            git(self.repo)
                .args(["worktree", "remove", "--force"])
                .arg(&self.path),
        )?;
        self.removed = true;
        Ok(())
    }
}

impl Drop for OwnedCheckout<'_> {
    fn drop(&mut self) {
        if !self.removed
            && let Err(error) = self.close()
        {
            eprintln!("Error removing checkout {}: {error:#}", self.path.display());
        }
    }
}

fn existing_checkout(path: &Path, commit: &str) -> Result<(PathBuf, File)> {
    let path = path
        .canonicalize()
        .with_context(|| format!("open worktree {}", path.display()))?;
    let root = PathBuf::from(git_read(&path, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    ensure!(
        root == path,
        "expected a worktree root at {}",
        path.display()
    );
    let git_dir = PathBuf::from(git_read(&path, &["rev-parse", "--absolute-git-dir"])?);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(git_dir.join("git-replay-fixture.lock"))?;
    lock.lock().context("lock reused worktree")?;
    let head = git_read(&path, &["rev-parse", "HEAD"])?;
    ensure!(
        head == commit,
        "worktree {} is at {head}, expected {commit}",
        path.display()
    );
    Ok((path, lock))
}

fn joined(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|part| matches!(part, Component::CurDir | Component::Normal(_))),
        "expected a relative path without parent components: {}",
        relative.display()
    );
    Ok(root.join(relative))
}

fn directory(root: &Path, relative: &Path) -> Result<PathBuf> {
    let path = joined(root, relative)?;
    let canonical = path
        .canonicalize()
        .with_context(|| format!("open {}", path.display()))?;
    ensure!(
        canonical.starts_with(root) && canonical.is_dir(),
        "expected a directory inside {}: {}",
        root.display(),
        path.display()
    );
    Ok(canonical)
}

fn command(cwd: &Path, tokens: &[String]) -> Result<Command> {
    let (program, args) = tokens.split_first().context("command is empty")?;
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR");
    Ok(cmd)
}

fn probe_sources(recipe_dir: &Path, probe: &Probe) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut names = BTreeSet::new();
    let mut sources = Vec::new();
    for file in &probe.files {
        ensure!(
            matches!(file.name.components().next(), Some(Component::Normal(_)))
                && file.name.components().count() == 1,
            "expected a file name: {}",
            file.name.display()
        );
        ensure!(
            names.insert(&file.name),
            "duplicate probe file: {}",
            file.name.display()
        );
        let source = recipe_dir.join(&file.source);
        ensure!(
            source.is_file(),
            "missing probe source file: {}",
            source.display()
        );
        sources.push((source, file.name.clone()));
    }
    ensure!(
        names.contains(&probe.entry),
        "probe entry is absent from files: {}",
        probe.entry.display()
    );
    Ok(sources)
}

fn run_probe(
    checkout: &Path,
    sources: Vec<(PathBuf, PathBuf)>,
    recipe: &Recipe,
) -> Result<Map<String, Value>> {
    for setup in &recipe.setup {
        let cwd = directory(checkout, &setup.cwd)?;
        if let Some(skip) = &setup.skip_if_file
            && joined(&cwd, skip)?.is_file()
        {
            continue;
        }
        checked(&mut command(&cwd, &setup.command)?)?;
    }

    let cwd = directory(checkout, &recipe.probe.cwd)?;
    let parent = directory(&cwd, &recipe.probe.stage_parent)?;
    let stage = Builder::new().prefix("replay-probe-").tempdir_in(parent)?;
    for (source, name) in sources {
        fs::copy(&source, stage.path().join(name))
            .with_context(|| format!("stage probe source {}", source.display()))?;
    }

    let captures = Builder::new().prefix("replay-captures-").tempdir()?;
    let mut cmd = command(&cwd, &recipe.probe.command)?;
    cmd.arg(stage.path().join(&recipe.probe.entry).strip_prefix(&cwd)?);
    let mut files = Vec::new();
    for (index, (key, env_var)) in recipe.captures.iter().enumerate() {
        let path = captures.path().join(format!("{index}.json"));
        cmd.env(env_var, &path);
        files.push((key, path));
    }
    checked(&mut cmd)?;

    let mut fields = Map::new();
    for (key, path) in files {
        let value = serde_json::from_reader::<_, Map<String, Value>>(
            File::open(&path).with_context(|| format!("read capture {key:?}"))?,
        )
        .with_context(|| format!("capture {key:?} must contain one JSON object"))?;
        fields.insert(key.clone(), Value::Object(value));
    }
    stage.close().context("remove staged probe")?;
    captures.close().context("remove temporary captures")?;
    Ok(fields)
}

fn validate_captures(recipe: &Recipe) -> Result<()> {
    ensure!(
        !recipe.captures.is_empty(),
        "specify at least one capture field"
    );
    ensure!(
        !recipe.metadata.contains_key("commit"),
        "metadata cannot set the commit field"
    );
    let mut vars = BTreeSet::new();
    for (key, env_var) in &recipe.captures {
        ensure!(
            !key.is_empty() && key != "commit" && !recipe.metadata.contains_key(key),
            "invalid or duplicate capture field: {key:?}"
        );
        ensure!(
            !env_var.is_empty()
                && env_var
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                && vars.insert(env_var),
            "invalid or duplicate capture environment variable: {env_var:?}"
        );
    }
    Ok(())
}

fn write_fixture(out: &Path, fixture: &Map<String, Value>) -> Result<()> {
    let parent = out
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let mut temp = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(temp.as_file_mut(), fixture)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(out)
        .with_context(|| format!("write fixture {}", out.display()))?;
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    let recipe_path = args
        .recipe
        .canonicalize()
        .with_context(|| format!("open recipe {}", args.recipe.display()))?;
    let recipe_dir = recipe_path.parent().context("expected a recipe file")?;
    let recipe: Recipe = serde_json::from_reader(File::open(&recipe_path)?)
        .with_context(|| format!("parse recipe {}", recipe_path.display()))?;
    validate_captures(&recipe)?;
    let sources = probe_sources(recipe_dir, &recipe.probe)?;
    let revspec = format!("{}^{{commit}}", recipe.revision);
    let commit = git_read(
        &args.repo,
        &["rev-parse", "--verify", "--end-of-options", &revspec],
    )?;
    let mut captured = if let Some(path) = args.worktree {
        let (checkout, _lock) = existing_checkout(&path, &commit)?;
        run_probe(&checkout, sources, &recipe)?
    } else {
        let mut checkout = OwnedCheckout::create(&args.repo, &commit)?;
        let fields = run_probe(&checkout.path, sources, &recipe)?;
        checkout.close()?;
        fields
    };
    captured.extend(recipe.metadata);
    captured.insert("commit".to_owned(), Value::String(commit.clone()));
    write_fixture(&args.out, &captured)?;
    println!(
        "Wrote {} ({}, {commit})",
        args.out.display(),
        recipe.revision
    );
    Ok(())
}
