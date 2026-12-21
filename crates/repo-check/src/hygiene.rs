use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, Metadata},
    io::{self, Read},
    path::Path,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use fancy_regex::Regex;
use serde::Deserialize;

use crate::{
    config,
    git::{self, Targets},
    report,
};

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    config: std::path::PathBuf,
    #[command(flatten)]
    targets: Targets,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    max_bytes: u64,
    json: String,
    executable_without_shebang: String,
    residue: Vec<Rule>,
    text: Vec<TextRules>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    pattern: String,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextRules {
    paths: String,
    #[serde(default)]
    strip: Option<String>,
    rules: Vec<Rule>,
}

struct CompiledRules {
    paths: Regex,
    strip: Option<Regex>,
    rules: Vec<(Regex, String)>,
}

fn compile(rules: Vec<Rule>) -> Result<Vec<(Regex, String)>> {
    rules
        .into_iter()
        .map(|rule| Ok((Regex::new(&rule.pattern)?, rule.label)))
        .collect()
}

fn mode(metadata: &Metadata) -> &str {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 != 0 {
            return "100755";
        }
    }
    let _ = metadata;
    "100644"
}

fn file_info(path: &str) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {path}")),
    }
}

fn index(untracked: &[String]) -> Result<Vec<(String, String)>> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for entry in git::nul_paths(["ls-files", "--stage", "-z", "--"])? {
        let (header, path) = entry.split_once('\t').context("invalid Git index entry")?;
        let index_mode = header.split_once(' ').context("missing Git index mode")?.0;
        if seen.insert(path.to_owned()) {
            entries.push((path.to_owned(), index_mode.to_owned()));
        }
    }
    for path in untracked {
        if seen.insert(path.clone())
            && let Some(metadata) = file_info(path)?
        {
            entries.push((path.clone(), mode(&metadata).to_owned()));
        }
    }
    Ok(entries)
}

fn text_candidates() -> Result<HashSet<String>> {
    let result = Command::new("git")
        .args([
            "grep",
            "--threads=4",
            "-lI",
            "-z",
            "-E",
            "^(#!|<<<<<<< |>>>>>>> )",
            "--",
        ])
        .output()
        .context("run git grep")?;
    ensure!(
        matches!(result.status.code(), Some(0 | 1)),
        "git grep failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(String::from_utf8(result.stdout)?
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

pub fn run(args: Args) -> Result<bool> {
    let policy: Policy = config(&args.config)?;
    let json = Regex::new(&policy.json)?;
    let executable_exception = Regex::new(&policy.executable_without_shebang)?;
    let residue = compile(policy.residue)?;
    let text: Vec<_> = policy
        .text
        .into_iter()
        .map(|rules| {
            Ok(CompiledRules {
                paths: Regex::new(&rules.paths)?,
                strip: rules.strip.as_deref().map(Regex::new).transpose()?,
                rules: compile(rules.rules)?,
            })
        })
        .collect::<Result<_>>()?;

    let untracked = if args.targets.working_tree {
        git::untracked()?
    } else {
        Vec::new()
    };
    let selected = args
        .targets
        .selected(Some(&untracked))?
        .map(|files| files.into_iter().collect::<HashSet<_>>());
    let applies = |path: &str| selected.as_ref().is_none_or(|paths| paths.contains(path));
    let entries = index(&untracked)?;
    let candidates = if selected.is_none() && !args.targets.working_tree {
        Some(text_candidates()?)
    } else {
        None
    };
    let mut errors = Vec::new();
    let mut folded = BTreeMap::new();
    for (path, _) in &entries {
        let first = folded.entry(path.to_lowercase()).or_insert(path);
        if *first != path && (applies(first) || applies(path)) {
            errors.push(format!("case-conflict: {path} vs {first}"));
        }
    }
    for (path, indexed_mode) in entries.into_iter().filter(|(path, _)| applies(path)) {
        for (pattern, label) in &residue {
            if pattern.is_match(&path)? {
                errors.push(format!("forbidden-residue: {path}: {label}"));
                break;
            }
        }
        let Some(metadata) = file_info(&path)? else {
            continue;
        };
        if metadata.is_symlink() || indexed_mode == "120000" {
            if !Path::new(&path).try_exists()? {
                errors.push(format!("broken-symlink: {path}"));
            }
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        if metadata.len() > policy.max_bytes {
            errors.push(format!("large-file: {path} ({}B)", metadata.len()));
            continue;
        }

        let mode = if args.targets.working_tree {
            mode(&metadata)
        } else {
            &indexed_mode
        };
        let is_json = json.is_match(&path)?;
        let mut doc_rules = Vec::new();
        for rule in &text {
            if rule.paths.is_match(&path)? {
                doc_rules.push(rule);
            }
        }
        if mode != "100755"
            && !is_json
            && doc_rules.is_empty()
            && candidates
                .as_ref()
                .is_some_and(|paths| !paths.contains(&path))
        {
            continue;
        }
        let mut bytes = Vec::new();
        File::open(&path)?
            .take(policy.max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > policy.max_bytes {
            errors.push(format!("large-file: {path} ({}B)", bytes.len()));
            continue;
        }
        if bytes.iter().take(8192).any(|byte| *byte == 0) {
            continue;
        }
        let shebang = bytes.starts_with(b"#!");
        if shebang && mode != "100755" {
            errors.push(format!("shebang-not-executable: {path} ({mode})"));
        } else if !shebang && mode == "100755" && !executable_exception.is_match(&path)? {
            errors.push(format!("no-shebang: {path}"));
        }
        if bytes
            .split(|byte| *byte == b'\n')
            .any(|line| line.starts_with(b"<<<<<<< ") || line.starts_with(b">>>>>>> "))
        {
            errors.push(format!("merge-conflict: {path}"));
        }
        if is_json {
            if let Err(error) = serde_json::from_slice::<serde::de::IgnoredAny>(&bytes) {
                errors.push(format!("invalid-json: {path}: {error}"));
            }
        } else if !doc_rules.is_empty() {
            let contents = String::from_utf8_lossy(&bytes);
            for (index, line) in contents.split('\n').enumerate() {
                for group in &doc_rules {
                    let cleaned = group
                        .strip
                        .as_ref()
                        .map(|re| re.try_replacen(line, 0, ""))
                        .transpose()?;
                    let line = cleaned.as_deref().unwrap_or(line);
                    for (pattern, label) in &group.rules {
                        if pattern.is_match(line)? {
                            errors.push(format!("{label}: {path}:{}", index + 1));
                            break;
                        }
                    }
                }
            }
        }
    }
    errors.sort();
    Ok(report(errors, "Repository file hygiene checks passed."))
}
