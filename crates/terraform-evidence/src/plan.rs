use std::{
    collections::BTreeSet,
    env,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    Apply,
    Drift,
    Plan,
    Reconcile,
    Recover,
}

#[derive(Parser)]
pub struct Args {
    #[arg(long)]
    environment: String,
    #[arg(long, value_enum)]
    mode: Mode,
    #[arg(long)]
    plan: PathBuf,
    #[arg(long)]
    cache: PathBuf,
    #[arg(long, value_name = "NAME")]
    tfvars_env: Option<String>,
    /// Saved variable file, relative to the Terraform root
    #[arg(long, default_value = "terraform.tfvars")]
    vars_file: PathBuf,
    /// Terraform backend overrides, repeated as key=value
    #[arg(long)]
    backend: Vec<OsString>,
    #[arg(long, default_value = "5m")]
    lock_timeout: String,
    #[arg(long, value_name = "NAME")]
    published_env: Option<String>,
    #[arg(long)]
    public_output: String,
    #[arg(long)]
    output: PathBuf,
    #[arg(long)]
    summary: PathBuf,
    /// Policy executable used for automatic reconciliation only
    #[arg(long, required_if_eq("mode", "reconcile"))]
    review_program: Option<PathBuf>,
    #[arg(long)]
    review_arg: Vec<OsString>,
}

struct TemporaryPlan<'a> {
    path: &'a Path,
    keep: bool,
}

impl Drop for TemporaryPlan<'_> {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(self.path);
        }
    }
}

#[derive(Deserialize)]
struct Plan {
    format_version: String,
    #[serde(default)]
    resource_changes: Vec<Change>,
    #[serde(default)]
    resource_drift: Vec<Change>,
}

impl Plan {
    /// Whether applying this plan would undo any part of an out-of-band change. Attributes that
    /// only the provider sets, such as a job's execution count, change without an operator.
    fn reverts(&self, drift: &Change) -> bool {
        self.resource_changes
            .iter()
            .filter(|planned| planned.address == drift.address && planned.mutates())
            .any(
                |planned| match (drift.change.changed(), planned.change.changed()) {
                    (Some(drifted), Some(planned)) => !drifted.is_disjoint(&planned),
                    _ => true,
                },
            )
    }
}

#[derive(Deserialize)]
struct Change {
    mode: String,
    address: String,
    change: Actions,
}

#[derive(Deserialize)]
struct Actions {
    actions: Vec<Action>,
    before: Option<Value>,
    after: Option<Value>,
}

