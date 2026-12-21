use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::{findings, glob, parse_json, parse_toml, read};

#[derive(Deserialize)]
struct Manifest {
    specs: Vec<Spec>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    path: PathBuf,
    covered_files: Vec<PathBuf>,
    symbols: Vec<String>,
}

#[derive(Deserialize)]
struct Task {
    sources: Vec<String>,
}

pub fn check(root: &Path, manifest: &Path, models: &Path, tasks: &Path, task: &str) -> Result<()> {
    let manifest_label = manifest.display();
    let manifest: Manifest = parse_json(&root.join(manifest))?;
    ensure!(
        !manifest.specs.is_empty(),
        "{manifest_label}: specs is empty"
    );

    let models_dir = root.join(models);
    let mut on_disk = BTreeSet::new();
    for entry in
        fs::read_dir(&models_dir).with_context(|| format!("reading {}", models_dir.display()))?
    {
        let entry = entry?;
        let path = PathBuf::from(entry.file_name());
        if path.extension().is_some_and(|extension| extension == "tla") {
            on_disk.insert(models.join(path));
        }
    }

    let mut errors = Vec::new();
    let mut declared = BTreeSet::new();
    let mut covered = BTreeSet::new();
    for spec in &manifest.specs {
        let path = spec.path.display();
        ensure!(
            !spec.path.as_os_str().is_empty() && !spec.covered_files.is_empty(),
            "{manifest_label}: spec path and covered files must be present"
        );
        if !declared.insert(spec.path.clone()) {
            errors.push(format!("{manifest_label}: duplicate spec {path}"));
        }
        if !root.join(&spec.path).is_file() {
            errors.push(format!("{manifest_label}: missing spec {path}"));
        }

        let mut sources = Vec::new();
        for file in &spec.covered_files {
            ensure!(
                !file.as_os_str().is_empty(),
                "{manifest_label}: empty covered file"
            );
            covered.insert(file.clone());
            match read(&root.join(file)) {
                Ok(content) => sources.push(content),
                Err(error) => errors.push(format!("{manifest_label} ({path}): {error:#}")),
            }
        }
        for symbol in &spec.symbols {
            ensure!(
                !symbol.is_empty(),
                "{manifest_label} ({path}): empty symbol"
            );
            if !sources.iter().any(|body| body.contains(symbol))
                && !spec
                    .covered_files
                    .iter()
                    .any(|file| file.to_string_lossy().contains(symbol))
            {
                errors.push(format!("{manifest_label} ({path}): missing {symbol}"));
            }
        }
    }
    for unlisted in on_disk.difference(&declared) {
        errors.push(format!("{manifest_label}: unmapped {}", unlisted.display()));
    }

    let task_map: std::collections::BTreeMap<String, toml::Value> = parse_toml(&root.join(tasks))?;
    let task_definition: Task = task_map
        .get(task)
        .with_context(|| format!("{}: missing [{task}] for {manifest_label}", tasks.display()))?
        .clone()
        .try_into()?;
    let mut allow = Vec::new();
    let mut deny = Vec::new();
    for pattern in &task_definition.sources {
        if let Some(pattern) = pattern.strip_prefix('!') {
            deny.push(glob(pattern)?.compile_matcher());
        } else {
            allow.push(glob(pattern)?.compile_matcher());
        }
    }
    for file in covered {
        if !allow.iter().any(|pattern| pattern.is_match(&file))
            || deny.iter().any(|pattern| pattern.is_match(&file))
        {
            errors.push(format!(
                "{} [{task}]: missing {}",
                tasks.display(),
                file.display()
            ));
        }
    }
    findings(
        errors,
        format_args!(
            "Formal manifests valid: {manifest_label} ({} specs).",
            manifest.specs.len()
        ),
    )
}
