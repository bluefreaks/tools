use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use recovery_check::{has_unknown, image_swap, is_digest};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub struct Plan {
    format_version: String,
    errored: bool,
    complete: bool,
    #[serde(default)]
    applyable: bool,
    #[serde(default)]
    resource_changes: Vec<ResourceChange>,
}

#[derive(Deserialize)]
struct ResourceChange {
    address: String,
    mode: String,
    #[serde(rename = "type")]
    kind: String,
    change: Change,
}

#[derive(Deserialize)]
struct Change {
    actions: Vec<String>,
    #[serde(default)]
    before: Value,
    #[serde(default)]
    after: Value,
    #[serde(default)]
    after_unknown: BTreeMap<String, Value>,
}

const COMPUTED: &[&str] = &[
    "conditions",
    "etag",
    "generation",
    "latest_created_execution",
    "observed_generation",
    "reconciling",
    "terminal_condition",
    "update_time",
];

pub fn check(
    plan: Plan,
    project: &str,
    region: &str,
    image_prefix: &str,
    digest: &str,
    plan_exit: u8,
    jobs: &BTreeMap<String, String>,
) -> Result<()> {
    ensure!(is_digest(digest), "invalid desired image digest");
    ensure!(
        matches!(plan_exit, 0 | 2),
        "invalid Terraform plan exit status"
    );
    ensure!(
        plan.format_version.starts_with("1.")
            && !plan.errored
            && plan.complete
            && (plan_exit == 0 || plan.applyable),
        "Terraform did not produce a complete applicable plan"
    );
    let mut errors = Vec::new();
    for resource in &plan.resource_changes {
        if !resource.change.actions.is_empty()
            && resource
                .change
                .actions
                .iter()
                .all(|action| matches!(action.as_str(), "no-op" | "read"))
        {
            continue;
        }
        let address = &resource.address;
        let job = jobs
            .get(address)
            .filter(|_| resource.mode == "managed" && resource.kind == "google_cloud_run_v2_job");
        let Some(name) = job else {
            errors.push(format!(
                "disallowed mutation: {address} ({})",
                resource.kind
            ));
            continue;
        };
        if resource.change.actions != ["update"] || plan_exit != 2 {
            errors.push(format!(
                "bad actions [{}] on {address}",
                resource.change.actions.join(",")
            ));
            continue;
        }
        check_job(
            resource,
            name,
            project,
            region,
            image_prefix,
            digest,
            &mut errors,
        )?;
    }
    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }
    Ok(())
}

fn check_job(
    resource: &ResourceChange,
    name: &str,
    project: &str,
    region: &str,
    prefix: &str,
    digest: &str,
    errors: &mut Vec<String>,
) -> Result<()> {
    let address = &resource.address;
    let change = &resource.change;
    let before = change
        .before
        .as_object()
        .context("invalid before object")
        .with_context(|| address.clone())?;
    let after = change
        .after
        .as_object()
        .context("invalid after object")
        .with_context(|| address.clone())?;
    for (key, unknown) in &change.after_unknown {
        if has_unknown(unknown) && !COMPUTED.contains(&key.as_str()) {
            errors.push(format!("disallowed after_unknown \"{key}\""));
        }
    }
    for (key, expected) in [
        ("deletion_protection", json!(true)),
        ("location", json!(region)),
        ("name", json!(name)),
        ("project", json!(project)),
    ] {
        if before.get(key) != Some(&expected) || after.get(key) != Some(&expected) {
            errors.push(format!("{key} must remain {expected}"));
        }
    }
    for key in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let ignored = COMPUTED.contains(&key.as_str())
            && (key == "etag" || change.after_unknown.get(key).is_some_and(has_unknown));
        if key != "template" && !ignored && before.get(key) != after.get(key) {
            errors.push(format!("disallowed mutation {address}.{key}"));
        }
    }
    errors.extend(
        image_swap(
            &change.before["template"],
            &change.after["template"],
            prefix,
            Some(digest),
        )
        .into_iter()
        .map(str::to_owned),
    );
    Ok(())
}
