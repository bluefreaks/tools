use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::{files, findings, globs, parse_json, parse_toml, read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    registry: PathBuf,
    schema: PathBuf,
    floor_build: String,
    floor_updated: String,
    grace_days: i64,
    tag_prefix: String,
    retired_keys: String,
    groups: BTreeMap<String, Group>,
    shims: Shims,
    catalog: Catalog,
    usage: Usage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    key: String,
    #[serde(default)]
    retired_groups: Vec<String>,
    max_entries: Option<usize>,
    window: Option<Window>,
    allowed: Option<Allowed>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    start: String,
    end: String,
    max_days: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Allowed {
    field: String,
    values: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shims {
    group: String,
    id: String,
    ceiling: String,
    paths: String,
    replacement: String,
    remove_at_build: String,
    replaced_by_commit: String,
    excludes: String,
    manifest: PathBuf,
    manifest_excludes: String,
    tracked_prefixes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    directory: PathBuf,
    files: Vec<String>,
    excluded_files: Vec<String>,
    events: String,
    retired_build: String,
    retired_group: String,
    build_pattern: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Usage {
    directory: PathBuf,
    files: Vec<String>,
    constant: String,
    invocation: String,
    methods: BTreeMap<String, String>,
}

fn pointer<'a>(doc: &'a Value, path: &str) -> Result<&'a Value> {
    doc.pointer(path).with_context(|| format!("missing {path}"))
}

fn array<'a>(doc: &'a Value, path: &str) -> Result<&'a Vec<Value>> {
    pointer(doc, path)?
        .as_array()
        .with_context(|| format!("{path}: expected array"))
}

fn string<'a>(doc: &'a Value, path: &str) -> Result<&'a str> {
    pointer(doc, path)?
        .as_str()
        .with_context(|| format!("{path}: expected string"))
}

fn date(raw: &str) -> Result<NaiveDate> {
    let parsed = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .with_context(|| format!("invalid date {raw:?}"))?;
    ensure!(
        parsed.format("%Y-%m-%d").to_string() == raw,
        "invalid date {raw:?}"
    );
    Ok(parsed)
}

fn git_status(root: &Path, args: &[&str]) -> Result<Output> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = git_status(root, args)?;
    ensure!(
        output.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn tag_builds(root: &Path, prefix: &str) -> Result<BTreeMap<String, u64>> {
    ensure!(
        !prefix.is_empty() && !prefix.contains(['?', '*', '[']),
        "invalid tag prefix"
    );
    let pattern = format!("refs/tags/{prefix}*");
    let listing = git(
        root,
        &[
            "for-each-ref",
            "--format=%(if)%(*objectname)%(then)%(*objectname)%(else)%(objectname)%(end) %(refname:strip=2)",
            &pattern,
        ],
    )?;
    let mut tags = Vec::new();
    let mut tips = Vec::new();
    for line in listing.lines() {
        let (tip, tag) = line.split_once(' ').context("invalid release tag")?;
        tags.push(tag);
        tips.push(tip);
    }
    if tags.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut reach: HashMap<String, Box<[u64]>> = HashMap::new();
    let width = tags.len().div_ceil(64);
    for (index, tip) in tips.into_iter().enumerate() {
        reach
            .entry(tip.to_owned())
            .or_insert_with(|| vec![0; width].into_boxed_slice())[index / 64] |= 1 << (index % 64);
    }
    let history = git(
        root,
        &[
            "rev-list",
            "--parents",
            "--topo-order",
            &format!("--glob={pattern}"),
        ],
    )?;
    let mut counts = vec![0; tags.len()];
    for line in history.lines() {
        let mut fields = line.split_ascii_whitespace();
        let commit = fields.next().context("empty Git history entry")?;
        let Some(mask) = reach.remove(commit) else {
            continue;
        };
        for parent in fields {
            let parent_mask = reach
                .entry(parent.to_owned())
                .or_insert_with(|| vec![0; width].into_boxed_slice());
            for (target, source) in parent_mask.iter_mut().zip(mask.iter()) {
                *target |= source;
            }
        }
        for (index, word) in mask.iter().enumerate() {
            let mut word = *word;
            while word != 0 {
                counts[index * 64 + word.trailing_zeros() as usize] += 1;
                word &= word - 1;
            }
        }
    }
    ensure!(reach.is_empty(), "Git history incomplete for release tags");
    Ok(tags.into_iter().map(str::to_owned).zip(counts).collect())
}

fn collect_strings<'a>(values: &'a [Value], label: &str) -> Result<BTreeSet<&'a str>> {
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .with_context(|| format!("{label}: expected string"))
        })
        .collect()
}

