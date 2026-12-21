use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use walkdir::WalkDir;

#[derive(Parser)]
#[command(about = "Assemble and seal files for release artifact promotion")]
struct Args {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Archive an installed Node package and its local production dependencies
    PackNode {
        #[arg(long)]
        package: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        exclude: Option<Regex>,
    },
    /// Write a sorted SHA256SUMS and print its SHA-256 digest
    Seal {
        #[arg(long)]
        directory: PathBuf,
    },
}

#[derive(Deserialize)]
struct Package {
    name: String,
    #[serde(default)]
    dependencies: Map<String, Value>,
}

fn package_name(name: &str) -> Result<()> {
    let valid_part = |value: &str| {
        !value.is_empty()
            && value != "."
            && value != ".."
            && value
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"_.-".contains(&ch))
    };
    let valid = match name.split_once('/') {
        Some((scope, package)) => {
            scope.strip_prefix('@').is_some_and(valid_part) && valid_part(package)
        }
        None => valid_part(name),
    };
    ensure!(valid, "invalid package name {name:?}");
    Ok(())
}

fn checked(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("start {command:?}"))?;
    ensure!(status.success(), "{command:?} exited {status}");
    Ok(())
}

fn collect(
    source: &Path,
    stage: &Path,
    exclude: Option<&Regex>,
    seen: &mut HashMap<String, PathBuf>,
) -> Result<()> {
    let source = source
        .canonicalize()
        .with_context(|| format!("resolve {}", source.display()))?;
    let manifest = source.join("package.json");
    let package: Package = serde_json::from_reader(File::open(&manifest)?)
        .with_context(|| format!("read {}", manifest.display()))?;
    package_name(&package.name)?;
    if exclude.is_some_and(|pattern| pattern.is_match(&package.name)) {
        return Ok(());
    }
    if let Some(previous) = seen.get(&package.name) {
        ensure!(
            previous == &source,
            "conflicting installations of {}",
            package.name
        );
        return Ok(());
    }
    let destination = stage.join("node_modules").join(&package.name);
    fs::create_dir_all(
        destination
            .parent()
            .context("package destination has no parent")?,
    )?;
    checked(
        Command::new("cp")
            .arg("-RLp")
            .arg(&source)
            .arg(&destination),
    )?;
    seen.insert(package.name, source.clone());

    let parent = source.parent().context("package directory has no parent")?;
    let siblings = if parent
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('@'))
    {
        parent.parent().context("package scope has no parent")?
    } else {
        parent
    };
    for (name, version) in package.dependencies {
        package_name(&name)?;
        ensure!(version.is_string(), "invalid version for {name}");
        if exclude.is_some_and(|pattern| pattern.is_match(&name)) {
            continue;
        }
        let dependency = siblings.join(&name);
        if dependency.join("package.json").try_exists()? {
            collect(&dependency, stage, exclude, seen)?;
        } else {
            anyhow::bail!("missing local dependency {name} of {}", source.display());
        }
    }
    Ok(())
}

fn pack(package: &Path, output: &Path, exclude: Option<&Regex>) -> Result<()> {
    let stage = TempDir::new()?;
    collect(package, stage.path(), exclude, &mut HashMap::new())?;
    let output_dir = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let archive = NamedTempFile::new_in(output_dir)?;
    checked(
        Command::new("tar")
            .arg("-czf")
            .arg(archive.path())
            .arg("-C")
            .arg(stage.path())
            .arg("node_modules"),
    )?;
    archive.persist(output)?;
    Ok(())
}

fn seal(directory: &Path) -> Result<String> {
    let directory = directory
        .canonicalize()
        .context("resolve artifact directory")?;
    let index = directory.join("SHA256SUMS");
    let mut files = Vec::new();
    for entry in WalkDir::new(&directory) {
        let entry = entry?;
        let path = entry.path();
        if path == index {
            continue;
        }
        let kind = entry.file_type();
        if kind.is_dir() {
            continue;
        }
        ensure!(
            kind.is_file(),
            "unsupported artifact path {}",
            path.display()
        );
        let relative = path
            .strip_prefix(&directory)?
            .to_str()
            .context("artifact paths must be UTF-8")?;
        ensure!(
            !relative.contains(['\\', '\n', '\r']),
            "invalid artifact path {relative:?}"
        );
        files.push(relative.to_owned());
    }
    ensure!(!files.is_empty(), "empty artifact");
    files.sort_unstable_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    let mut digest = Sha256::new();
    let parent = directory
        .parent()
        .context("artifact directory has no parent")?;
    let mut manifest = NamedTempFile::new_in(parent)?;
    for relative in files {
        let mut file_digest = Sha256::new();
        io::copy(
            &mut File::open(directory.join(&relative))?,
            &mut file_digest,
        )?;
        let line = format!("{:x}  ./{}\n", file_digest.finalize(), relative);
        digest.update(&line);
        manifest.write_all(line.as_bytes())?;
    }
    manifest.persist(index)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn main() -> Result<()> {
    match Args::parse().command {
        Action::PackNode {
            package,
            output,
            exclude,
        } => pack(&package, &output, exclude.as_ref()),
        Action::Seal { directory } => {
            println!("{}", seal(&directory)?);
            Ok(())
        }
    }
}