impl Actions {
    /// Top-level attributes whose known values differ, or `None` when the object is created or
    /// destroyed. Terraform omits values it learns only after applying from `after`.
    fn changed(&self) -> Option<BTreeSet<&str>> {
        let before = self.before.as_ref()?.as_object()?;
        let after = self.after.as_ref()?.as_object()?;
        Some(
            after
                .keys()
                .filter(|key| before.get(*key) != after.get(*key))
                .map(String::as_str)
                .collect(),
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Action {
    NoOp,
    Read,
    Create,
    Update,
    Delete,
    Forget,
}

impl Action {
    fn name(&self) -> &'static str {
        match self {
            Self::NoOp => "no-op",
            Self::Read => "read",
            Self::Create => "create",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Forget => "forget",
        }
    }
}

impl Change {
    fn mutates(&self) -> bool {
        self.mode == "managed"
            && self
                .change
                .actions
                .iter()
                .any(|action| !matches!(action, Action::NoOp | Action::Read))
    }

    fn actions(&self) -> String {
        self.change
            .actions
            .iter()
            .map(Action::name)
            .collect::<Vec<_>>()
            .join(",")
    }
}

pub fn append(path: &Path, content: &str) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{content}")?;
    Ok(())
}

fn set_output(args: &Args, name: &str, value: impl std::fmt::Display) -> Result<()> {
    append(&args.output, &format!("{name}={value}"))
}

fn argument(prefix: &str, value: impl AsRef<std::ffi::OsStr>) -> OsString {
    let mut combined = OsString::from(prefix);
    combined.push(value);
    combined
}

fn terraform(args: &Args) -> Command {
    let mut command = Command::new("terraform");
    command.env("TF_PLUGIN_CACHE_DIR", &args.cache);
    command
}

fn plan_exit(args: &Args) -> Result<u8> {
    let mut command = terraform(args);
    command.arg("plan");
    if args.mode == Mode::Drift {
        command.args(["-lock=false", "-json"]);
    }
    command
        .arg("-detailed-exitcode")
        .arg(argument("-lock-timeout=", &args.lock_timeout))
        .arg(argument("-out=", &args.plan));
    if args.mode != Mode::Drift {
        return Ok(as_exit_code(
            command.status().context("could not run terraform plan")?,
        ));
    }
    let result = command
        .output()
        .context("could not run terraform drift plan")?;
    let code = as_exit_code(result.status);
    if code != 0 && code != 2 {
        io::stderr().write_all(&result.stdout)?;
        io::stderr().write_all(&result.stderr)?;
    }
    Ok(code)
}

fn as_exit_code(status: std::process::ExitStatus) -> u8 {
    status
        .code()
        .and_then(|code| code.try_into().ok())
        .unwrap_or(1)
}

fn report_drift(args: &Args, plan: Plan) -> Result<()> {
    let output = super::command_output(
        terraform(args).args(["output", "-json"]),
        "terraform output",
    )?;
    let outputs: Value =
        serde_json::from_slice(&output.stdout).context("invalid terraform output JSON")?;
    let expected = outputs
        .get(&args.public_output)
        .and_then(|output| output.get("value"))
        .and_then(Value::as_object);
    let published: Option<Value> = args
        .published_env
        .as_ref()
        .and_then(env::var_os)
        .and_then(|value| serde_json::from_slice(value.as_encoded_bytes()).ok());
    let published = published.as_ref().and_then(Value::as_object);
    let parity = match expected {
        None => "absent",
        Some(value) if Some(value) == published => "match",
        Some(_) => "mismatch",
    };
    let rows: Vec<_> = plan
        .resource_drift
        .iter()
        .filter(|drift| drift.mutates() && plan.reverts(drift))
        .collect();
    let count = rows.len();
    let addresses = rows
        .iter()
        .map(|row| row.address.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let mut summary = format!(
        "### Terraform drift ({})\n\n- Out-of-band drift: `{count}`\n- Manifest parity: `{parity}`",
        args.environment
    );
    use std::fmt::Write as _;
    for row in rows {
        let removed = row.change.before.is_some()
            && row
                .change
                .actions
                .iter()
                .any(|action| matches!(action, Action::Delete));
        let suffix = if removed { ", removed out of band" } else { "" };
        write!(
            summary,
            "\n- `{}` (`{}`{suffix})",
            row.address,
            row.actions()
        )?;
    }
    if parity == "mismatch" {
        let expected = expected.context("missing expected manifest")?;
        let mut keys: Vec<_> = expected
            .keys()
            .chain(published.into_iter().flat_map(|map| map.keys()))
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let differing = keys
            .into_iter()
            .filter(|key| expected.get(*key) != published.and_then(|map| map.get(*key)))
            .map(|key| format!("`{key}`"))
            .collect::<Vec<_>>()
            .join(", ");
        write!(summary, "\n- Differing keys: {differing}")?;
    }
    append(&args.summary, &summary)?;
    if parity == "absent" {
        println!(
            "::notice::{} absent in {}",
            args.public_output, args.environment
        );
    }
    if count > 0 || parity == "mismatch" {
        set_output(args, "drift_detected", true)?;
        bail!(
            "Terraform drift in {} (drift={count}, manifest={parity}) {addresses}",
            args.environment
        );
    }
    Ok(())
}

fn review(args: &Args, code: u8, raw: &[u8]) -> Result<()> {
    let Some(program) = args.review_program.as_ref() else {
        bail!("missing Terraform reconciliation policy executable");
    };
    let mut input = tempfile::tempfile()?;
    input.write_all(raw)?;
    use std::io::{Seek, SeekFrom};
    input.seek(SeekFrom::Start(0))?;
    let reasons = super::command_output(
        Command::new(program)
            .args(&args.review_arg)
            .arg(code.to_string())
            .arg(&args.environment)
            .stdin(Stdio::from(input)),
        "Terraform reconciliation policy",
    )?;
    let text =
        String::from_utf8(reasons.stdout).context("non-UTF-8 Terraform reconciliation review")?;
    if !text.trim().is_empty() {
        append(
            &args.summary,
            &format!(
                "### Manual review ({})\n\n{}",
                args.environment,
                text.trim_end()
            ),
        )?;
        set_output(args, "review_required", true)?;
        bail!("Terraform requires manual review for {}.", args.environment);
    }
    Ok(())
}

fn show_changes(args: &Args, plan: Plan) -> Result<()> {
    let mut summary = format!("### Terraform plan changes ({})\n", args.environment);
    use std::fmt::Write as _;
    for change in plan
        .resource_changes
        .iter()
        .filter(|change| change.mutates())
    {
        write!(summary, "\n- {} `{}`", change.actions(), change.address)?;
    }
    append(&args.summary, &summary)
}

pub fn run(args: Args) -> Result<u8> {
    if let Some(tfvars) = args
        .tfvars_env
        .as_ref()
        .and_then(env::var_os)
        .filter(|value| !value.is_empty())
    {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&args.vars_file)?;
        file.write_all(tfvars.as_encoded_bytes())?;
        file.write_all(b"\n")?;
    }
    fs::create_dir_all(&args.cache)?;
    match fs::remove_file(&args.plan) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("could not remove the previous saved plan"),
    }
    let mut saved = TemporaryPlan {
        path: &args.plan,
        keep: false,
    };
    let mut init = terraform(&args);
    init.args(["init", "-reconfigure", "-lockfile=readonly"]);
    for backend in &args.backend {
        init.arg(argument("-backend-config=", backend));
    }
    super::command_status(&mut init, "terraform init")?;

    let code = plan_exit(&args)?;
    set_output(&args, "exit_code", code)?;
    if code != 0 && code != 2 {
        return Ok(code);
    }

    if args.mode == Mode::Reconcile || args.mode == Mode::Drift || code == 2 {
        let raw = super::command_output(
            terraform(&args).args(["show", "-json"]).arg(&args.plan),
            "terraform show",
        )?
        .stdout;
        if args.mode == Mode::Reconcile {
            review(&args, code, &raw)?;
        }
        let plan: Plan = serde_json::from_slice(&raw).context("invalid terraform plan JSON")?;
        ensure!(
            plan.format_version.starts_with("1."),
            "unsupported Terraform plan JSON format"
        );
        if args.mode == Mode::Drift {
            report_drift(&args, plan)?;
            return Ok(0);
        }
        if code == 2 {
            show_changes(&args, plan)?;
            ensure!(
                args.mode != Mode::Recover,
                "Unfinished write and non-empty plan in {}.",
                args.environment
            );
        }
    }
    ensure!(
        args.plan.is_file(),
        "Terraform did not produce a saved plan"
    );
    set_output(&args, "ready", true)?;
    saved.keep = matches!(args.mode, Mode::Apply | Mode::Reconcile);
    Ok(0)
}
