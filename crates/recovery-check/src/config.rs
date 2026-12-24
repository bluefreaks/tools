use anyhow::{Result, ensure};
use recovery_check::is_digest;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Desired {
    pub image_digest: String,
    pub age_identity_version: u32,
    pub schedules_enabled: bool,
}

impl Desired {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            is_digest(&self.image_digest),
            "invalid desired image digest"
        );
        ensure!(self.age_identity_version > 0, "invalid identity version");
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    pub project: String,
    pub region: String,
    pub job: String,
    pub job_arguments: Vec<String>,
    pub runner: String,
    pub scheduler: String,
    pub network: String,
    pub subnetwork: String,
    pub secret: String,
    pub secret_volume: String,
    pub secret_path: String,
    pub scheduler_cron: String,
    pub scheduler_time_zone: String,
    pub env: std::collections::BTreeMap<String, String>,
    pub image_prefix: String,
    pub archive_bucket: Bucket,
    pub ledger_bucket: Bucket,
    pub artifact_repository: String,
    pub identity_pool: String,
    pub identity_provider: String,
    pub deployer: String,
    pub deploy_condition: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    pub name: String,
    pub retention_seconds: u64,
    pub delete_after_days: Option<u64>,
    pub append_role: String,
    pub append_prefix: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notifications {
    pub label: String,
    pub escalation_label: String,
    pub escalation_hours: u32,
    pub marker: String,
    pub image_rollout: Vec<String>,
    pub other_rollout: Vec<String>,
    pub title: String,
    pub introduction: String,
    pub converged: String,
    pub footer: String,
}
