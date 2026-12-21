use std::{io::Write, process::Command, thread, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{SecondsFormat, Utc};
use clap::ValueEnum;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    project: String,
    region: String,
    identity_pool: String,
    identity_provider: String,
    deployer: String,
    identity_subject: String,
    runners: Vec<String>,
    role: String,
    role_title: String,
    role_description: String,
    permissions: Vec<String>,
    state_bucket: String,
    state_prefix: String,
    artifact_repository: String,
    locked_condition: String,
    open_condition: String,
    ttl_minutes: u32,
}

#[derive(ValueEnum, Clone, Copy)]
pub enum Action {
    Open,
    Close,
    Audit,
}

struct Surface {
    label: &'static str,
    resource: Vec<String>,
    target: String,
    flags: Vec<String>,
    member: String,
    role: String,
}

fn gcloud(args: &[String]) -> Result<Vec<u8>> {
    let output = Command::new("gcloud")
        .args(args)
        .output()
        .context("start gcloud")?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let err = String::from_utf8_lossy(&output.stderr);
    bail!(
        "gcloud {} failed: {}",
        args.iter().take(3).cloned().collect::<Vec<_>>().join(" "),
        err.trim()
    );
}

fn not_found(error: &anyhow::Error) -> bool {
    let message = error.to_string();
    message.contains("NOT_FOUND") || message.contains("HTTPError 404")
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

impl Surface {
    fn args(&self, verb: &str) -> Vec<String> {
        let mut args = self.resource.clone();
        args.push(verb.to_owned());
        args.push(self.target.clone());
        args.extend(self.flags.clone());
        args
    }

    fn policy(&self) -> Result<Value> {
        let mut args = self.args("get-iam-policy");
        args.push("--format=json".to_owned());
        let policy: Value =
            serde_json::from_slice(&gcloud(&args)?).context("read IAM policy JSON")?;
        ensure!(
            policy.is_object() && (policy["bindings"].is_null() || policy["bindings"].is_array()),
            "invalid IAM policy on {}",
            self.label
        );
        Ok(policy)
    }

    fn audit(&self) -> Result<()> {
        let policy = self.policy()?;
        let mut roles = Vec::new();
        for binding in policy["bindings"].as_array().into_iter().flatten() {
            let members = binding["members"]
                .as_array()
                .ok_or_else(|| anyhow!("invalid IAM binding on {}", self.label))?;
            if members.iter().any(|member| member == &self.member) {
                roles.push(binding["role"].as_str().unwrap_or("(unknown role)"));
            }
        }
        ensure!(
            roles.is_empty(),
            "Residual IAM binding on {} for {}: {}",
            self.target,
            self.member,
            roles.join(", ")
        );
        Ok(())
    }

    fn remove(&self) -> Result<()> {
        for retry in [Some(1), Some(2), Some(4), None] {
            let mut policy = self.policy()?;
            let Some(bindings) = policy["bindings"].as_array_mut() else {
                return Ok(());
            };
            let mut removed = false;
            for binding in &mut *bindings {
                let members = binding["members"]
                    .as_array_mut()
                    .ok_or_else(|| anyhow!("invalid IAM binding on {}", self.label))?;
                let original_size = members.len();
                members.retain(|member| member != &self.member);
                removed |= members.len() < original_size;
            }
            if !removed {
                return Ok(());
            }
            bindings.retain(|binding| {
                binding["members"]
                    .as_array()
                    .is_some_and(|members| !members.is_empty())
            });
            ensure!(
                policy["etag"].as_str().is_some_and(|etag| !etag.is_empty()),
                "missing IAM policy etag on {}",
                self.label
            );
            let file = JsonFile::write(&policy)?;
            let mut args = self.args("set-iam-policy");
            args.push(file.path());
            args.push("--quiet".to_owned());
            match gcloud(&args) {
                Ok(_) => return Ok(()),
                Err(error) if retry.is_some() => {
                    eprintln!(
                        "Retrying IAM policy removal on {} after a write error: {error}",
                        self.label
                    );
                    thread::sleep(Duration::from_secs(retry.unwrap_or_default()));
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!()
    }

    fn grant(&self, condition: Option<(&str, &str)>) -> Result<()> {
        let mut args = self.args("add-iam-policy-binding");
        args.extend([
            format!("--member={}", self.member),
            format!("--role={}", self.role),
            "--quiet".to_owned(),
        ]);
        if let Some((expression, title)) = condition {
            let file = JsonFile::write(&json!({"expression": expression, "title": title}))?;
            args.push(format!("--condition-from-file={}", file.path()));
            gcloud(&args)?;
        } else {
            args.push("--condition=None".to_owned());
            gcloud(&args)?;
        }
        Ok(())
    }
}

struct JsonFile(NamedTempFile);

impl JsonFile {
    fn write(value: &Value) -> Result<Self> {
        let mut file = NamedTempFile::new()?;
        serde_json::to_writer(file.as_file_mut(), value)?;
        file.as_file_mut().flush()?;
        Ok(Self(file))
    }

    fn path(&self) -> String {
        self.0.path().to_string_lossy().into_owned()
    }
}

impl Access {
    pub fn run(&self, action: Action, sha: Option<&str>) -> Result<()> {
        let mut provider = strings(&["iam", "workload-identity-pools", "providers"]);
        let project_arg = format!("--project={}", self.project);
        let provider_args = [
            self.identity_provider.clone(),
            format!("--workload-identity-pool={}", self.identity_pool),
            "--location=global".to_owned(),
            project_arg.clone(),
        ];
        let account = |target: String, member: String, role: &str| Surface {
            label: "service account",
            resource: strings(&["iam", "service-accounts"]),
            target,
            flags: vec![project_arg.clone()],
            member,
            role: role.to_owned(),
        };
        let project_number = gcloud(&strings(&[
            "projects",
            "describe",
            &self.project,
            "--format=value(projectNumber)",
        ]))?;
        let project_number = std::str::from_utf8(&project_number)?.trim();
        ensure!(
            !project_number.is_empty() && project_number.bytes().all(|byte| byte.is_ascii_digit()),
            "invalid Google Cloud project number"
        );
        let principal = format!(
            "principal://iam.googleapis.com/projects/{project_number}/locations/global/workloadIdentityPools/{}/subject/{}",
            self.identity_pool, self.identity_subject
        );
        let deployer = format!("serviceAccount:{}", self.deployer);
        let role = format!("projects/{}/roles/{}", self.project, self.role);
        let bucket = format!("gs://{}", self.state_bucket);
        let mut surfaces = vec![
            account(
                self.deployer.clone(),
                principal,
                "roles/iam.workloadIdentityUser",
            ),
            Surface {
                label: "state bucket",
                resource: strings(&["storage", "buckets"]),
                target: bucket,
                flags: vec![],
                member: deployer.clone(),
                role: "roles/storage.objectUser".to_owned(),
            },
            Surface {
                label: "artifact registry",
                resource: strings(&["artifacts", "repositories"]),
                target: self.artifact_repository.clone(),
                flags: vec![project_arg.clone(), format!("--location={}", self.region)],
                member: deployer.clone(),
                role: "roles/artifactregistry.writer".to_owned(),
            },
            Surface {
                label: "project",
                resource: strings(&["projects"]),
                target: self.project.clone(),
                flags: vec![],
                member: deployer.clone(),
                role,
            },
        ];
        surfaces.extend(self.runners.iter().map(|runner| {
            account(
                runner.clone(),
                deployer.clone(),
                "roles/iam.serviceAccountUser",
            )
        }));

        if matches!(action, Action::Open) {
            let sha = sha.ok_or_else(|| anyhow!("open requires --sha"))?;
            ensure!(
                sha.len() == 40
                    && sha
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b"abcdef".contains(&b)),
                "invalid source commit SHA"
            );
            ensure!(self.ttl_minutes > 0, "invalid access TTL");
            ensure!(
                self.open_condition.matches("{sha}").count() == 1,
                "expected one source SHA placeholder in open condition"
            );
            let expiry = (Utc::now() + chrono::Duration::minutes(i64::from(self.ttl_minutes)))
                .to_rfc3339_opts(SecondsFormat::Secs, true);
            let ttl = format!(r#"request.time < timestamp("{expiry}")"#);
            let bucket = &self.state_bucket;
            let prefix = &self.state_prefix;
            let bucket_condition = format!(
                r#"(resource.name.startsWith("projects/_/buckets/{bucket}/objects/{prefix}/") || (resource.type == "storage.googleapis.com/Bucket" && resource.name == "projects/_/buckets/{bucket}" && api.getAttribute("storage.googleapis.com/objectListPrefix", "").startsWith("{prefix}"))) && {ttl}"#
            );
            let mut role_args = strings(&["iam", "roles"]);
            let describe = strings(&["iam", "roles", "describe", &self.role, &project_arg]);
            let verb = match gcloud(&describe) {
                Ok(_) => "update",
                Err(error) if not_found(&error) => "create",
                Err(error) => return Err(error),
            };
            role_args.extend([
                verb.to_owned(),
                self.role.clone(),
                project_arg,
                format!("--title={}", self.role_title),
                format!("--description={}", self.role_description),
                format!("--permissions={}", self.permissions.join(",")),
                "--stage=GA".to_owned(),
                "--quiet".to_owned(),
            ]);
            gcloud(&role_args)?;

            provider.push("update-oidc".to_owned());
            provider.extend(provider_args);
            provider.extend([
                format!(
                    "--attribute-condition={}",
                    self.open_condition.replace("{sha}", sha)
                ),
                "--no-disabled".to_owned(),
                "--quiet".to_owned(),
            ]);
            gcloud(&provider)?;
            for surface in &surfaces {
                let condition = match surface.label {
                    "state bucket" => {
                        Some((bucket_condition.as_str(), "recovery-state-prefix-ttl"))
                    }
                    "artifact registry" => None,
                    _ => Some((ttl.as_str(), "recovery-deploy-ttl")),
                };
                surface.grant(condition)?;
            }
            println!("Opened recovery deploy access for {sha} (expires {expiry}).");
            return Ok(());
        }

        let mut errors = Vec::new();
        if matches!(action, Action::Close) {
            let mut lock = provider.clone();
            lock.push("update-oidc".to_owned());
            lock.extend(provider_args.clone());
            lock.extend([
                format!("--attribute-condition={}", self.locked_condition),
                "--disabled".to_owned(),
                "--quiet".to_owned(),
            ]);
            if let Err(error) = gcloud(&lock).context("disable recovery identity provider") {
                errors.push(format!("{error:#}"));
            }
        }
        let bucket = &surfaces[1].target;
        match gcloud(&strings(&["storage", "buckets", "describe", bucket])) {
            Ok(_) => {}
            Err(error) if not_found(&error) => {
                surfaces.remove(1);
            }
            Err(error) => errors.push(error.to_string()),
        }
        if matches!(action, Action::Close) {
            for surface in &surfaces {
                if let Err(error) = surface.remove() {
                    errors.push(error.to_string());
                }
            }
        }
        provider.push("describe".to_owned());
        provider.extend(provider_args);
        provider.push("--format=json".to_owned());
        let live: Value = serde_json::from_slice(&gcloud(&provider)?)?;
        if live["disabled"] != true || live["attributeCondition"] != self.locked_condition {
            errors.push("Workload identity provider is not locked".to_owned());
        }
        for surface in &surfaces {
            if let Err(error) = surface.audit() {
                errors.push(error.to_string());
            }
        }
        ensure!(errors.is_empty(), "{}", errors.join("\n"));
        println!(
            "Audited recovery deploy access: 0 residual bindings across {} surfaces.",
            surfaces.len()
        );
        Ok(())
    }
}
