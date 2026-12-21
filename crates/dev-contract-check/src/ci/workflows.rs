use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::Deserialize;
use yaml_rust2::{
    parser::{Event, MarkedEventReceiver, Parser},
    scanner::Marker,
};
use yaml_serde::{Mapping, Value};

use super::{Selector, tasks::Verify};
use crate::{files, globs, read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    directory: PathBuf,
    action_directory: PathBuf,
    action_files: Vec<String>,
    source_directories: Vec<PathBuf>,
    source_files: Vec<String>,
    ci: PathBuf,
    changes_job: String,
    status_job: String,
    minimal_checkout_job: String,
    setup_action: String,
    selector_command: String,
    tag_prefix: String,
    verify_prefix: String,
    max_inline_jobs: usize,
    timeout_minutes: BTreeSet<u64>,
    mobile_build: Vec<PathBuf>,
    mobile_delivery: Vec<PathBuf>,
    restricted_runner: String,
    restricted_runner_job: String,
    runner_exceptions: BTreeMap<PathBuf, String>,
    runner_pairs: Vec<[String; 2]>,
    wif: Vec<PathBuf>,
    queued: Vec<PathBuf>,
}

#[derive(Deserialize)]
struct Workflow {
    on: Value,
    concurrency: Option<Value>,
    jobs: BTreeMap<String, Job>,
    permissions: Option<Permissions>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Job {
    runs_on: Option<Value>,
    concurrency: Option<Value>,
    permissions: Option<Permissions>,
    secrets: Option<Value>,
    uses: Option<String>,
    with: Option<Mapping>,
    #[serde(default)]
    needs: Needs,
    steps: Option<Vec<Step>>,
}

#[derive(Deserialize)]
struct Step {
    uses: Option<String>,
    run: Option<String>,
    with: Option<Mapping>,
}

#[derive(Deserialize, Default)]
#[serde(untagged)]
enum Needs {
    Name(String),
    Names(Vec<String>),
    #[default]
    Absent,
}

impl Needs {
    fn names(&self) -> &[String] {
        match self {
            Self::Name(name) => std::slice::from_ref(name),
            Self::Names(names) => names,
            Self::Absent => &[],
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Access {
    None,
    Read,
    Write,
}

impl Access {
    fn level(&self) -> u8 {
        match self {
            Self::None => 0,
            Self::Read => 1,
            Self::Write => 2,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Permissions {
    Scoped(BTreeMap<String, Access>),
    All(AllAccess),
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum AllAccess {
    ReadAll,
    WriteAll,
}

impl Permissions {
    fn level(&self, scope: &str) -> u8 {
        match self {
            Self::Scoped(scopes) => scopes.get(scope).map_or(0, Access::level),
            Self::All(AllAccess::ReadAll) => {
                if scope == "id-token" {
                    0
                } else {
                    1
                }
            }
            Self::All(AllAccess::WriteAll) => 2,
        }
    }
}

#[derive(Deserialize)]
struct Declaration {
    required: Option<bool>,
}

#[derive(Deserialize, Default)]
struct Call {
    #[serde(default)]
    inputs: BTreeMap<String, Option<Declaration>>,
    #[serde(default)]
    secrets: BTreeMap<String, Option<Declaration>>,
}

fn events(value: &Value) -> Vec<&str> {
    if let Some(map) = value.as_mapping() {
        map.keys().filter_map(Value::as_str).collect()
    } else if let Some(array) = value.as_sequence() {
        array.iter().filter_map(Value::as_str).collect()
    } else {
        value.as_str().into_iter().collect()
    }
}

fn call(workflow: &Workflow) -> Result<Option<Call>> {
    match workflow.on.get("workflow_call") {
        Some(Value::Null) => Ok(Some(Call::default())),
        Some(declaration) => Ok(Some(yaml_serde::from_value(declaration.clone())?)),
        None if events(&workflow.on).contains(&"workflow_call") => Ok(Some(Call::default())),
        None => Ok(None),
    }
}

fn local(usage: &str) -> Option<&Path> {
    let (sigil, path) = usage.split_at_checked(2)?;
    ((sigil == "./" || sigil == "$/") && path.starts_with(".github/workflows/"))
        .then(|| Path::new(path))
}

fn check_keys(
    label: &str,
    kind: &str,
    decl: &BTreeMap<String, Option<Declaration>>,
    supplied: Option<&Mapping>,
    errors: &mut Vec<String>,
) {
    if let Some(supplied) = supplied {
        for key in supplied.keys() {
            if !key.as_str().is_some_and(|key| decl.contains_key(key)) {
                errors.push(format!("{label}: undeclared {kind} {key:?}"));
            }
        }
    }
    for (key, declaration) in decl {
        if declaration
            .as_ref()
            .is_some_and(|d| d.required == Some(true))
            && !supplied.is_some_and(|map| map.contains_key(key.as_str()))
        {
            errors.push(format!("{label}: missing {kind} {key}"));
        }
    }
}

fn collect_permissions<'a>(
    workflows: &'a BTreeMap<PathBuf, Workflow>,
    path: &Path,
    visited: &mut BTreeSet<PathBuf>,
    required: &mut Vec<&'a Permissions>,
) {
    let Some(doc) = workflows.get(path) else {
        return;
    };
    if !visited.insert(path.to_path_buf()) {
        return;
    }
    required.extend(doc.permissions.iter());
    for job in doc.jobs.values() {
        required.extend(job.permissions.iter());
        if let Some(target) = job.uses.as_deref().and_then(local) {
            collect_permissions(workflows, target, visited, required);
        }
    }
}

fn scopes(required: &[&Permissions]) -> BTreeSet<String> {
    let mut scopes = BTreeSet::new();
    for permission in required {
        match permission {
            Permissions::Scoped(values) => scopes.extend(values.keys().cloned()),
            Permissions::All(_) => scopes.extend(
                [
                    "actions",
                    "artifact-metadata",
                    "attestations",
                    "checks",
                    "contents",
                    "deployments",
                    "discussions",
                    "id-token",
                    "issues",
                    "models",
                    "packages",
                    "pages",
                    "pull-requests",
                    "security-events",
                    "statuses",
                ]
                .into_iter()
                .map(str::to_owned),
            ),
        }
    }
    scopes
}

fn check_calls(workflows: &BTreeMap<PathBuf, Workflow>, errors: &mut Vec<String>) -> Result<()> {
    for (path, caller) in workflows {
        for (job_name, job) in &caller.jobs {
            let Some(target) = job.uses.as_deref().and_then(local) else {
                continue;
            };
            let label = format!("{}:{job_name} -> {}", path.display(), target.display());
            let Some(reusable) = workflows.get(target) else {
                errors.push(format!("{label}: missing workflow"));
                continue;
            };
            let Some(contract) = call(reusable)? else {
                errors.push(format!("{label}: no workflow_call"));
                continue;
            };
            check_keys(&label, "input", &contract.inputs, job.with.as_ref(), errors);
            if job.secrets.as_ref().and_then(Value::as_str) != Some("inherit") {
                let passed = job
                    .secrets
                    .as_ref()
                    .map(|value| {
                        value
                            .as_mapping()
                            .context("secrets needs mapping or inherit")
                    })
                    .transpose()?;
                check_keys(&label, "secret", &contract.secrets, passed, errors);
            }
            let granted = job.permissions.as_ref().or(caller.permissions.as_ref());
            let mut required = Vec::new();
            collect_permissions(workflows, target, &mut BTreeSet::new(), &mut required);
            for scope in scopes(&required) {
                let level = required
                    .iter()
                    .map(|permission| permission.level(&scope))
                    .max()
                    .unwrap_or(0);
                if granted.map_or(0, |grant| grant.level(&scope)) < level {
                    let access = if level == 1 { "read" } else { "write" };
                    errors.push(format!("{label}: needs {scope}:{access}"));
                }
            }
        }
    }
    Ok(())
}

fn check_runners(
    policy: &Policy,
    workflows: &BTreeMap<PathBuf, Workflow>,
    errors: &mut Vec<String>,
) -> Result<()> {
    let restricted = Regex::new(&policy.restricted_runner)?;
    let mobile: Vec<_> = policy
        .mobile_build
        .iter()
        .chain(&policy.mobile_delivery)
        .collect();
    for (path, doc) in workflows {
        let file = path.display();
        let events = events(&doc.on);
        if mobile.contains(&path) && events != ["workflow_call"] {
            errors.push(format!("{file}: mobile jobs require workflow_call only"));
        }
        for (name, job) in &doc.jobs {
            let vals: Vec<_> = match &job.runs_on {
                None => Vec::new(),
                Some(Value::String(value)) => vec![value.as_str()],
                Some(Value::Sequence(values)) => values.iter().filter_map(Value::as_str).collect(),
                Some(Value::Mapping(values)) => values
                    .values()
                    .flat_map(|value| {
                        if let Some(list) = value.as_sequence() {
                            list.iter().filter_map(Value::as_str).collect()
                        } else {
                            value.as_str().into_iter().collect::<Vec<_>>()
                        }
                    })
                    .collect(),
                _ => anyhow::bail!("{file}:{name}: invalid runs-on"),
            };
            for runner in vals {
                let exception = policy.runner_exceptions.get(path).is_some_and(|when| {
                    policy.runner_pairs.iter().any(|[temporary, standard]| {
                        runner == format!("${{{{ {when} && '{temporary}' || '{standard}' }}}}")
                    })
                });
                if !exception
                    && (runner.contains("${{")
                        || (restricted.is_match(runner)
                            && !(policy.mobile_build.contains(path)
                                && name == &policy.restricted_runner_job)))
                {
                    errors.push(format!("{file}:{name}: restricted runner {runner:?}"));
                }
            }
            let target = job
                .uses
                .as_deref()
                .and_then(|usage| usage.split('@').next());
            if target.is_some_and(|target| {
                mobile
                    .iter()
                    .any(|mobile| target.ends_with(&mobile.to_string_lossy()[..]))
            }) && events != ["workflow_dispatch"]
            {
                errors.push(format!(
                    "{file}:{name}: mobile delivery requires workflow_dispatch only"
                ));
            }
        }
    }
    Ok(())
}

fn selected_tools(raw: &str, allow_forward: bool) -> Result<Vec<String>> {
    let raw = raw.trim();
    ensure!(!raw.is_empty(), "names no mise tools");
    if !raw.contains("${{") {
        return Ok(raw.split_whitespace().map(str::to_owned).collect());
    }
    let expression = Regex::new(r"\$\{\{(.*?)\}\}")?;
    let literals = Regex::new(r#"'(?:''|[^'])*'|"(?:""|[^"])*""#)?;
    let function = Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]*\s*\([^()]*\)")?;
    let comparisons = Regex::new(r"\x00\d+\x00\s*(?:==|!=)|(?:==|!=)\s*\x00\d+\x00")?;
    let forward = Regex::new(r"^inputs\.[A-Za-z0-9_-]+$")?;
    let marker = Regex::new(r"\x00(\d+)\x00")?;
    let mut tools = Vec::new();
    let mut rest = String::new();
    let mut end = 0;
    for capture in expression.captures_iter(raw) {
        let full = capture.get(0).context("missing expression")?;
        rest.push_str(&raw[end..full.start()]);
        rest.push(' ');
        end = full.end();
        let body = capture[1].trim();
        if allow_forward && forward.is_match(body) {
            continue;
        }
        let mut values = Vec::new();
        let mut opaque = literals
            .replace_all(body, |capture: &regex::Captures<'_>| {
                values.push(capture[0][1..capture[0].len() - 1].to_owned());
                format!("\0{}\0", values.len() - 1)
            })
            .into_owned();
        while function.is_match(&opaque) {
            opaque = function.replace_all(&opaque, " ").into_owned();
        }
        let remaining = comparisons.replace_all(&opaque, " ");
        let tail = remaining
            .rsplit("||")
            .next()
            .unwrap_or_default()
            .rsplit("&&")
            .next()
            .unwrap_or_default()
            .trim_matches(|c: char| c.is_whitespace() || "(!)".contains(c));
        let mut choices = marker.captures_iter(&remaining).peekable();
        ensure!(
            choices.peek().is_some()
                && (tail.is_empty()
                    || marker
                        .find(tail)
                        .is_some_and(|matched| matched.as_str() == tail)),
            "opaque expression"
        );
        for choice in choices {
            tools.extend(
                values[choice[1].parse::<usize>()?]
                    .split_whitespace()
                    .filter(|s| allow_forward || !matches!(*s, "true" | "false"))
                    .map(str::to_owned),
            );
        }
    }
    rest.push_str(&raw[end..]);
    ensure!(!rest.contains("${{"), "opaque expression");
    tools.extend(rest.split_whitespace().map(str::to_owned));
    Ok(tools)
}

fn check_tool_values(
    value: &Value,
    root_only: bool,
    block: &BTreeSet<String>,
    decl: &BTreeSet<String>,
    forbidden: &BTreeSet<String>,
    path: &Path,
    errors: &mut Vec<String>,
) {
    if let Some(map) = value.as_mapping() {
        if let Some(with) = map.get("with").and_then(Value::as_mapping) {
            check_tools(with, block, decl, forbidden, path, errors);
        }
        if root_only {
            check_tools(map, block, decl, forbidden, path, errors);
        }
        for value in map.values() {
            check_tool_values(value, false, block, decl, forbidden, path, errors);
        }
    }
    if let Some(values) = value.as_sequence() {
        for value in values {
            check_tool_values(value, false, block, decl, forbidden, path, errors);
        }
    }
}

fn check_tools(
    map: &Mapping,
    block: &BTreeSet<String>,
    decl: &BTreeSet<String>,
    forbidden: &BTreeSet<String>,
    path: &Path,
    errors: &mut Vec<String>,
) {
    for key in ["tools", "install_args"] {
        if let Some(value) = map.get(key) {
            let raw = match value {
                Value::String(s) => Some(s.clone()),
                Value::Bool(b) => Some(b.to_string()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
            if block.contains(key) {
                errors.push(format!("{}: {key}: block scalar", path.display()));
                continue;
            }
            match selected_tools(raw.as_deref().unwrap_or_default(), true) {
                Ok(tools) => {
                    for tool in tools {
                        if forbidden.contains(&tool) {
                            errors.push(format!("{}: {key}: {tool} forbidden", path.display()));
                        } else if !decl.contains(&tool) {
                            errors.push(format!("{}: {key}: {tool} undeclared", path.display()));
                        }
                    }
                }
                Err(err) => errors.push(format!("{}: {key}: {err:#}", path.display())),
            }
        }
    }
}

#[derive(Default)]
struct Aliases(Vec<String>);

impl MarkedEventReceiver for Aliases {
    fn on_event(&mut self, event: Event, marker: Marker) {
        let violation = match event {
            Event::Alias(_) => "YAML alias rejected",
            Event::MappingStart(id, _)
            | Event::SequenceStart(id, _)
            | Event::Scalar(_, _, id, _)
                if id != 0 =>
            {
                "YAML anchor rejected"
            }
            _ => return,
        };
        self.0.push(format!("{}: {violation}", marker.line()));
    }
}

fn check_ci_workflow(
    workflow: &Workflow,
    policy: &Policy,
    selector: &Selector,
    verify: &[Verify],
    errors: &mut Vec<String>,
) -> Result<()> {
    let count = workflow
        .jobs
        .values()
        .filter(|job| job.steps.is_some())
        .count();
    if count > policy.max_inline_jobs {
        errors.push(format!(
            "{} declares {count} inline jobs (max {})",
            policy.ci.display(),
            policy.max_inline_jobs
        ));
    }
    let changes = workflow
        .jobs
        .get(&policy.changes_job)
        .context("missing changes job")?;
    if !changes
        .steps
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|step| {
            step.run
                .as_deref()
                .is_some_and(|run| run.contains(&policy.selector_command))
        })
    {
        errors.push(format!(
            "{}: {} must run {}",
            policy.ci.display(),
            policy.changes_job,
            policy.selector_command
        ));
    }
    let all_tags: BTreeSet<_> = selector
        .outputs
        .values()
        .flatten()
        .chain(&selector.unconditional_tags)
        .cloned()
        .collect();
    let tag = Regex::new(&format!(
        r#"--tag(?:=|\s+)["']?({}[a-z0-9-]+)"#,
        regex::escape(&policy.tag_prefix)
    ))?;
    let task = Regex::new(&format!(
        r"(?P<name>{}[a-z0-9-]+)",
        regex::escape(&policy.verify_prefix)
    ))?;
    let mut used_tags = BTreeSet::new();
    let mut used_tasks = BTreeSet::new();
    for (id, job) in &workflow.jobs {
        for step in job.steps.as_deref().unwrap_or_default() {
            let uses = step.uses.as_deref().unwrap_or_default();
            let run = step.run.as_deref().unwrap_or_default();
            if id != &policy.changes_job && id != &policy.status_job {
                used_tags.extend(tag.captures_iter(run).map(|cap| cap[1].to_owned()));
                for capture in task.find_iter(run) {
                    let before = run[..capture.start()].chars().next_back();
                    let after = run[capture.end()..].chars().next();
                    let partial =
                        |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '-');
                    if !before.is_some_and(partial) && !after.is_some_and(partial) {
                        used_tasks.insert(capture.as_str().to_owned());
                    }
                }
            }
            if uses.contains(&policy.setup_action)
                && let Some(raw) = step
                    .with
                    .as_ref()
                    .and_then(|with| with.get("tools"))
                    .and_then(Value::as_str)
            {
                let tools = selected_tools(raw, false)?;
                for tool in tools {
                    if !selector.tool_tags.contains_key(&tool) {
                        errors.push(format!("job {id:?} tool {tool:?}"));
                    }
                }
            }
            if id == &policy.minimal_checkout_job
                && uses.starts_with("actions/checkout@")
                && step
                    .with
                    .as_ref()
                    .and_then(|with| with.get("filter"))
                    .and_then(Value::as_str)
                    != Some("blob:none")
            {
                errors.push(format!("job {id:?}: require filter: blob:none"));
            }
        }
    }
    let mut declared = BTreeSet::new();
    for entry in verify {
        declared.extend(entry.tags.iter().cloned());
        for tag in entry.tags.iter().filter(|tag| !all_tags.contains(*tag)) {
            errors.push(format!("{} tag {tag:?} missing from selector", entry.name));
        }
        if !used_tasks.contains(&entry.name)
            && !entry.tags.iter().any(|tag| used_tags.contains(tag))
        {
            errors.push(format!(
                "{:?} ({}) unwired",
                entry.name,
                entry.file.display()
            ));
        }
    }
    for tag in used_tags
        .union(&all_tags)
        .filter(|tag| !declared.contains(*tag))
    {
        errors.push(format!("CI tag without {}*: {tag}", policy.verify_prefix));
    }
    let status = workflow
        .jobs
        .get(&policy.status_job)
        .context("missing status-check job")?;
    let needs = status.needs.names();
    for name in workflow
        .jobs
        .keys()
        .filter(|name| *name != &policy.status_job && !needs.contains(*name))
    {
        errors.push(format!("{} missing {name}", policy.status_job));
    }
    for name in needs
        .iter()
        .filter(|name| !workflow.jobs.contains_key(*name))
    {
        errors.push(format!("{} unknown {name}", policy.status_job));
    }
    Ok(())
}

pub(super) fn check(
    root: &Path,
    policy: &Policy,
    forbidden: &BTreeSet<String>,
    declared: &BTreeSet<String>,
    selector: &Selector,
    verify: &[Verify],
    errors: &mut Vec<String>,
) -> Result<()> {
    let mut workflows = BTreeMap::new();
    let block = Regex::new(r"(?m)^\s*(tools|install_args):\s*[|>]")?;
    let timeout = Regex::new(r"(?m)^\s+timeout-minutes:[ \t]*(\d+)")?;
    let action_files = globs(&policy.action_files)?;
    for (file, action) in files(root, &policy.directory)?
        .into_iter()
        .map(|file| (file, false))
        .chain(
            files(root, &policy.action_directory)?
                .into_iter()
                .map(|file| (file, true)),
        )
    {
        if !file
            .extension()
            .is_some_and(|ext| ext == "yml" || ext == "yaml")
        {
            continue;
        }
        let source = read(&root.join(&file))?;
        let block_keys = block
            .captures_iter(&source)
            .map(|cap| cap[1].to_owned())
            .collect();
        let value: Value =
            yaml_serde::from_str(&source).with_context(|| format!("parsing {}", file.display()))?;
        let root_only =
            value.is_mapping() && value.get("jobs").is_none() && value.get("runs").is_none();
        check_tool_values(
            &value,
            root_only,
            &block_keys,
            declared,
            forbidden,
            &file,
            errors,
        );
        if action {
            if action_files.is_match(&file) {
                let mut aliases = Aliases::default();
                Parser::new_from_str(&source).load(&mut aliases, true)?;
                errors.extend(
                    aliases
                        .0
                        .into_iter()
                        .map(|error| format!("{}:{error}", file.display())),
                );
            }
            continue;
        }
        for capture in timeout.captures_iter(&source) {
            let value = capture[1].parse::<u64>()?;
            if !policy.timeout_minutes.contains(&value) {
                errors.push(format!("{}: timeout-minutes {value}", file.display()));
            }
        }
        let workflow: Workflow = yaml_serde::from_value(value)
            .with_context(|| format!("parsing workflow {}", file.display()))?;
        ensure!(
            !events(&workflow.on).is_empty(),
            "{}: empty workflow trigger",
            file.display()
        );
        workflows.insert(file, workflow);
    }
    let parse = Regex::new(
        r#"(?s)(?:gh\s+api|"gh",\s*\[).{0,400}?--paginate.{0,200}?(?:\]|\n\n|\|\s*jq)"#,
    )?;
    let source_files = globs(&policy.source_files)?;
    for dir in &policy.source_directories {
        for file in files(root, dir)? {
            if source_files.is_match(&file)
                && parse.find_iter(&read(&root.join(&file))?).any(|item| {
                    let text = item.as_str();
                    !text.contains("--slurp") && !text.contains("--jq")
                })
            {
                errors.push(format!("{}: --paginate needs --slurp/--jq", file.display()));
            }
        }
    }

    check_runners(policy, &workflows, errors)?;
    check_calls(&workflows, errors)?;
    for edge in &policy.wif {
        let wire = workflows
            .get(edge)
            .with_context(|| format!("{}: WIF workflow missing", edge.display()))?;
        if call(wire)?.is_none() {
            errors.push(format!("{}: WIF lacks workflow_call", edge.display()));
        }
        let mut scopes = Vec::new();
        collect_permissions(&workflows, edge, &mut BTreeSet::new(), &mut scopes);
        if !scopes
            .into_iter()
            .any(|permission| permission.level("id-token") == 2)
        {
            errors.push(format!("{}: WIF lacks id-token: write", edge.display()));
        }
    }
    for path in &policy.queued {
        let workflow = workflows
            .get(path)
            .with_context(|| format!("{}: queued workflow missing", path.display()))?;
        let has_queue = workflow
            .concurrency
            .iter()
            .chain(
                workflow
                    .jobs
                    .values()
                    .filter_map(|job| job.concurrency.as_ref()),
            )
            .any(|concurrency| concurrency.get("queue").and_then(Value::as_str) == Some("max"));
        if !has_queue {
            errors.push(format!("{}: need queue: max", path.display()));
        }
    }
    let ci = workflows
        .get(&policy.ci)
        .with_context(|| format!("missing {}", policy.ci.display()))?;
    check_ci_workflow(ci, policy, selector, verify, errors)
}

#[cfg(test)]
mod tests {
    use super::selected_tools;

    #[test]
    fn keeps_literal_tools_and_branch_alternatives() -> anyhow::Result<()> {
        let tools = selected_tools(
            "git ${{ (inputs.cache == 'yes' || contains(inputs.mode, 'test')) && 'node pnpm' || 'python' }}",
            false,
        )?;
        assert_eq!(tools, ["node", "pnpm", "python", "git"]);
        Ok(())
    }

    #[test]
    fn allows_forwarded_tools_only_for_action_inputs() -> anyhow::Result<()> {
        assert!(selected_tools("${{ inputs.tools }}", true)?.is_empty());
        assert!(selected_tools("${{ inputs.tools }}", false).is_err());
        Ok(())
    }

    #[test]
    fn rejects_opaque_tool_values() {
        assert!(selected_tools("${{ env.TOOLS }}", true).is_err());
        assert!(selected_tools("${{ inputs.ok && 'node' || env.TOOLS }}", true).is_err());
    }
}
