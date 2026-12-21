use std::{
    io::{Seek, SeekFrom, Write},
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use wait_timeout::ChildExt;

use crate::plan::{Action, Attributes, Resource, regex};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryPolicy {
    pub restore_module: String,
    pub protected_module: String,
    #[serde(deserialize_with = "regex")]
    pub resource_type: Regex,
    pub isolated_project_suffix: String,
    image_swap: ImageSwap,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageSwap {
    resource_type: String,
    job_name: String,
    stable_fields: Vec<String>,
    registry: String,
    image_path: String,
    checker: PathBuf,
}

impl RecoveryPolicy {
    pub fn image_only(&self, resource: &Resource) -> Result<bool> {
        let change = &resource.change;
        if resource.kind != self.image_swap.resource_type
            || change.actions != [Action::Update]
            || change.unknown("template")
        {
            return Ok(false);
        }
        let (Some(before), Some(after)) = (&change.before, &change.after) else {
            return Ok(false);
        };
        let Some(project) = before.get("project").and_then(Value::as_str) else {
            return Ok(false);
        };
        if project.is_empty()
            || project.ends_with(&self.isolated_project_suffix)
            || before.get("name").and_then(Value::as_str) != Some(&self.image_swap.job_name)
            || before.get("deletion_protection").and_then(Value::as_bool) != Some(true)
            || !self
                .image_swap
                .stable_fields
                .iter()
                .all(|key| !change.unknown(key) && before.get(key) == after.get(key))
            || !before.keys().chain(after.keys()).all(|key| {
                key == "template"
                    || change.entirely_unknown(key)
                    || before.get(key) == after.get(key)
            })
        {
            return Ok(false);
        }
        self.image_swap.check(project, before, after)
    }
}

impl ImageSwap {
    fn check(&self, project: &str, before: &Attributes, after: &Attributes) -> Result<bool> {
        let (Some(before), Some(after)) = (before.get("template"), after.get("template")) else {
            return Ok(false);
        };
        let input = json!({ "before": before, "after": after });
        let mut pipe = tempfile::tempfile()?;
        serde_json::to_writer(&mut pipe, &input)?;
        pipe.flush()?;
        pipe.seek(SeekFrom::Start(0))?;
        let prefix = format!("{}/{}/{}@", self.registry, project, self.image_path);
        let mut child = Command::new(&self.checker)
            .args(["image-swap", "--prefix", &prefix])
            .stdin(Stdio::from(pipe))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("could not run configured image swap checker")?;
        match child.wait_timeout(Duration::from_secs(30)) {
            Ok(Some(status)) => Ok(status.success()),
            result => {
                let _ = child.kill();
                child.wait()?;
                result.context("image swap checker failed")?;
                anyhow::bail!("image swap checker timed out");
            }
        }
    }
}
