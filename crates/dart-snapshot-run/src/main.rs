use std::{
    ffi::OsString,
    fs, io,
    os::unix::process::{CommandExt, ExitStatusExt},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use sha2::{Digest, Sha256};
use tempfile::Builder;
use walkdir::WalkDir;

#[derive(Parser)]
#[command(about = "Run a Dart tool using a content-addressed AOT snapshot")]
struct Args {
    /// Explicit Dart SDK directory containing bin/dart and revision.
    #[arg(long)]
    sdk: PathBuf,
    /// Dart entrypoint, relative to the current directory.
    #[arg(long)]
    entrypoint: PathBuf,
    /// Package configuration to use when compiling or running Dart source.
    #[arg(long)]
    packages: PathBuf,
    /// Directory in which completed snapshots are retained.
    #[arg(long)]
    cache: PathBuf,
    /// Identifier used for the snapshot filename.
    #[arg(long)]
    name: String,
    /// Directory of .dart sources included in the key, recursively.
    #[arg(long)]
    source_dir: Vec<PathBuf>,
    /// Additional file to include in the key, in the specified order.
    #[arg(long)]
    key_file: Vec<PathBuf>,
    /// Set this environment variable to the snapshot key in the child.
    #[arg(long)]
    export_key: Option<String>,
    /// Run Dart source if the snapshot is missing.
    #[arg(long)]
    no_build: bool,
    #[arg(last = true)]
    args: Vec<OsString>,
}

fn add_file(hash: &mut Sha256, path: &Path) -> Result<()> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("open fingerprint input {}", path.display()))?;
    let mut checksum = Sha256::new();
    io::copy(&mut file, &mut checksum)
        .with_context(|| format!("read fingerprint input {}", path.display()))?;
    hash.update(format!("{:x}  ", checksum.finalize()));
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(b"\n");
    Ok(())
}

fn key(args: &Args, dart: &Path) -> Result<String> {
    let version = Command::new(dart)
        .arg("--version")
        .output()
        .context("read Dart SDK version")?;
    ensure!(
        version.status.success(),
        "dart --version: {}",
        String::from_utf8_lossy(&version.stderr).trim()
    );
    let mut hash = Sha256::new();
    hash.update(version.stdout);
    hash.update(version.stderr);
    hash.update(fs::read(args.sdk.join("revision")).context("read Dart SDK revision")?);

    let mut files = Vec::new();
    for dir in &args.source_dir {
        for entry in WalkDir::new(dir) {
            let entry =
                entry.with_context(|| format!("read source directory {}", dir.display()))?;
            if entry.file_type().is_file()
                && entry.path().extension().is_some_and(|ext| ext == "dart")
            {
                files.push(entry.into_path());
            }
        }
    }
    files.sort_by(|left, right| left.as_os_str().cmp(right.as_os_str()));
    for file in files.iter().chain(&args.key_file) {
        add_file(&mut hash, file)?;
    }
    if !files.contains(&args.entrypoint) && !args.key_file.contains(&args.entrypoint) {
        add_file(&mut hash, &args.entrypoint)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn is_complete(snapshot: &Path) -> Result<bool> {
    match fs::symlink_metadata(snapshot) {
        Ok(metadata) => Ok(metadata.is_file() && metadata.len() > 0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", snapshot.display())),
    }
}

fn build(args: &Args, dart: &Path, snapshot: &Path, hash: &str) -> Result<Option<i32>> {
    let temp = Builder::new()
        .prefix(".dart-aot-")
        .tempdir_in(&args.cache)
        .with_context(|| format!("create temporary directory in {}", args.cache.display()))?;
    let output = temp.path().join("snapshot.aot");
    let status = Command::new(dart)
        .args(["compile", "aot-snapshot", "--verbosity=error", "-o"])
        .arg(&output)
        .arg("--packages")
        .arg(&args.packages)
        .arg(&args.entrypoint)
        .status()
        .context("compile Dart AOT snapshot")?;
    if !status.success() {
        return Ok(Some(
            status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
        ));
    }
    ensure!(
        is_complete(&output)?,
        "Dart did not produce a usable snapshot"
    );
    ensure!(
        key(args, dart)? == hash,
        "fingerprint inputs changed during compilation"
    );
    match fs::hard_link(&output, snapshot) {
        Ok(()) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && is_complete(snapshot)? => {
            Ok(None)
        }
        Err(error) => {
            Err(error).with_context(|| format!("publish snapshot {}", snapshot.display()))
        }
    }
}

fn run(args: Args) -> Result<i32> {
    ensure!(
        !args.name.is_empty()
            && args
                .name
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_')),
        "snapshot name must contain only letters, numbers, underscores and hyphens"
    );
    ensure!(
        args.packages.is_file(),
        "missing package configuration: {}",
        args.packages.display()
    );
    fs::create_dir_all(&args.cache).with_context(|| format!("create {}", args.cache.display()))?;
    let dart = args.sdk.join("bin/dart");
    let hash = key(&args, &dart)?;
    let snapshot = args.cache.join(format!("{}-{hash}.aot", args.name));
    if !is_complete(&snapshot)?
        && !args.no_build
        && let Some(status) = build(&args, &dart, &snapshot, &hash)?
    {
        return Ok(status);
    }

    let mut command = if is_complete(&snapshot)? {
        let mut command = Command::new(args.sdk.join("bin/dartaotruntime"));
        command.arg(&snapshot);
        command
    } else {
        let mut command = Command::new(dart);
        let mut package_arg = OsString::from("--packages=");
        package_arg.push(&args.packages);
        command.arg("run").arg(package_arg).arg(&args.entrypoint);
        command
    };
    if let Some(name) = args.export_key {
        command.env(name, hash);
    }
    Err(command.args(args.args).exec()).context("run Dart tool")
}

fn main() {
    match run(Args::parse()) {
        Ok(status) => std::process::exit(status),
        Err(error) => {
            eprintln!("dart-snapshot-run: {error:#}");
            std::process::exit(1);
        }
    }
}
