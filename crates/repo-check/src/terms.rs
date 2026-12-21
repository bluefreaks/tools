mod extract;
mod typescript;

use std::{
    collections::{BTreeSet, HashSet},
    fs, io,
    path::PathBuf,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use fancy_regex::Regex;
use glob::{MatchOptions, Pattern};
use serde::Deserialize;

use crate::{
    config,
    git::{self, Targets},
    report,
};

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    registry: Option<PathBuf>,
    #[command(flatten)]
    targets: Targets,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    excluded: Vec<String>,
    search_literals: Vec<String>,
    scopes: Vec<Scope>,
    rules: Vec<Rule>,
    short: Short,
    formats: extract::Policy,
    registry: Option<RegistrySelection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    name: String,
    paths: Vec<String>,
    #[serde(default)]
    skip_registered: bool,
    #[serde(default)]
    select_tracked: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    scope: String,
    id: String,
    pattern: String,
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    ignore_placeholders: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Short {
    scope: String,
    id: String,
    key: String,
    punctuation: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrySelection {
    entries: String,
    paths: String,
}

impl RegistrySelection {
    fn files(&self, path: &std::path::Path) -> Result<HashSet<String>> {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let data: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        let mut files = HashSet::new();
        for entry in array_at(&data, &self.entries)? {
            for item in array_at(entry, &self.paths)? {
                let file = item.as_str().context("registry paths must be strings")?;
                files.insert(file.replace('\\', "/"));
            }
        }
        Ok(files)
    }
}

fn array_at<'a>(value: &'a serde_json::Value, pointer: &str) -> Result<&'a [serde_json::Value]> {
    ensure!(
        pointer.is_empty() || pointer.starts_with('/'),
        "invalid JSON pointer {pointer:?}"
    );
    match value.pointer(pointer) {
        Some(value) => value
            .as_array()
            .map(Vec::as_slice)
            .with_context(|| format!("registry value at {pointer:?} must be an array")),
        None => Ok(&[]),
    }
}

struct CompiledScope {
    name: String,
    paths: Vec<Pattern>,
    skip_registered: bool,
}

struct CompiledRule {
    scope: String,
    id: String,
    pattern: Regex,
    locale: Option<String>,
    key: Option<Regex>,
    ignore_placeholders: bool,
}

fn full_file_list(policy: &Policy) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    if !policy.search_literals.is_empty() {
        let mut command = Command::new("git");
        command.args(["grep", "--threads=4", "-lI", "-F", "-z"]);
        for literal in &policy.search_literals {
            command.args(["-e", literal]);
        }
        let result = command
            .arg("--")
            .output()
            .context("find terminology in tracked files")?;
        ensure!(
            matches!(result.status.code(), Some(0 | 1)),
            "git grep failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
        let hits = String::from_utf8(result.stdout)?;
        files.extend(
            hits.split('\0')
                .filter(|path| {
                    !path.is_empty() && !policy.excluded.iter().any(|excluded| excluded == path)
                })
                .map(str::to_owned),
        );
    }

    let patterns: BTreeSet<_> = policy
        .scopes
        .iter()
        .filter(|scope| scope.select_tracked)
        .flat_map(|scope| &scope.paths)
        .map(|path| format!(":(glob){path}"))
        .collect();
    if !patterns.is_empty() {
        files.extend(git::nul_paths(
            ["ls-files", "-z", "--"]
                .into_iter()
                .chain(patterns.iter().map(String::as_str)),
        )?);
    }
    Ok(files)
}

fn glob(patterns: Vec<String>) -> Result<Vec<Pattern>> {
    patterns
        .into_iter()
        .map(|pattern| Pattern::new(&pattern).with_context(|| format!("invalid glob {pattern}")))
        .collect()
}

pub(super) fn matches(patterns: &[Pattern], path: &str) -> bool {
    let options = MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: true,
    };
    patterns
        .iter()
        .any(|pattern| pattern.matches_with(path, options))
}

