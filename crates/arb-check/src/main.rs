use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use glob::{MatchOptions, glob_with};
use serde::{Deserialize, de::IgnoredAny};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    #[arg(long, help = "Android locale-config XML with the required languages")]
    locales: PathBuf,
    #[arg(
        required = true,
        help = "Flutter l10n.yaml files or quoted glob patterns"
    )]
    configs: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Config {
    arb_dir: PathBuf,
    template_arb_file: String,
}

fn required_locales(path: &Path) -> Result<BTreeSet<String>> {
    let xml = fs::read_to_string(path)?;
    let document = roxmltree::Document::parse(&xml)?;
    let root = document.root_element();
    ensure!(root.has_tag_name("locale-config"), "expected locale-config");
    let mut locales = BTreeSet::new();
    for node in root.children().filter(|node| node.has_tag_name("locale")) {
        let name = node
            .attribute(("http://schemas.android.com/apk/res/android", "name"))
            .filter(|name| !name.is_empty())
            .context("locale needs android:name")?;
        locales.insert(name.replace('-', "_"));
    }
    ensure!(!locales.is_empty(), "no required locales");
    Ok(locales)
}

fn message_keys(path: &Path) -> Result<BTreeSet<String>> {
    let catalog: BTreeMap<String, IgnoredAny> =
        serde_json::from_slice(&fs::read(path)?).context("expected an ARB object")?;
    Ok(catalog
        .into_keys()
        .filter(|key| !key.starts_with('@'))
        .collect())
}

fn check(config: &Path, locales: &BTreeSet<String>) -> Result<Vec<String>> {
    let Config {
        arb_dir,
        template_arb_file,
    } = yaml_serde::from_str(&fs::read_to_string(config)?)?;
    let directory = config
        .parent()
        .context("expected a config file")?
        .join(arb_dir);
    let (stem, _) = template_arb_file
        .strip_suffix(".arb")
        .and_then(|name| name.rsplit_once('_'))
        .context("expected template-arb-file ending in _<locale>.arb")?;
    let template = directory.join(&template_arb_file);
    let reference = message_keys(&template)
        .with_context(|| format!("template-arb-file {}", template.display()))?;
    let prefix = format!("{stem}_");
    let mut catalogs: BTreeSet<_> = locales
        .iter()
        .map(|locale| directory.join(format!("{prefix}{locale}.arb")))
        .collect();
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with(&prefix) && s.ends_with(".arb"))
        {
            catalogs.insert(entry.path());
        }
    }
    let mut problems = Vec::new();
    for path in catalogs {
        if path == template {
            continue;
        }
        if !path.try_exists()? {
            problems.push(format!("{}: missing ARB catalog", path.display()));
            continue;
        }
        let keys = message_keys(&path).with_context(|| path.display().to_string())?;
        let missing: Vec<_> = reference.difference(&keys).map(String::as_str).collect();
        if !missing.is_empty() {
            problems.push(format!(
                "{}: untranslated {}",
                path.display(),
                missing.join(", ")
            ));
        }
    }
    Ok(problems)
}

fn run(args: Args) -> Result<ExitCode> {
    let locales =
        required_locales(&args.locales).with_context(|| args.locales.display().to_string())?;
    let mut configs = BTreeSet::new();
    let options = MatchOptions {
        require_literal_separator: true,
        ..MatchOptions::new()
    };
    for pattern in args.configs {
        for path in glob_with(&pattern, options)? {
            configs.insert(path?);
        }
    }
    ensure!(!configs.is_empty(), "no l10n.yaml matched");
    let mut incomplete = false;
    let mut invalid = false;
    for config in configs {
        match check(&config, &locales) {
            Ok(problems) => {
                incomplete |= !problems.is_empty();
                for problem in problems {
                    eprintln!("{problem}");
                }
            }
            Err(error) => {
                eprintln!("{}: {error:#}", config.display());
                invalid = true;
            }
        }
    }
    Ok(if invalid {
        ExitCode::from(2)
    } else if incomplete {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn main() -> ExitCode {
    run(Args::parse()).unwrap_or_else(|error| {
        eprintln!("{error:#}");
        ExitCode::from(2)
    })
}