fn check_groups<'a>(
    registry: &'a Value,
    policy: &Policy,
    retired: &BTreeMap<&str, BTreeSet<&str>>,
    today: NaiveDate,
    errors: &mut Vec<String>,
) -> Result<BTreeMap<&'a str, String>> {
    let mut owners = BTreeMap::new();
    for (name, group) in &policy.groups {
        let entries = array(registry, name)?;
        if let Some(max) = group.max_entries.filter(|&max| entries.len() > max) {
            errors.push(format!("{name}: max {max} entries"));
        }
        for (index, entry) in entries.iter().enumerate() {
            let key = string(entry, &group.key)?;
            let label = format!("{name}[{index}] {key:?}");
            for tombstones in &group.retired_groups {
                let tombstones = retired
                    .get(tombstones.as_str())
                    .context("missing retired group")?;
                if tombstones.contains(key) {
                    errors.push(format!("{label}: tombstoned"));
                    break;
                }
            }
            if let Some(owner) = owners.insert(key, name.clone()) {
                errors.push(format!("{label}: duplicate key in {owner}"));
            }
            if let Some(window) = &group.window {
                let start = date(string(entry, &window.start)?)?;
                let end = date(string(entry, &window.end)?)?;
                if start > today {
                    errors.push(format!("{label}: start date in future"));
                }
                if !(1..=window.max_days).contains(&(end - start).num_days()) {
                    errors.push(format!(
                        "{label}: duration must be 1..={} days",
                        window.max_days
                    ));
                }
                if end < today {
                    errors.push(format!("{label}: expired {end}"));
                }
            }
            if let Some(allowed) = &group.allowed {
                let value = string(entry, &allowed.field)?;
                if !allowed.values.iter().any(|item| item == value) {
                    errors.push(format!(
                        "{label}: {} value {value:?} is not allowed",
                        allowed.field
                    ));
                }
            }
        }
    }
    Ok(owners)
}

struct History<'a> {
    root: &'a Path,
    today: NaiveDate,
    floor: u64,
    tags: &'a BTreeMap<String, u64>,
}

