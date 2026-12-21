use std::{
    collections::BTreeMap,
    env,
    fs::{File, OpenOptions},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

mod access;
mod config;
mod http;
mod notification;
mod parity;
mod pin;
mod plan;
mod restore;

#[derive(Parser)]
#[command(version, about = "Validate recovery infrastructure and image rollouts")]
struct Options {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate a Terraform plan that permits only pinned Cloud Run image updates.
    Plan {
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        desired: PathBuf,
        #[arg(long)]
        exit_code: u8,
        #[arg(long)]
        project: String,
        #[arg(long)]
        region: String,
        #[arg(long)]
        image_prefix: String,
        #[arg(long, required = true, value_parser = job_binding, value_name = "ADDRESS=NAME")]
        job: Vec<(String, String)>,
    },
    /// Read the current GitHub branch SHA using GH_TOKEN.
    HeadSha {
        #[arg(long)]
        repository: String,
        #[arg(long)]
        api_version: String,
        #[arg(long)]
        branch: String,
    },
    /// Check the three fields of a recovery desired-state document.
    Desired {
        #[arg(long)]
        file: PathBuf,
    },
    /// Check a Terraform Cloud Run v2 template pair read as JSON from stdin.
    ImageSwap {
        #[arg(long)]
        prefix: String,
        #[arg(long)]
        digest: Option<String>,
    },
    /// Compare desired state with live Google Cloud resources.
    Parity {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        desired: PathBuf,
        #[arg(long)]
        environment: String,
        #[arg(long)]
        notifications: PathBuf,
        #[arg(long, requires = "api_version")]
        repository: Option<String>,
        #[arg(long)]
        api_version: Option<String>,
        #[arg(long)]
        summary: Option<PathBuf>,
    },
    /// Verify a PostgreSQL archive round-trip on a development container.
    Restore(restore::Restore),
    /// Open, close, or audit temporary recovery deployment permissions.
    Access {
        #[arg(long)]
        config: PathBuf,
        #[arg(value_enum)]
        action: access::Action,
        #[arg(long)]
        sha: Option<String>,
    },
    /// Pin an image digest in a labeled HCL block and desired-state JSON.
    PinImage {
        #[arg(long)]
        digest: String,
        #[arg(long)]
        hcl: PathBuf,
        #[arg(long)]
        hcl_key: String,
        #[arg(long)]
        hcl_block: String,
        #[arg(long)]
        hcl_label: String,
        #[arg(long)]
        desired: PathBuf,
    },
}

fn job_binding(text: &str) -> Result<(String, String), String> {
    let (address, name) = text.split_once('=').ok_or("expected ADDRESS=NAME")?;
    if address.is_empty() || name.is_empty() {
        return Err("expected nonempty ADDRESS=NAME".to_owned());
    }
    Ok((address.to_owned(), name.to_owned()))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("read JSON from {}", path.display()))
}

fn token(name: &str) -> Result<String> {
    let value = env::var(name).with_context(|| format!("set {name}"))?;
    ensure!(!value.is_empty(), "set {name}");
    Ok(value)
}

#[derive(Deserialize)]
struct Templates {
    before: Value,
    after: Value,
}

fn main() -> Result<()> {
    match Options::parse().command {
        Command::Plan {
            plan,
            desired,
            exit_code,
            project,
            region,
            image_prefix,
            job,
        } => {
            let mut jobs = BTreeMap::new();
            for (address, name) in job {
                ensure!(
                    jobs.insert(address, name).is_none(),
                    "duplicate job address"
                );
            }
            let desired: Value = read_json(&desired)?;
            let digest = desired["image_digest"]
                .as_str()
                .context("invalid desired image digest")?;
            plan::check(
                read_json(&plan)?,
                &project,
                &region,
                &image_prefix,
                digest,
                exit_code,
                &jobs,
            )
            .context("Recovery plan rejected")
        }
        Command::HeadSha {
            repository,
            api_version,
            branch,
        } => {
            let sha = notification::GitHub::new(&token("GH_TOKEN")?, &repository, &api_version)?
                .branch_sha(&branch)?;
            println!("{sha}");
            Ok(())
        }
        Command::Desired { file } => read_json::<config::Desired>(&file)?.validate(),
        Command::ImageSwap { prefix, digest } => {
            ensure!(
                digest.as_deref().is_none_or(recovery_check::is_digest),
                "invalid desired image digest"
            );
            let templates: Templates = serde_json::from_reader(io::stdin().lock())
                .context("read template pair from stdin")?;
            let errors = recovery_check::image_swap(
                &templates.before,
                &templates.after,
                &prefix,
                digest.as_deref(),
            );
            if !errors.is_empty() {
                bail!("{}", errors.join("\n"));
            }
            Ok(())
        }
        Command::Parity {
            config,
            desired,
            environment,
            notifications,
            repository,
            api_version,
            summary,
        } => {
            let desired: config::Desired = read_json(&desired)?;
            desired.validate()?;
            let resources: config::Resources = read_json(&config)?;
            let notice: config::Notifications = read_json(&notifications)?;
            let report = parity::check(&desired, &resources, &token("GCP_ACCESS_TOKEN")?)?;
            let breached = match (repository, api_version) {
                (Some(repo), Some(version)) => {
                    notification::GitHub::new(&token("GH_TOKEN")?, &repo, &version)?
                        .sync(&notice, &report)?
                }
                _ => false,
            };
            let project = &resources.project;
            let drift = report.drift.len();
            let pending = report.pending.len();
            let hours = notice.escalation_hours;
            let mut text = format!(
                "### Recovery parity ({environment} / `{project}`)\n\n- Security / OOB / WORM / JIT drift: `{drift}`\n- Pending rollout: `{pending}` (${hours}h SLO breached: `{breached}`)\n"
            );
            if drift > 0 {
                text.push_str("\n#### Security / OOB / WORM / JIT drift\n");
                for row in &report.drift {
                    text.push_str(&format!("- {row}\n"));
                }
            }
            if pending > 0 {
                text.push_str("\n#### Pending rollout\n");
                for row in &report.pending {
                    text.push_str(&format!("- {row}\n"));
                }
                text.push('\n');
                text.push_str(&notification::guidance(&notice, &report).join("\n"));
                text.push('\n');
            }
            print!("{text}");
            if let Some(summary) = summary {
                OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(summary)?
                    .write_all(text.as_bytes())?;
            }
            notification::status(drift, breached)
        }
        Command::Restore(parameters) => parameters.check(),
        Command::Access {
            config,
            action,
            sha,
        } => read_json::<access::Access>(&config)?.run(action, sha.as_deref()),
        Command::PinImage {
            digest,
            hcl,
            hcl_key,
            hcl_block,
            hcl_label,
            desired,
        } => pin::update(&digest, &hcl, &desired, &hcl_block, &hcl_label, &hcl_key),
    }
}
