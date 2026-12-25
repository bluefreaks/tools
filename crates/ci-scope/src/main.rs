use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use serde::Deserialize;

#[derive(Parser)]
#[command(about = "Select CI outputs from Git changes and caller-defined policy")]
struct Args {
    mode: Mode,
    #[arg(long)]
    config: PathBuf,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long, value_parser = parse_sha)]
    base: String,
    #[arg(long, value_parser = parse_sha)]
    head: String,
    #[arg(long)]
    json: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Workflow,
    Native,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    task_selector: String,
    full_output: String,
    full_paths: Vec<String>,
    tool_config_paths: Vec<String>,
    /// Release assets that map each command of a GitHub-released tool to a hash of its inputs.
    #[serde(default)]
    command_manifests: BTreeMap<String, String>,
    tool_tags: BTreeMap<String, ToolTags>,
    outputs: BTreeMap<String, Vec<String>>,
    full_outputs: BTreeMap<String, Vec<String>>,
    native: NativePolicy,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ToolTags {
    Full(Full),
    Tags(Vec<String>),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Full {
    Full,
}

#[derive(Deserialize)]
struct NativePolicy {
    shared_paths: Vec<String>,
    tool_config_paths: Vec<String>,
    shared_tools: Vec<String>,
    platforms: BTreeMap<String, Platform>,
}

#[derive(Deserialize)]
struct Platform {
    paths: Vec<String>,
    tools: Vec<String>,
}

#[derive(Deserialize)]
struct Task {
    name: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct Affected {
    tasks: Vec<AffectedTask>,
}

#[derive(Deserialize)]
struct AffectedTask {
    name: String,
    reasons: Vec<Reason>,
}

#[derive(Deserialize)]
struct Reason {
    #[serde(rename = "type")]
    kind: String,
    path: Option<String>,
}

type Flags = BTreeMap<String, bool>;

fn main() -> Result<()> {
    let args = Args::parse();
    let raw = fs::read(&args.config).with_context(|| format!("read {}", args.config.display()))?;
    let policy: Policy = serde_json::from_slice(&raw).context("invalid CI policy JSON")?;
    let flags = match args.mode {
        Mode::Workflow => workflow(&args, &policy)?,
        Mode::Native => native(&args, &policy)?,
    };
    for name in flags.keys() {
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "invalid output name: {name:?}"
        );
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&flags)?);
    } else {
        for (key, value) in flags {
            println!("{key}={value}");
        }
    }
    Ok(())
}

fn parse_sha(value: &str) -> Result<String, String> {
    if value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(value.to_owned())
    } else {
        Err("expected a 40-character lowercase Git SHA".to_owned())
    }
}