fn check_shims(
    registry: &Value,
    retired: &BTreeMap<&str, BTreeSet<&str>>,
    policy: &Shims,
    history: &History<'_>,
    errors: &mut Vec<String>,
) -> Result<()> {
    let entries = array(registry, &policy.group)?;
    let dead = retired
        .get(policy.group.trim_start_matches('/'))
        .context("missing retired shim group")?;
    let floor_tag = history
        .tags
        .iter()
        .filter(|(_, build)| **build >= 1 && **build <= history.floor)
        .max_by(|(left_tag, left_build), (right_tag, right_build)| {
            left_build
                .cmp(right_build)
                .then_with(|| right_tag.cmp(left_tag))
        });
    let mut seen = BTreeSet::new();
    let mut tracked = BTreeSet::new();
    let word = Regex::new(r"[A-Za-z0-9_]+")?;
    for shim in entries {
        let id = string(shim, &policy.id)?;
        if !seen.insert(id) {
            errors.push(format!("shim {id:?}: duplicate"));
        }
        if dead.contains(id) {
            errors.push(format!("shim {id:?}: tombstoned"));
        }
        if let Some(build) = shim
            .pointer(&policy.remove_at_build)
            .and_then(Value::as_u64)
        {
            let replaced = shim
                .pointer(&policy.replaced_by_commit)
                .and_then(Value::as_str);
            let present = if let Some(sha) = replaced {
                let status = git_status(
                    history.root,
                    &["cat-file", "-e", &format!("{sha}^{{commit}}")],
                )?;
                if !status.status.success() {
                    errors.push(format!("shim {id:?}: replacement commit {sha} missing"));
                }
                status.status.success()
            } else {
                true
            };
            if build <= history.floor && present {
                let included = match (replaced, floor_tag) {
                    (None, _) => true,
                    (Some(sha), Some((tag, _))) => {
                        let output = git_status(
                            history.root,
                            &[
                                "merge-base",
                                "--is-ancestor",
                                sha,
                                &format!("refs/tags/{tag}"),
                            ],
                        )?;
                        match output.status.code() {
                            Some(0) => true,
                            Some(1) => false,
                            _ => anyhow::bail!("git merge-base for shim {id:?} failed"),
                        }
                    }
                    _ => false,
                };
                if included {
                    errors.push(format!("shim {id:?}: ready for removal"));
                }
            }
        }
        if date(string(shim, &policy.ceiling)?)? < history.today {
            errors.push(format!("shim {id:?}: past ceiling"));
        }
        for path in collect_strings(array(shim, &policy.paths)?, &policy.paths)? {
            if !history.root.join(path).exists() {
                errors.push(format!("shim {id:?}: missing {path:?}"));
            }
        }
        if let Some(excludes) = shim.pointer(&policy.excludes).and_then(Value::as_array) {
            tracked.extend(collect_strings(excludes, &policy.excludes)?);
        }
        tracked.extend(
            word.find_iter(string(shim, &policy.replacement)?)
                .map(|part| part.as_str()),
        );
    }
    let manifest: Value = parse_json(&history.root.join(&policy.manifest))?;
    for exclude in collect_strings(
        array(&manifest, &policy.manifest_excludes)?,
        &policy.manifest_excludes,
    )? {
        if policy
            .tracked_prefixes
            .iter()
            .any(|prefix| exclude.starts_with(prefix))
            && !tracked.contains(exclude)
        {
            errors.push(format!("untracked exclusion {exclude:?}"));
        }
    }
    Ok(())
}

