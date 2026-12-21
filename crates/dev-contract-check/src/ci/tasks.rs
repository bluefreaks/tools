use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::Deserialize;

use crate::{files, files_to_depth, globs, parse_toml, read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    directory: PathBuf,
    verify_files: Vec<String>,
    verify_prefix: String,
    ci_tag_prefix: String,
    fast_tag: String,
    fast_locks: BTreeSet<String>,
    fast_dependencies: BTreeSet<String>,
    solitary_lock: String,
    timeout: String,
    process_margin_seconds: u64,
    ambiguous_sources: Vec<String>,
    whole_tree_tasks: BTreeSet<String>,
    roots: Roots,
    hooks: Hooks,
    roles: Roles,
    dart: Dart,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Roots {
    config: PathBuf,
    min_lock_timeout: String,
    required_locks: Vec<String>,
    cache_token: String,
    hygiene_file: PathBuf,
    hygiene_task: String,
    hygiene_sources: Vec<String>,
    test_config: PathBuf,
    min_teardown_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hooks {
    config: PathBuf,
    allow_always: BTreeSet<String>,
    require_serial: Vec<String>,
    require_unscoped: String,
    direct_entry: Vec<String>,
    push_hook: String,
    push_tag: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Roles {
    config: PathBuf,
    role_prefix: String,
    roles: Vec<String>,
    exempt_from_limit: BTreeSet<String>,
    statement_limit: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dart {
    directory: PathBuf,
    fallback_workspace: Vec<String>,
}

#[derive(Deserialize, Default)]
struct Task {
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default)]
    lock: Strings,
    #[serde(default)]
    depends: Strings,
    timeout: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Strings {
    One(String),
    Many(Vec<String>),
}

impl Default for Strings {
    fn default() -> Self {
        Self::Many(Vec::new())
    }
}

impl Strings {
    fn as_slice(&self) -> &[String] {
        match self {
            Self::One(one) => std::slice::from_ref(one),
            Self::Many(many) => many,
        }
    }
}

#[derive(Deserialize)]
struct HookFile {
    repos: Vec<HookRepo>,
}

#[derive(Deserialize)]
struct HookRepo {
    #[serde(default)]
    hooks: Vec<Hook>,
}

#[derive(Deserialize)]
struct Hook {
    id: String,
    entry: Option<String>,
    files: Option<toml::Value>,
    pass_filenames: Option<bool>,
    require_serial: Option<bool>,
    always_run: Option<bool>,
    #[serde(default)]
    stages: Vec<String>,
}

#[derive(Deserialize)]
struct MiseSettings {
    settings: Settings,
    #[serde(default)]
    env: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize)]
struct Settings {
    task: TaskSettings,
}

#[derive(Deserialize)]
struct TaskSettings {
    lock_timeout: String,
    lock_pools: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize)]
struct Pubspec {
    workspace: Option<Vec<String>>,
}

pub(super) struct Verify {
    pub(super) file: PathBuf,
    pub(super) name: String,
    pub(super) tags: Vec<String>,
}

fn duration(raw: &str) -> Result<Duration> {
    let syntax = Regex::new(r"^(?:\d+(?:min|ms|s|m|h))+$")?;
    ensure!(syntax.is_match(raw), "bad timeout {raw:?}");
    humantime::parse_duration(raw).context("bad timeout")
}

fn metadata(
    task: &Task,
    label: &str,
    verify: bool,
    policy: &Policy,
    errors: &mut Vec<String>,
) -> Result<Option<Duration>> {
    let locks = task.lock.as_slice();
    if locks.len() > 1 && locks.contains(&policy.solitary_lock) {
        errors.push(format!(
            "{label}: {} must be the only lock",
            policy.solitary_lock
        ));
    }
    if locks.windows(2).any(|pair| pair[0] >= pair[1]) {
        errors.push(format!("{label}: unsorted lock"));
    }
    let timeout = task
        .timeout
        .as_deref()
        .map(duration)
        .transpose()
        .with_context(|| label.to_owned())?;
    if timeout.is_some_and(|time| time != duration(&policy.timeout).expect("validated timeout")) {
        errors.push(format!("{label}: timeout != {}", policy.timeout));
    }
    if verify {
        if task.tags.contains(&policy.fast_tag) {
            if locks.iter().any(|lock| policy.fast_locks.contains(lock)) {
                errors.push(format!("{label}: {} lock", policy.fast_tag));
            }
            if task
                .depends
                .as_slice()
                .iter()
                .any(|dep| policy.fast_dependencies.contains(dep))
            {
                errors.push(format!("{label}: {} dependency", policy.fast_tag));
            }
        }
        if !policy
            .whole_tree_tasks
            .contains(label.rsplit_once(' ').map_or(label, |(_, name)| name))
        {
            for source in &policy.ambiguous_sources {
                if task.sources.contains(source) && !task.sources.contains(&format!("!*/{source}"))
                {
                    errors.push(format!("{label}: bare source {source}"));
                }
            }
        }
    }
    Ok(timeout)
}

fn commands(
    source: &str,
    label: &str,
    timeout: Option<Duration>,
    margin: Duration,
    errors: &mut Vec<String>,
) -> Result<()> {
    let continued = Regex::new(r"\\\r?\n[ \t]*")?;
    let source = continued.replace_all(source, " ");
    let process_timeout = Regex::new(r#"--process-timeout(?:=|[ \t]+)["']?([^\s"';&|]*)"#)?;
    for line in source.lines() {
        if line.contains("--report-on-process-timeout")
            && (!line.contains("--report-exclude-env") || !line.contains("--report-dir"))
        {
            errors.push(format!("{label}: report flags"));
        }
        for capture in process_timeout.captures_iter(line) {
            let process = duration(&capture[1]).with_context(|| label.to_owned())?;
            match timeout {
                None => errors.push(format!("{label}: --process-timeout needs timeout")),
                Some(timeout) if timeout.saturating_sub(process) < margin || process > timeout => {
                    errors.push(format!("{label}: timeout margin <{}s", margin.as_secs()))
                }
                Some(_) => {}
            }
        }
    }
    let sequential = Regex::new(
        r"\bmise\s+run\b[^\n;|&]*\b(?:verify|generate):[\w-]+[ \t]+(?:verify|generate):[\w-]+",
    )?;
    if sequential.is_match(&source) {
        errors.push(format!(r#"{label}: use ":::""#));
    }
    Ok(())
}

fn check_roots(root: &Path, policy: &Roots, errors: &mut Vec<String>) -> Result<()> {
    let config: MiseSettings = parse_toml(&root.join(&policy.config))?;
    if duration(&config.settings.task.lock_timeout)? < duration(&policy.min_lock_timeout)? {
        errors.push(format!(
            "{}: lock_timeout < {}",
            policy.config.display(),
            policy.min_lock_timeout
        ));
    }
    for lock in &policy.required_locks {
        if !config.settings.task.lock_pools.contains_key(lock) {
            errors.push(format!("{}: missing lock {lock}", policy.config.display()));
        }
    }
    if config
        .env
        .get("NODE_COMPILE_CACHE")
        .is_some_and(|v| !v.as_str().is_some_and(|s| s.contains(&policy.cache_token)))
    {
        errors.push(format!("{}: NODE_COMPILE_CACHE", policy.config.display()));
    }
    let hygiene: BTreeMap<String, Task> = parse_toml(&root.join(&policy.hygiene_file))?;
    let sources = &hygiene
        .get(&policy.hygiene_task)
        .context("missing task for hygiene")?
        .sources;
    for required in &policy.hygiene_sources {
        if !sources.contains(required) {
            errors.push(format!(
                "{}: missing source {required}",
                policy.hygiene_file.display()
            ));
        }
    }
    let test = read(&root.join(&policy.test_config))?;
    let test = test
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    if Regex::new(r"(?s)execArgv.*?--process-timeout")?.is_match(&test) {
        errors.push(format!("{}: worker execArgv", policy.test_config.display()));
    }
    let teardown = Regex::new(r"teardownTimeout:\s*([\d_]+)")?;
    let millis = teardown
        .captures(&test)
        .map(|caps| caps[1].replace('_', "").parse::<u64>())
        .transpose()?;
    if millis.is_none_or(|millis| millis < policy.min_teardown_ms) {
        errors.push(format!(
            "{}: teardownTimeout < {}ms",
            policy.test_config.display(),
            policy.min_teardown_ms
        ));
    }
    Ok(())
}

fn check_roles(root: &Path, policy: &Roles, errors: &mut Vec<String>) -> Result<()> {
    let text = read(&root.join(&policy.config))?;
    let text = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    let roles = Regex::new(&format!(
        r"\(\s*'({}[a-z]+)'\s*,\s*'([a-z_]+)'\s*,\s*'([^']+)'\s*\)",
        regex::escape(&policy.role_prefix)
    ))?;
    let mut settings = BTreeMap::<String, BTreeMap<String, Duration>>::new();
    for caps in roles.captures_iter(&text) {
        let value = duration(&caps[3]).with_context(|| format!("{}.{}", &caps[1], &caps[2]))?;
        settings
            .entry(caps[1].to_owned())
            .or_default()
            .insert(caps[2].to_owned(), value);
    }
    let limit = duration(&policy.statement_limit)?;
    for role in &policy.roles {
        let full = format!("{}{role}", policy.role_prefix);
        let Some(setting) = settings.get(&full) else {
            errors.push(format!("{}: missing {full}", policy.config.display()));
            continue;
        };
        let [Some(statement), Some(lock), Some(idle), Some(transaction)] = [
            "statement_timeout",
            "lock_timeout",
            "idle_in_transaction_session_timeout",
            "transaction_timeout",
        ]
        .map(|key| setting.get(key)) else {
            errors.push(format!("{full}: missing timeout"));
            continue;
        };
        if !policy.exempt_from_limit.contains(role) && *statement >= limit {
            errors.push(format!(
                "{full}: statement timeout >= {}",
                policy.statement_limit
            ));
        }
        if lock >= statement {
            errors.push(format!("{full}: lock timeout >= statement timeout"));
        }
        if statement > transaction || idle > transaction {
            errors.push(format!(
                "{full}: statement or idle timeout > transaction timeout"
            ));
        }
    }
    Ok(())
}

fn check_hooks(root: &Path, policy: &Hooks, errors: &mut Vec<String>) -> Result<()> {
    let config: HookFile = parse_toml(&root.join(&policy.config))?;
    let mut by_id = BTreeMap::new();
    let forced = Regex::new(r"\bmise\s+run\b")?;
    let timeout = Regex::new(r"\b--timeout\b|(?:^|\s)--timeout\b")?;
    for hook in config.repos.into_iter().flat_map(|repo| repo.hooks) {
        let entry = hook.entry.as_deref().unwrap_or_default();
        if hook.always_run == Some(true) && !policy.allow_always.contains(&hook.id) {
            errors.push(format!("{}: always_run", hook.id));
        }
        if timeout.is_match(entry) {
            errors.push(format!("{}: --timeout", hook.id));
        }
        if policy.direct_entry.contains(&hook.id) && forced.is_match(entry) {
            errors.push(format!("{}: hook uses mise run", hook.id));
        }
        by_id.insert(hook.id.clone(), hook);
    }
    for id in &policy.require_serial {
        if !by_id
            .get(id)
            .is_some_and(|hook| hook.require_serial == Some(true))
        {
            errors.push(format!("{id}: require_serial"));
        }
    }
    if let Some(unscoped) = by_id.get(&policy.require_unscoped) {
        if unscoped.files.is_some() || unscoped.pass_filenames == Some(false) {
            errors.push(format!(
                "{}: expected an unscoped filename hook",
                policy.require_unscoped
            ));
        }
    } else {
        errors.push(format!("missing {} hook", policy.require_unscoped));
    }
    let option = Regex::new(&format!(r"--tag\s+{}\b", regex::escape(&policy.push_tag)))?;
    let affected = Regex::new(r"--affected\b")?;
    if !by_id.get(&policy.push_hook).is_some_and(|hook| {
        hook.stages.iter().any(|stage| stage == "pre-push")
            && hook
                .entry
                .as_deref()
                .is_some_and(|entry| affected.is_match(entry) && option.is_match(entry))
    }) {
        errors.push(format!(
            "{}: expected pre-push, --affected and --tag {}",
            policy.push_hook, policy.push_tag
        ));
    }
    Ok(())
}

fn check_dart(root: &Path, policy: &Dart, errors: &mut Vec<String>) -> Result<()> {
    let directory = root.join(&policy.directory);
    let pubspec = directory.join("pubspec.yaml");
    let pubspec: Pubspec = yaml_serde::from_str(&read(&pubspec)?)
        .with_context(|| format!("parsing {}", pubspec.display()))?;
    let patterns = pubspec
        .workspace
        .as_ref()
        .unwrap_or(&policy.fallback_workspace);
    let paths = globs(
        &patterns
            .iter()
            .map(|p| format!("{}/pubspec.yaml", p.trim_end_matches('/')))
            .collect::<Vec<_>>(),
    )?;
    let depth = patterns
        .iter()
        .map(|pattern| {
            if pattern.split('/').any(|part| part == "**") {
                usize::MAX
            } else {
                pattern.trim_end_matches('/').split('/').count() + 1
            }
        })
        .max()
        .unwrap_or(0);
    let files = files_to_depth(root, &policy.directory, depth)?;
    let shared = directory.join("dart_test.yaml").canonicalize()?;
    for pubspec in files {
        if !paths.is_match(pubspec.strip_prefix(&policy.directory)?) {
            continue;
        }
        let pkg = pubspec.parent().context("pubspec missing parent")?;
        if !root.join(pkg).join("test").exists() {
            continue;
        }
        let config = pkg.join("dart_test.yaml");
        let config_path = root.join(&config);
        let included = if config_path.is_file() {
            let yaml: yaml_serde::Value = yaml_serde::from_str(&read(&config_path)?)?;
            yaml.get("include")
                .and_then(yaml_serde::Value::as_str)
                .and_then(|rel| root.join(pkg).join(rel).canonicalize().ok())
                .is_some_and(|path| path == shared)
        } else {
            false
        };
        if !included {
            errors.push(format!("{}: include", config.display()));
        }
    }
    Ok(())
}

pub(super) fn check(root: &Path, policy: &Policy, errors: &mut Vec<String>) -> Result<Vec<Verify>> {
    duration(&policy.timeout)?;
    let margin = Duration::from_secs(policy.process_margin_seconds);
    let verify_files = globs(&policy.verify_files)?;
    let prohibited = Regex::new(
        r#"(?:^|["';&|\s])set\s+-[a-zA-Z]*m\b|\bsetsid\b|\bmkdir\b[^\n]*\.lock\b|["']!\.git/\*\*["']"#,
    )?;
    let mut verify = Vec::new();
    for file in files(root, &policy.directory)? {
        let label = file.display().to_string();
        let source = read(&root.join(&file))?;
        let source = source
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                !line.starts_with('#') || line.starts_with("#MISE ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(banned) = prohibited.find(&source) {
            errors.push(format!("{label}: forbidden {:?}", banned.as_str().trim()));
        }
        if file.extension().is_some_and(|ext| ext == "toml") {
            let tasks: BTreeMap<String, toml::Value> = parse_toml(&root.join(&file))?;
            for (name, value) in tasks {
                let label = format!("{label} {name}");
                let task: Task = value
                    .clone()
                    .try_into()
                    .with_context(|| format!("parsing {label}"))?;
                let is_verify =
                    verify_files.is_match(&file) && name.starts_with(&policy.verify_prefix);
                let timeout = metadata(&task, &label, is_verify, policy, errors)?;
                for key in ["run", "run_windows"] {
                    if let Some(run) = value.get(key) {
                        if let Some(command) = run.as_str() {
                            commands(command, &label, timeout, margin, errors)?;
                        } else if let Some(group) = run.as_array() {
                            for command in group.iter().filter_map(toml::Value::as_str) {
                                commands(command, &label, timeout, margin, errors)?;
                            }
                        }
                    }
                }
                if is_verify {
                    verify.push(Verify {
                        file: file.clone(),
                        name,
                        tags: task
                            .tags
                            .into_iter()
                            .filter(|tag| tag.starts_with(&policy.ci_tag_prefix))
                            .collect(),
                    });
                }
            }
        } else {
            let directives = source
                .lines()
                .filter_map(|line| line.strip_prefix("#MISE "))
                .collect::<Vec<_>>()
                .join("\n");
            let task: Task = toml::from_str(&directives)
                .with_context(|| format!("parsing metadata in {label}"))?;
            let timeout = metadata(&task, &label, false, policy, errors)?;
            commands(&source, &label, timeout, margin, errors)?;
        }
    }
    check_roots(root, &policy.roots, errors)?;
    check_hooks(root, &policy.hooks, errors)?;
    check_roles(root, &policy.roles, errors)?;
    check_dart(root, &policy.dart, errors)?;
    Ok(verify)
}
