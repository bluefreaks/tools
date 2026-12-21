mod tasks;
mod workflows;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::Deserialize;

use crate::{files, findings, globs, parse_json, parse_toml, read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    workflows: workflows::Policy,
    tasks: tasks::Policy,
    mise: Mise,
    #[serde(default)]
    text: Vec<TextRule>,
    #[serde(default)]
    pins: Vec<Pin>,
    #[serde(default)]
    waits: Vec<Wait>,
    #[serde(default)]
    sections: Vec<Sections>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mise {
    config_sources: Vec<String>,
    forbidden_tools: BTreeSet<String>,
    selector: PathBuf,
}

#[derive(Deserialize)]
struct Selector {
    tool_tags: BTreeMap<String, serde_json::Value>,
    outputs: BTreeMap<String, Vec<String>>,
    unconditional_tags: Vec<String>,
}

#[derive(Deserialize)]
struct Config {
    path: PathBuf,
    tools: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextRule {
    directories: Vec<PathBuf>,
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    ignore: Vec<String>,
    pattern: String,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    path: PathBuf,
    pattern: String,
}

impl Capture {
    fn read(&self, root: &Path) -> Result<String> {
        let source = read(&root.join(&self.path))?;
        Regex::new(&self.pattern)?
            .captures(&source)
            .and_then(|result| result.get(1))
            .map(|capture| capture.as_str().to_owned())
            .with_context(|| format!("{}: pattern missing: {}", self.path.display(), self.pattern))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    expected: Capture,
    actual: Capture,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    actual_seconds: Capture,
    minimum_milliseconds: Vec<Capture>,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sections {
    path: PathBuf,
    header: String,
    after: u64,
    forbidden: String,
    label: String,
}

fn check_sources(root: &Path, policy: &Policy, errors: &mut Vec<String>) -> Result<()> {
    for rule in &policy.text {
        let include = globs(&rule.include)?;
        let exclude = globs(&rule.exclude)?;
        let ignore = rule
            .ignore
            .iter()
            .map(|pattern| Regex::new(pattern))
            .collect::<Result<Vec<_>, _>>()?;
        let banned = Regex::new(&rule.pattern)?;
        for directory in &rule.directories {
            for file in files(root, directory)? {
                if !include.is_match(&file) || exclude.is_match(&file) {
                    continue;
                }
                let bytes = std::fs::read(root.join(&file))
                    .with_context(|| format!("reading {}", file.display()))?;
                if bytes.iter().take(8192).any(|&byte| byte == 0) {
                    continue;
                }
                let source = String::from_utf8(bytes)
                    .with_context(|| format!("reading {}", file.display()))?;
                for (line, body) in source.lines().enumerate() {
                    let clean = ignore
                        .iter()
                        .fold(std::borrow::Cow::Borrowed(body), |text, re| {
                            std::borrow::Cow::Owned(re.replace_all(&text, "").into_owned())
                        });
                    if banned.is_match(&clean) {
                        errors.push(format!("{}:{}: {}", file.display(), line + 1, rule.label));
                    }
                }
            }
        }
    }
    for pin in &policy.pins {
        if pin.actual.read(root)? != pin.expected.read(root)? {
            errors.push(format!("{}: {}", pin.actual.path.display(), pin.label));
        }
    }
    for wait in &policy.waits {
        let seconds = wait.actual_seconds.read(root)?.parse::<u64>()?;
        let mut required = 0u64;
        for input in &wait.minimum_milliseconds {
            required = required
                .checked_add(input.read(root)?.replace('_', "").parse::<u64>()?)
                .context("wait budget overflow")?;
        }
        if seconds.saturating_mul(1000) <= required {
            errors.push(format!(
                "{}: {} (must exceed {required}ms)",
                wait.actual_seconds.path.display(),
                wait.label
            ));
        }
    }
    for rule in &policy.sections {
        let header = Regex::new(&rule.header)?;
        let forbidden = Regex::new(&rule.forbidden)?;
        let source = read(&root.join(&rule.path))?;
        let mut section = 0;
        for (line, body) in source.lines().enumerate() {
            if let Some(captures) = header.captures(body) {
                section = captures
                    .get(1)
                    .context("section header needs a capture")?
                    .as_str()
                    .parse()?;
            } else if section > rule.after && forbidden.is_match(body) {
                errors.push(format!(
                    "{}:{}: {}",
                    rule.path.display(),
                    line + 1,
                    rule.label
                ));
            }
        }
    }
    Ok(())
}

pub fn check(root: &Path, policy: &Path) -> Result<()> {
    let policy: Policy = parse_toml(policy)?;
    let tools = Command::new("mise")
        .args(["config", "ls", "--json"])
        .current_dir(root)
        .output()
        .context("running mise config ls --json")?;
    ensure!(
        tools.status.success(),
        "mise config ls --json: {}",
        String::from_utf8_lossy(&tools.stderr)
    );
    let configs: Vec<Config> = serde_json::from_slice(&tools.stdout)?;
    let locations = globs(&policy.mise.config_sources)?;
    let absolute_root = root.canonicalize()?;
    let declared: BTreeSet<_> = configs
        .into_iter()
        .filter(|config| {
            config
                .path
                .strip_prefix(&absolute_root)
                .is_ok_and(|path| locations.is_match(path))
        })
        .flat_map(|config| config.tools)
        .collect();
    ensure!(
        !declared.is_empty(),
        "mise returned no tools in configured sources"
    );
    let selector = parse_json(&root.join(&policy.mise.selector))?;
    let mut errors = Vec::new();
    let verify = tasks::check(root, &policy.tasks, &mut errors)?;
    workflows::check(
        root,
        &policy.workflows,
        &policy.mise.forbidden_tools,
        &declared,
        &selector,
        &verify,
        &mut errors,
    )?;
    check_sources(root, &policy, &mut errors)?;
    findings(errors, "All mise tools and CI policies passed.")
}
