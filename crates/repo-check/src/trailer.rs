use std::{collections::HashSet, fs, path::PathBuf, process::Command};

use anyhow::{Context, Result};
use regex::Regex;
use serde::Deserialize;

use crate::{config, git, report};

#[derive(clap::Args)]
pub struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long, conflicts_with_all = ["from_ref", "baseline_ref"])]
    commit_file: Option<PathBuf>,
    #[arg(long, default_value = "")]
    from_ref: String,
    #[arg(long, default_value = "HEAD")]
    to_ref: String,
    /// Compare with the merge base of this ref when the base was not supplied.
    #[arg(long)]
    baseline_ref: Option<String>,
    /// Run committed against the same message file or resolved revision range.
    #[arg(long)]
    committed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    invalid_lines: Vec<LineRule>,
    trailers: Vec<Trailer>,
    required: Vec<Requirement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LineRule {
    pattern: String,
    diagnostic: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trailer {
    key: String,
    pattern: String,
    diagnostic: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Requirement {
    key: String,
    subject: String,
    body: String,
    except_subject: String,
    diagnostic: String,
}

struct Rules {
    invalid: Vec<(Regex, String)>,
    trailers: Vec<(String, Regex, String)>,
    required: Vec<CompiledRequirement>,
}

struct CompiledRequirement {
    key: String,
    subject: Regex,
    body: Regex,
    except_subject: Regex,
    diagnostic: String,
}

impl Rules {
    fn load(path: &std::path::Path) -> Result<Self> {
        let policy: Policy = config(path)?;
        Ok(Self {
            invalid: policy
                .invalid_lines
                .into_iter()
                .map(|rule| Ok((Regex::new(&rule.pattern)?, rule.diagnostic)))
                .collect::<Result<_>>()?,
            trailers: policy
                .trailers
                .into_iter()
                .map(|rule| Ok((rule.key, Regex::new(&rule.pattern)?, rule.diagnostic)))
                .collect::<Result<_>>()?,
            required: policy
                .required
                .into_iter()
                .map(|rule| {
                    Ok(CompiledRequirement {
                        key: rule.key,
                        subject: Regex::new(&rule.subject)?,
                        body: Regex::new(&rule.body)?,
                        except_subject: Regex::new(&rule.except_subject)?,
                        diagnostic: rule.diagnostic,
                    })
                })
                .collect::<Result<_>>()?,
        })
    }

    fn validate(&self, message: &str, source: &str) -> Vec<String> {
        let mut diagnostics = Vec::new();
        let mut seen = HashSet::new();
        for (index, raw) in message.lines().enumerate() {
            let line = raw.trim();
            if let Some((_, diagnostic)) = self
                .invalid
                .iter()
                .find(|(pattern, _)| pattern.is_match(line))
            {
                diagnostics.push(format!(
                    "origin-trailers: {source}line {}: {diagnostic}",
                    index + 1
                ));
                continue;
            }
            let Some((key, _)) = line.split_once(':') else {
                continue;
            };
            if let Some((_, pattern, diagnostic)) =
                self.trailers.iter().find(|(label, _, _)| key == label)
            {
                if pattern.is_match(line) {
                    seen.insert(key);
                } else {
                    diagnostics.push(format!(
                        "origin-trailers: {source}line {}: {diagnostic}",
                        index + 1
                    ));
                }
            }
        }
        let subject = message.lines().next().unwrap_or_default();
        for rule in &self.required {
            if !seen.contains(rule.key.as_str())
                && !rule.except_subject.is_match(subject)
                && (rule.subject.is_match(subject)
                    || message.lines().any(|line| rule.body.is_match(line.trim())))
            {
                diagnostics.push(format!("origin-trailers: {source}{}", rule.diagnostic));
            }
        }
        diagnostics
    }
}

pub fn run(args: Args) -> Result<bool> {
    let rules = Rules::load(&args.config)?;
    if let Some(path) = args.commit_file {
        if args.committed
            && !Command::new("committed")
                .arg("--commit-file")
                .arg(&path)
                .status()
                .context("run committed")?
                .success()
        {
            return Ok(false);
        }
        let message =
            fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let cleaned = message
            .lines()
            .filter(|line| !line.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(report(rules.validate(&cleaned, ""), ""));
    }
    if git::zero_ref(&args.to_ref) {
        return Ok(true);
    }
    let base = if (args.from_ref.is_empty() || git::zero_ref(&args.from_ref))
        && let Some(other) = args.baseline_ref
    {
        git::merge_base(&args.to_ref, &other)?.unwrap_or_default()
    } else {
        args.from_ref
    };
    if base.is_empty() || git::zero_ref(&base) {
        return Ok(true);
    }
    let base = git::commit(&base)?;
    let head = git::commit(&args.to_ref)?;
    if base == head {
        return Ok(true);
    }
    let revisions = format!("{base}..{head}");
    if args.committed
        && !Command::new("committed")
            .arg(&revisions)
            .status()
            .context("run committed")?
            .success()
    {
        return Ok(false);
    }
    let log = git::output([
        "log",
        "--no-merges",
        "-z",
        "--format=%H%n%B",
        &revisions,
        "--",
    ])?;
    let log = String::from_utf8(log).context("commit messages are not UTF-8")?;
    let mut errors = Vec::new();
    for record in log.split('\0').filter(|record| !record.is_empty()) {
        let (sha, message) = record.split_once('\n').context("malformed commit record")?;
        let short = sha.get(..10).context("malformed commit hash")?;
        errors.extend(rules.validate(message, &format!("{short}: ")));
    }
    Ok(report(errors, ""))
}