fn run(command: &mut Command) -> Result<String> {
    let program = command.get_program().to_owned();
    let output = command
        .output()
        .with_context(|| format!("start {program:?}"))?;
    if !output.status.success() {
        bail!(
            "{program:?} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).with_context(|| format!("invalid UTF-8 from {program:?}"))
}

fn git(root: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(root);
    command
}

fn paths(args: &Args, histories: &[&str], patterns: &[String]) -> Result<BTreeSet<String>> {
    let mut command = git(&args.root);
    command.args(["diff", "--no-renames", "--name-only", "-z"]);
    command.args(histories);
    if !patterns.is_empty() {
        command.arg("--");
        command.args(patterns.iter().map(|p| format!(":(glob){p}")));
    }
    Ok(run(&mut command)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

fn git_show(root: &Path, revision: &str, path: &str) -> Result<Option<String>> {
    let mut command = git(root);
    if std::env::var_os("GH_TOKEN").is_some_and(|value| !value.is_empty()) {
        command.args(["-c", "credential.helper=!gh auth git-credential"]);
    }
    let output = command
        .args(["show", &format!("{revision}:{path}")])
        .output()
        .context("start git show")?;
    if !output.status.success() {
        eprintln!(
            "Could not read {revision}:{path}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8(output.stdout).context("invalid UTF-8 from git show")?,
    ))
}

fn changed_tools(args: &Args, policy: &Policy, path: &str) -> Result<Option<BTreeSet<String>>> {
    let before = git_show(&args.root, &args.base, path)?;
    let after = git_show(&args.root, &args.head, path)?;
    let (Some(before), Some(after)) = (before, after) else {
        return Ok(None);
    };
    let parse = |text: &str| -> Result<_> {
        let mut config: toml::Table =
            toml::from_str(text).with_context(|| format!("invalid TOML in {path}"))?;
        let Some(toml::Value::Table(tools)) = config.remove("tools") else {
            bail!("expected a tools table in {path}");
        };
        Ok((config, tools))
    };
    let (before_config, before_tools) = parse(&before)?;
    let (after_config, after_tools) = parse(&after)?;
    if before_config != after_config {
        return Ok(None);
    }
    let mut changed = BTreeSet::new();
    for tool in before_tools.keys().chain(after_tools.keys()) {
        let (before, after) = (before_tools.get(tool), after_tools.get(tool));
        if before != after {
            changed.extend(changed_commands(policy, tool, before, after));
        }
    }
    Ok(Some(changed))
}

/// Name each changed command as `tool/command`. Name the whole tool when the commands
/// cannot be compared or the policy has no tags for one of them.
fn changed_commands(
    policy: &Policy,
    tool: &str,
    before: Option<&toml::Value>,
    after: Option<&toml::Value>,
) -> BTreeSet<String> {
    let whole = || BTreeSet::from([tool.to_owned()]);
    let Some(asset) = policy.command_manifests.get(tool) else {
        return whole();
    };
    let commands = (|| -> Result<_> {
        let before = version(before).context("no previous version")?;
        let after = version(after).context("no current version")?;
        ensure!(before != after, "version {after} did not change");
        let before = manifest(tool, before, asset)?;
        let after = manifest(tool, after, asset)?;
        Ok(before
            .keys()
            .chain(after.keys())
            .filter(|command| before.get(*command) != after.get(*command))
            .map(|command| format!("{tool}/{command}"))
            .collect::<BTreeSet<_>>())
    })();
    match commands {
        Ok(commands)
            if commands
                .iter()
                .all(|name| policy.tool_tags.contains_key(name)) =>
        {
            commands
        }
        Ok(_) => whole(),
        Err(error) => {
            eprintln!("Treating every command of {tool} as changed: {error:#}");
            whole()
        }
    }
}

fn version(tool: Option<&toml::Value>) -> Option<&str> {
    match tool? {
        toml::Value::String(version) => Some(version),
        toml::Value::Array(locked) => match locked.as_slice() {
            [only] => only.get("version")?.as_str(),
            _ => None,
        },
        table => table.get("version")?.as_str(),
    }
}

fn manifest(tool: &str, version: &str, asset: &str) -> Result<BTreeMap<String, String>> {
    let repository = tool
        .strip_prefix("github:")
        .context("only GitHub releases have command manifests")?;
    let text = run(Command::new("gh").args([
        "release",
        "download",
        &format!("v{version}"),
        "--repo",
        repository,
        "--pattern",
        asset,
        "--output",
        "-",
    ]))?;
    serde_json::from_str(&text)
        .with_context(|| format!("invalid {asset} in {repository} v{version}"))
}

fn workflow(args: &Args, policy: &Policy) -> Result<Flags> {
    let mut full = args.base.bytes().all(|b| b == b'0');
    let mut scoped = false;
    let mut extra = BTreeSet::new();
    if !full {
        let diff = paths(args, &[&format!("{}...{}", args.base, args.head)], &[])?;
        full = policy.full_paths.iter().any(|path| diff.contains(path));
        for path in policy
            .tool_config_paths
            .iter()
            .filter(|path| diff.contains(*path))
        {
            if full {
                break;
            }
            scoped = true;
            let Some(tools) = changed_tools(args, policy, path)? else {
                full = true;
                break;
            };
            for tool in tools {
                match policy.tool_tags.get(&tool) {
                    Some(ToolTags::Full(Full::Full)) => full = true,
                    Some(ToolTags::Tags(tags)) => extra.extend(tags.iter().cloned()),
                    None => {}
                }
            }
        }
    }
    let mut mise = Command::new("mise");
    mise.current_dir(&args.root).args(["tasks", "ls", "--json"]);
    let tasks: Vec<Task> =
        serde_json::from_str(&run(&mut mise)?).context("invalid mise task JSON")?;

    let mut out = Flags::from([(policy.full_output.clone(), full)]);
    for (name, tags) in &policy.full_outputs {
        out.insert(
            name.clone(),
            full || tags.iter().any(|tag| extra.contains(tag)),
        );
    }
    if !full {
        let mut mise = Command::new("mise");
        mise.current_dir(&args.root).env("CI", "1").args([
            "run",
            "--affected",
            "--affected-base",
            &args.base,
            "--affected-head",
            &args.head,
            "--affected-committed",
            "--affected-json",
            &policy.task_selector,
        ]);
        let affected: Affected =
            serde_json::from_str(&run(&mut mise)?).context("invalid mise affected JSON")?;
        let names: BTreeSet<_> = affected
            .tasks
            .into_iter()
            .filter(|task| {
                !scoped
                    || task.reasons.is_empty()
                    || task.reasons.iter().any(|reason| {
                        reason.kind != "changed-source"
                            || reason
                                .path
                                .as_ref()
                                .is_none_or(|path| !policy.tool_config_paths.contains(path))
                    })
            })
            .map(|task| task.name)
            .collect();
        extra.extend(
            tasks
                .into_iter()
                .filter(|task| names.contains(&task.name))
                .flat_map(|task| task.tags),
        );
    }
    for (name, tags) in &policy.outputs {
        ensure!(!out.contains_key(name), "duplicate workflow output: {name}");
        out.insert(
            name.clone(),
            full || tags.iter().any(|tag| extra.contains(tag)),
        );
    }
    Ok(out)
}

fn native(args: &Args, policy: &Policy) -> Result<Flags> {
    let native = &policy.native;
    let all = || {
        native
            .platforms
            .keys()
            .map(|name| (name.clone(), true))
            .collect()
    };
    let changed = |patterns: &[String]| {
        if patterns.is_empty() {
            Ok(BTreeSet::new())
        } else {
            paths(args, &[&args.base, &args.head], patterns)
        }
    };
    if args.base.bytes().all(|b| b == b'0') || !changed(&native.shared_paths)?.is_empty() {
        return Ok(all());
    }
    let mut flags = Flags::new();
    for (name, platform) in &native.platforms {
        flags.insert(name.clone(), !changed(&platform.paths)?.is_empty());
    }
    for path in changed(&native.tool_config_paths)? {
        let Some(tools) = changed_tools(args, policy, &path)? else {
            return Ok(all());
        };
        if native.shared_tools.iter().any(|tool| tools.contains(tool)) {
            return Ok(all());
        }
        for (name, enabled) in &mut flags {
            *enabled |= native.platforms[name]
                .tools
                .iter()
                .any(|tool| tools.contains(tool));
        }
    }
    Ok(flags)
}