fn check_catalog(
    policy: &Policy,
    history: &History<'_>,
    dead: &BTreeSet<&str>,
    age: i64,
    errors: &mut Vec<String>,
) -> Result<()> {
    let patterns = globs(&policy.catalog.files)?;
    let exclusions = globs(&policy.catalog.excluded_files)?;
    let build_pattern = Regex::new(&policy.catalog.build_pattern)?;
    for file in files(history.root, &policy.catalog.directory)? {
        let relative = file.strip_prefix(&policy.catalog.directory)?;
        if !patterns.is_match(relative) || exclusions.is_match(relative) {
            continue;
        }
        let doc: Value = parse_json(&history.root.join(&file))?;
        let events = pointer(&doc, &policy.catalog.events)?
            .as_object()
            .context("expected event map")?;
        for (name, definition) in events {
            let location = format!("{}: event {name:?}", file.display());
            ensure!(definition.is_object(), "{location}: expected object");
            match definition.pointer(&policy.catalog.retired_build) {
                None if dead.contains(name.as_str()) => {
                    errors.push(format!("{location}: tombstoned"))
                }
                None if policy.catalog.retired_build.rsplit_once('/').is_some_and(
                    |(parent, _)| !parent.is_empty() && definition.pointer(parent).is_some(),
                ) =>
                {
                    errors.push(format!("{location}: invalid retirement"))
                }
                None => {}
                Some(version) => {
                    let Some(version) = version.as_str().filter(|s| build_pattern.is_match(s))
                    else {
                        errors.push(format!("{location}: invalid retired build"));
                        continue;
                    };
                    let tag = format!("{}{version}", policy.tag_prefix);
                    match history.tags.get(&tag).copied() {
                        None | Some(0) => errors.push(format!("{location}: missing {tag}")),
                        Some(build) if age >= policy.grace_days && build < history.floor => {
                            errors.push(format!("{location}: {tag} is below the build floor"))
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }
    Ok(())
}

fn check_usage(
    root: &Path,
    policy: &Usage,
    owners: &BTreeMap<&str, String>,
    errors: &mut Vec<String>,
) -> Result<()> {
    let sources = globs(&policy.files)?;
    let constant = Regex::new(&policy.constant)?;
    let invocation = Regex::new(&policy.invocation)?;
    ensure!(
        ["name", "key"].iter().all(|name| constant
            .capture_names()
            .any(|capture| capture == Some(name)))
            && ["method", "literal", "identifier"]
                .iter()
                .all(|name| invocation
                    .capture_names()
                    .any(|capture| capture == Some(name))),
        "usage patterns are missing required captures"
    );
    for file in files(root, &policy.directory)? {
        if !sources.is_match(file.strip_prefix(&policy.directory)?) {
            continue;
        }
        let src = read(&root.join(&file))?;
        let constants: BTreeMap<_, _> = constant
            .captures_iter(&src)
            .map(|capture| {
                Ok((
                    capture
                        .name("name")
                        .context("missing constant name")?
                        .as_str(),
                    capture
                        .name("key")
                        .context("missing constant key")?
                        .as_str(),
                ))
            })
            .collect::<Result<_>>()?;
        for call in invocation.captures_iter(&src) {
            let method = call
                .name("method")
                .context("missing method capture")?
                .as_str();
            let expected = policy
                .methods
                .get(method)
                .context("missing method policy")?;
            let key = call
                .name("literal")
                .map(|capture| capture.as_str())
                .or_else(|| {
                    call.name("identifier")
                        .and_then(|identifier| constants.get(identifier.as_str()).copied())
                });
            if let Some(key) = key.filter(|key| owners.get(key) != Some(expected)) {
                errors.push(format!("{}: {method}({key:?})", file.display()));
            }
        }
    }
    Ok(())
}

pub fn check(root: &Path, policy: &Path, today: Option<&str>) -> Result<()> {
    let policy: Policy = parse_toml(policy)?;
    ensure!(
        git(root, &["rev-parse", "--is-shallow-repository"])?.trim() == "false",
        "lifecycle: full Git history required"
    );
    let registry: Value = parse_json(&root.join(&policy.registry))?;
    let schema: Value = parse_json(&root.join(&policy.schema))?;
    let schema = jsonschema::validator_for(&schema).map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut errors: Vec<_> = schema
        .iter_errors(&registry)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    if !errors.is_empty() {
        return findings(errors, "");
    }

    let today = today.map_or_else(|| Ok(Utc::now().date_naive()), date)?;
    let mut retired = BTreeMap::new();
    let raw_retired = pointer(&registry, &policy.retired_keys)?
        .as_object()
        .context("expected retired keys object")?;
    for (group, values) in raw_retired {
        let values = values.as_array().context("expected retired keys array")?;
        let names = collect_strings(values, group)?;
        if names.len() != values.len() {
            errors.push(format!("retired group {group:?}: duplicate key"));
        }
        retired.insert(group.as_str(), names);
    }
    let floor = pointer(&registry, &policy.floor_build)?
        .as_u64()
        .context("invalid build floor")?;
    let age = registry
        .pointer(&policy.floor_updated)
        .map_or(Ok(policy.grace_days), |value| {
            Ok::<_, anyhow::Error>(
                (today - date(value.as_str().context("invalid floor update")?)?).num_days(),
            )
        })?;
    if age < 0 {
        errors.push("build floor update is in the future".into());
    }
    let owners = check_groups(&registry, &policy, &retired, today, &mut errors)?;
    let tags = tag_builds(root, &policy.tag_prefix)?;
    let history = History {
        root,
        today,
        floor,
        tags: &tags,
    };
    check_shims(&registry, &retired, &policy.shims, &history, &mut errors)?;
    check_catalog(
        &policy,
        &history,
        retired
            .get(policy.catalog.retired_group.as_str())
            .context("missing retired event group")?,
        age,
        &mut errors,
    )?;
    check_usage(root, &policy.usage, &owners, &mut errors)?;
    findings(
        errors,
        format_args!("Lifecycle registry valid (floorBuild={floor})."),
    )
}
