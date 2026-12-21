mod catalog;
mod dart;
mod warehouse;
mod wire;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};

use crate::catalog::{Catalog, Git, Policy};
use crate::wire::Contract;

#[derive(Parser)]
#[command(about = "Generate typed event contracts and verify catalog compatibility")]
struct Cli {
    /// Directory containing catalog JSON documents
    #[arg(long)]
    catalog: PathBuf,
    /// Validation limits and Dart generator options
    #[arg(long)]
    policy: PathBuf,
    /// Directory in which Git commands run
    #[arg(long)]
    git_root: PathBuf,
    #[command(subcommand)]
    command: Mode,
}

#[derive(Subcommand)]
enum Mode {
    Generate(Box<Generate>),
    CheckCallers(CheckCallers),
}

#[derive(Args)]
struct Generate {
    #[arg(long)]
    base_ref: String,
    /// Catalog directories to inspect in the base commit, in order
    #[arg(long, required = true, num_args = 1..)]
    base_catalog: Vec<PathBuf>,
    #[arg(long)]
    dart_template: PathBuf,
    #[arg(long)]
    dart_output: PathBuf,
    #[arg(long)]
    columns_output: PathBuf,
    #[arg(long)]
    dimensions_output: PathBuf,
    #[arg(long)]
    warehouse_schema: PathBuf,
    #[arg(long)]
    warehouse_header: String,
    #[arg(long)]
    warehouse_constant: String,
    #[arg(long)]
    warehouse_output: PathBuf,
    #[arg(long)]
    formatter: String,
    #[arg(long)]
    formatter_arg: Vec<String>,
}

#[derive(Args)]
struct CheckCallers {
    /// Git pathspec filters for tracked and untracked source files
    #[arg(long, required = true, num_args = 1..)]
    pathspec: Vec<String>,
}

fn check_callers(
    git: Git<'_>,
    contract: &Contract<'_>,
    policy: &Policy,
    options: CheckCallers,
) -> Result<()> {
    let classes: BTreeSet<_> = contract
        .live_events()
        .map(|name| dart::event_class(policy, name))
        .collect();
    if classes.is_empty() {
        return Ok(());
    }
    let args = ["grep", "--untracked", "-h", "-o", "-w", "-F"]
        .into_iter()
        .map(String::from)
        .chain(classes.iter().flat_map(|name| ["-e".into(), name.clone()]))
        .chain(["--".into()])
        .chain(options.pathspec)
        .collect::<Vec<_>>();
    let grep = git.run(&args, true)?;
    let referenced: BTreeSet<_> = grep.lines().collect();
    let problems: Vec<String> = classes.iter()
        .filter(|name| !referenced.contains(name.as_str()))
        .map(|name| format!("{name} has no caller under the selected source paths; delete the event or track it."))
        .collect();
    wire::check_problems(&problems)
}

fn stage(path: &Path, source: &str) -> Result<tempfile::NamedTempFile> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("prepare {}", path.display()))?;
    temp.write_all(source.as_bytes())
        .with_context(|| format!("write {}", path.display()))?;
    Ok(temp)
}

fn write_dart(
    options: &Generate,
    policy: &Policy,
    dart_files: &BTreeMap<String, String>,
) -> Result<()> {
    fs::create_dir_all(&options.dart_output)?;
    let staging = tempfile::Builder::new()
        .prefix(".event-contract-")
        .tempdir_in(&options.dart_output)?;
    let mut paths = Vec::new();
    for (file, source) in dart_files {
        let path = staging.path().join(file);
        fs::write(&path, source)?;
        paths.push(path);
    }
    let formatted = Command::new(&options.formatter)
        .args(&options.formatter_arg)
        .args(&paths)
        .output()
        .with_context(|| format!("run Dart formatter {}", options.formatter))?;
    ensure!(
        formatted.status.success(),
        "Dart formatter failed: {}{}",
        String::from_utf8_lossy(&formatted.stderr),
        String::from_utf8_lossy(&formatted.stdout)
    );
    for file in &paths {
        let lines = fs::read_to_string(file)?.lines().count();
        ensure!(
            lines <= policy.max_generated_lines,
            "{} has {lines} lines; split its domain file so each part stays under {}.",
            file.file_name().unwrap_or_default().to_string_lossy(),
            policy.max_generated_lines + 1
        );
    }
    for file in &paths {
        let target = options
            .dart_output
            .join(file.file_name().unwrap_or_default());
        fs::rename(file, &target).with_context(|| format!("publish {}", target.display()))?;
    }
    for entry in fs::read_dir(&options.dart_output)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|name| name.ends_with(".g.dart") && !dart_files.contains_key(name))
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn generate(
    git: Git<'_>,
    catalog: &Catalog,
    contract: &Contract<'_>,
    policy: &Policy,
    options: Generate,
    mut problems: Vec<String>,
) -> Result<()> {
    wire::validate(catalog, contract, policy, &mut problems);
    let base = git.base(&options.base_ref, &options.base_catalog, policy)?;
    if let Some(previous) = &base {
        wire::check_compatibility(
            previous,
            catalog,
            contract,
            &options.base_ref,
            &mut problems,
        );
    }
    wire::check_problems(&problems)?;
    let declarations = fs::read_to_string(&options.dart_template)
        .with_context(|| format!("read {}", options.dart_template.display()))?;
    let dart_files = dart::render(catalog, contract, policy, &declarations);
    let columns = warehouse::columns(catalog, contract, policy)?;
    let dimensions = warehouse::dimensions(catalog)?;
    let schema = warehouse::typescript(
        &options.warehouse_schema,
        &options.warehouse_header,
        &options.warehouse_constant,
    )?;
    let manifests = [
        (
            &options.columns_output,
            stage(&options.columns_output, &columns)?,
        ),
        (
            &options.dimensions_output,
            stage(&options.dimensions_output, &dimensions)?,
        ),
        (
            &options.warehouse_output,
            stage(&options.warehouse_output, &schema)?,
        ),
    ];
    write_dart(&options, policy, &dart_files)?;
    for (target, staged) in manifests {
        staged
            .persist(target)
            .with_context(|| format!("publish {}", target.display()))?;
    }
    let base_ref = &options.base_ref;
    let summary = if base.is_some() {
        format!("Compared with {base_ref}.")
    } else {
        format!("No catalog at {base_ref}; every event is new.")
    };
    println!(
        "Generated the event contract from {} domain files, {} events. {summary}",
        catalog.domains.len(),
        contract.events.len()
    );
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let policy: Policy = serde_json::from_str(
        &fs::read_to_string(&cli.policy)
            .with_context(|| format!("read {}", cli.policy.display()))?,
    )
    .with_context(|| format!("parse {}", cli.policy.display()))?;
    let catalog = Catalog::directory(&cli.catalog, &policy)?;
    let mut problems = Vec::new();
    wire::check_domains(&catalog, &policy, &mut problems);
    let contract = Contract::resolve(&catalog, &mut problems);
    let git = Git(&cli.git_root);
    match cli.command {
        Mode::Generate(options) => generate(git, &catalog, &contract, &policy, *options, problems),
        Mode::CheckCallers(options) => {
            wire::check_problems(&problems)?;
            check_callers(git, &contract, &policy, options)
        }
    }
}