pub fn run(args: Args) -> Result<bool> {
    let policy: Policy = config(&args.config)?;
    let files = match args.targets.selected(None)? {
        Some(files) => files,
        None => full_file_list(&policy)?.into_iter().collect(),
    };
    let registry_paths = if let Some(path) = args.registry {
        policy
            .registry
            .as_ref()
            .context("registry selectors are required with --registry")?
            .files(&path)?
    } else {
        HashSet::new()
    };
    let scopes: Vec<_> = policy
        .scopes
        .into_iter()
        .map(|scope| {
            Ok(CompiledScope {
                name: scope.name,
                paths: glob(scope.paths)?,
                skip_registered: scope.skip_registered,
            })
        })
        .collect::<Result<_>>()?;
    let rules: Vec<_> = policy
        .rules
        .into_iter()
        .map(|rule| {
            ensure!(
                scopes.iter().any(|scope| scope.name == rule.scope),
                "unknown scope {}",
                rule.scope
            );
            Ok(CompiledRule {
                scope: rule.scope,
                pattern: Regex::new(&rule.pattern)
                    .with_context(|| format!("invalid pattern for {}", rule.id))?,
                id: rule.id,
                locale: rule.locale,
                key: rule.key.as_deref().map(Regex::new).transpose()?,
                ignore_placeholders: rule.ignore_placeholders,
            })
        })
        .collect::<Result<_>>()?;
    ensure!(
        scopes.iter().any(|scope| scope.name == policy.short.scope),
        "unknown scope {}",
        policy.short.scope
    );
    let short_key = Regex::new(&policy.short.key)?;
    let punctuation = Regex::new(&policy.short.punctuation)?;
    let placeholders = regex::Regex::new(r"\{[A-Za-z_][A-Za-z0-9_]*\}")?;
    let extractor = extract::Extractor::new(policy.formats)?;

    let mut errors = Vec::new();
    for file in files {
        match fs::symlink_metadata(&file) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("inspect {file}")),
        }
        let bytes = fs::read(&file).with_context(|| format!("read {file}"))?;
        if bytes.iter().take(8192).any(|byte| *byte == 0) {
            continue;
        }
        let path = file.replace('\\', "/");
        let registered = registry_paths.contains(&path);
        let applicable: HashSet<_> = scopes
            .iter()
            .filter(|scope| {
                (!scope.skip_registered || !registered)
                    && (matches(&scope.paths, &path)
                        || (scope.paths.is_empty() && !policy.excluded.contains(&path)))
            })
            .map(|scope| scope.name.as_str())
            .collect();
        let active: Vec<_> = rules
            .iter()
            .filter(|rule| applicable.contains(rule.scope.as_str()))
            .collect();
        let short = applicable.contains(policy.short.scope.as_str());
        if active.is_empty() && !short {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines = extract::Lines::new(&text);
        let (structured, segments) = extractor.extract(&path, &text, &lines)?;
        if short {
            for segment in &segments {
                if let Some(key) = &segment.key
                    && short_key.is_match(key)?
                    && let Some(token) = punctuation.find(segment.text.trim())?
                {
                    errors.push(format!(
                        "{path}:{}: {}: {}",
                        segment.line,
                        policy.short.id,
                        serde_json::to_string(token.as_str())?
                    ));
                }
            }
        }
        for rule in active {
            for segment in &segments {
                if let Some(locale) = &rule.locale
                    && !segment.locale.is_empty()
                    && locale != &segment.locale
                {
                    continue;
                }
                if let Some(pattern) = &rule.key
                    && !segment
                        .key
                        .as_deref()
                        .map(|key| pattern.is_match(key))
                        .transpose()?
                        .unwrap_or(false)
                {
                    continue;
                }
                let source = if rule.ignore_placeholders {
                    placeholders.replace_all(&segment.text, "")
                } else {
                    std::borrow::Cow::Borrowed(segment.text.as_str())
                };
                for token in rule.pattern.find_iter(source.as_ref()) {
                    let token = token?;
                    let line = if structured {
                        segment.line
                    } else {
                        lines.at(token.start())
                    };
                    errors.push(format!(
                        "{path}:{line}: {}: {}",
                        rule.id,
                        serde_json::to_string(token.as_str())?
                    ));
                }
            }
        }
    }
    Ok(report(errors, ""))
}
