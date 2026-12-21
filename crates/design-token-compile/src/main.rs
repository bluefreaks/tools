mod color;
mod conformance;
mod contrast;
mod model;
mod validation;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use minijinja::{Environment, UndefinedBehavior};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Parser)]
#[command(
    version,
    about = "Compile design token data into source files with caller-supplied templates"
)]
struct Args {
    /// Manifest defining the validation policy, templates and output destinations
    #[arg(long)]
    plan: PathBuf,
    /// Read design Markdown from this path instead of the plan path
    #[arg(long)]
    design: Option<PathBuf>,
    /// Validate inputs and print the normalized token model without writing artifacts
    #[arg(long)]
    model: bool,
    /// Write the artifacts under this directory
    #[arg(long, default_value = ".")]
    output_dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Plan {
    design: PathBuf,
    rules: model::Rules,
    contrast: contrast::Policy,
    json_inputs: BTreeMap<String, PathBuf>,
    #[serde(default)]
    schemas: BTreeMap<String, PathBuf>,
    #[serde(default)]
    constraints: Vec<validation::Constraint>,
    #[serde(default)]
    constants: Value,
    artifacts: Vec<Artifact>,
    conformance: Option<conformance::Plan>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Artifact {
    template: PathBuf,
    output: PathBuf,
    #[serde(default)]
    json: bool,
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

fn kebab_case(value: String) -> String {
    let mut result = String::with_capacity(value.len());
    let mut previous = ' ';
    for next in value.chars() {
        if (previous.is_ascii_lowercase() || previous.is_ascii_digit()) && next.is_ascii_uppercase()
        {
            result.push('-');
        }
        result.push(next.to_ascii_lowercase());
        previous = next;
    }
    result
}

fn dart_string(value: String) -> String {
    format!(
        "'{}'",
        value
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('$', "\\$")
            .replace('\r', "\\r")
            .replace('\n', "\\n")
    )
}

fn spring_duration(mass: f64, stiffness: f64) -> Result<u64, minijinja::Error> {
    if mass <= 0.0 || stiffness <= 0.0 || !mass.is_finite() || !stiffness.is_finite() {
        return Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "invalid spring parameters",
        ));
    }
    Ok((10_000.0 / (stiffness / mass).sqrt()).round() as u64)
}

fn spring_easing() -> String {
    let critical = |time: f64| 1.0 - (1.0 + time) * (-time).exp();
    let endpoint = critical(10.0);
    (0..=24)
        .map(|index| {
            let value = critical(f64::from(index) / 24.0 * 10.0) / endpoint;
            ((value * 100_000.0).round() / 100_000.0).to_string()
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn stage(target: &Path, contents: &str) -> Result<NamedTempFile> {
    let parent = target.parent().context("missing output parent")?;
    fs::create_dir_all(parent)?;
    let mut staged = tempfile::Builder::new()
        .suffix(".mts")
        .tempfile_in(parent)
        .with_context(|| format!("staging {}", target.display()))?;
    if let Ok(existing) = fs::metadata(target) {
        staged.as_file().set_permissions(existing.permissions())?;
    }
    staged.write_all(contents.as_bytes())?;
    Ok(staged)
}
fn run(args: Args) -> Result<()> {
    let plan: Plan = serde_json::from_str(&read(&args.plan)?).context("invalid generation plan")?;
    let mut env = Environment::new();
    env.set_loader(minijinja::path_loader("."));
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_trim_blocks(true);
    env.set_lstrip_blocks(true);
    env.set_keep_trailing_newline(true);
    env.add_filter("kebab", kebab_case);
    env.add_filter("typescript_argb", |argb: u32| {
        let [a, r, g, b] = argb.to_be_bytes();
        format!("0x{a:02x}_{r:02x}_{g:02x}_{b:02x}")
    });
    env.add_filter("dart_string", dart_string);
    env.add_filter("dart_number", |value: f64| {
        if value.fract() == 0.0 {
            format!("{value:.1}")
        } else {
            value.to_string()
        }
    });
    env.add_filter("number", |value: f64| value.to_string());
    env.add_function("spring_duration", spring_duration);
    env.add_function("spring_easing", spring_easing);
    let design = args.design.as_ref().unwrap_or(&plan.design);
    let model = model::parse(&read(design)?, &plan.rules)?;
    contrast::validate(&model, &plan.contrast)?;
    let inputs: BTreeMap<String, Value> = plan
        .json_inputs
        .into_iter()
        .map(|(name, path)| {
            let value = serde_json::from_str(&read(&path)?)
                .with_context(|| format!("invalid JSON in {}", path.display()))?;
            Ok((name, value))
        })
        .collect::<Result<_>>()?;
    for (input, schema) in &plan.schemas {
        let data = inputs
            .get(input)
            .with_context(|| format!("schema names unknown input {input:?}"))?;
        validation::validate_schema(schema, data)
            .with_context(|| format!("validating input {input:?}"))?;
    }
    for constraint in &plan.constraints {
        constraint.validate(&inputs)?;
    }
    if args.model {
        println!("{}", serde_json::to_string(&model)?);
        return Ok(());
    }
    let context = json!({ "tokens": model, "inputs": inputs, "constants": plan.constants });
    ensure!(
        !plan.artifacts.is_empty(),
        "generation plan contains no artifacts"
    );
    let mut staged: Vec<(PathBuf, NamedTempFile)> = Vec::new();
    for artifact in plan.artifacts {
        ensure!(
            !artifact.output.as_os_str().is_empty()
                && artifact
                    .output
                    .components()
                    .all(|part| matches!(part, Component::Normal(_))),
            "invalid output path {}",
            artifact.output.display()
        );
        let target = args.output_dir.join(&artifact.output);
        ensure!(
            staged.iter().all(|(other, _)| other != &target),
            "duplicate output {}",
            target.display()
        );
        let source = read(&artifact.template)?;
        let mut rendered = env
            .render_str(&source, &context)
            .with_context(|| format!("rendering {}", artifact.template.display()))?;
        if artifact.json {
            let value: Value = serde_json::from_str(&rendered).with_context(|| {
                format!("invalid JSON rendered by {}", artifact.template.display())
            })?;
            rendered = serde_json::to_string_pretty(&value)? + "\n";
        }
        staged.push((target.clone(), stage(&target, &rendered)?));
    }
    if let Some(conformance) = plan.conformance {
        let runtime = args.output_dir.join(&conformance.runtime);
        let staged_runtime = staged
            .iter()
            .find(|(target, _)| target == &runtime)
            .context("conformance runtime must be a generated artifact")?
            .1
            .path()
            .canonicalize()?;
        let spec = context["inputs"]
            .get(&conformance.spec_input)
            .context("conformance spec input is missing")?;
        let fixture = conformance::generate(&conformance, &staged_runtime, spec)?;
        ensure!(
            conformance
                .output
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
            "invalid conformance output path"
        );
        let output = args.output_dir.join(&conformance.output);
        ensure!(
            staged.iter().all(|(other, _)| other != &output),
            "duplicate conformance output"
        );
        staged.push((output.clone(), stage(&output, &fixture)?));
    }
    let count = staged.len();
    for (target, stage) in staged {
        stage
            .persist(&target)
            .with_context(|| format!("writing {}", target.display()))?;
    }
    println!(
        "Generated {count} design token artifacts from {}.",
        design.display()
    );
    Ok(())
}

fn main() -> Result<()> {
    run(Args::parse())
}
