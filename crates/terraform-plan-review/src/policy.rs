use std::collections::BTreeMap;

use anyhow::Result;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    access::AccessPolicy,
    iam::{GUARDED_FIELDS, IamPolicy},
    plan::{Action, Plan, Resource},
    recovery::RecoveryPolicy,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    drift_only_environments: Vec<String>,
    protected_resource_types: Vec<String>,
    guarded_fields: BTreeMap<String, Vec<String>>,
    address_reviews: BTreeMap<String, String>,
    google_iam: IamPolicy,
    access: AccessPolicy,
    recovery: RecoveryPolicy,
}

impl Policy {
    fn protected(&self, resource: &Resource) -> bool {
        self.protected_resource_types.contains(&resource.kind)
            || self.google_iam.resource_type.is_match(&resource.kind)
            || resource.kind.ends_with("_iam_custom_role")
            || (resource.kind == "google_project_service"
                && resource
                    .change
                    .before
                    .as_ref()
                    .and_then(|values| values.get("disable_on_destroy")?.as_bool())
                    != Some(false))
    }

    fn guarded_field<'a>(&'a self, resource: &Resource) -> Option<&'a str> {
        let change = &resource.change;
        let (before, after) = (change.before.as_ref()?, change.after.as_ref()?);
        let changed = |field: &str| change.unknown(field) || before.get(field) != after.get(field);
        let guarded = if self.google_iam.resource_type.is_match(&resource.kind) {
            GUARDED_FIELDS.iter().copied().find(|field| changed(field))
        } else {
            self.guarded_fields.get(&resource.kind).and_then(|fields| {
                fields
                    .iter()
                    .find(|field| changed(field))
                    .map(String::as_str)
            })
        };
        if guarded.is_some() {
            return guarded;
        }
        if resource.kind == self.access.application_type {
            let (before, after) = (
                before.get("oauth_configuration"),
                after.get("oauth_configuration"),
            );
            if change.unknown("oauth_configuration")
                || (before != after && !self.access.adds_only_callbacks(before, after))
            {
                return Some("oauth_configuration");
            }
        }
        if before.get("deletion_protection").and_then(Value::as_bool) == Some(true)
            && (change.unknown("deletion_protection")
                || after.get("deletion_protection").and_then(Value::as_bool) != Some(true))
        {
            return Some("deletion_protection");
        }
        if before.get("force_destroy").and_then(Value::as_bool) != Some(true)
            && (change.unknown("force_destroy")
                || after.get("force_destroy").and_then(Value::as_bool) == Some(true))
        {
            return Some("force_destroy");
        }
        None
    }

    fn reason(&self, resource: &Resource, access_reduced: bool) -> Result<Option<String>> {
        if !resource.mutates() {
            return Ok(None);
        }
        let change = &resource.change;
        let project = change
            .after
            .as_ref()
            .and_then(|details| details.get("project"))
            .filter(|value| !value.is_null())
            .or_else(|| change.before.as_ref()?.get("project"))
            .and_then(Value::as_str);
        let recovery_resource = self.recovery.resource_type.is_match(&resource.kind);
        let removes =
            change.actions.contains(&Action::Delete) || change.actions.contains(&Action::Forget);
        let reason = if in_module(&resource.address, &self.recovery.restore_module)
            || (recovery_resource
                && project.is_some_and(|project| {
                    project.ends_with(&self.recovery.isolated_project_suffix)
                })) {
            "changes restore job"
        } else if in_module(&resource.address, &self.recovery.protected_module)
            && recovery_resource
            && !self.recovery.image_only(resource)?
        {
            "changes recovery job/schedule"
        } else if let Some(reason) = self.address_reviews.get(&resource.address) {
            reason
        } else if removes && !access_reduced && self.protected(resource) {
            "removes or replaces protected infrastructure"
        } else if !access_reduced
            && change.actions.contains(&Action::Create)
            && (self.access.sensitive_create(resource)
                || self.google_iam.sensitive_create(resource))
        {
            "expands access"
        } else if change.actions.contains(&Action::Update)
            && let Some(field) = self.guarded_field(resource)
        {
            return Ok(Some(format!("changes guarded field {field}")));
        } else {
            return Ok(None);
        };
        Ok(Some(reason.to_owned()))
    }

    pub fn review(&self, plan: &Plan, changed: bool, environment: &str) -> Result<Vec<String>> {
        if plan
            .resource_changes
            .iter()
            .chain(&plan.resource_drift)
            .any(|resource| {
                !resource.change.valid_actions()
                    || !matches!(resource.mode.as_str(), "managed" | "data")
            })
        {
            return Ok(vec![
                "Terraform did not produce a recognized plan".to_owned(),
            ]);
        }
        if !plan.format_version.starts_with("1.")
            || plan.errored
            || !plan.complete
            || (changed && !plan.applyable)
        {
            return Ok(vec![
                "Terraform did not produce a complete applicable plan".to_owned(),
            ]);
        }
        let mut reasons: Vec<_> = plan
            .resource_drift
            .iter()
            .filter(|resource| {
                resource.change.actions.contains(&Action::Delete) && self.protected(resource)
            })
            .map(|resource| format!("{} was removed out of band", resource.address))
            .collect();
        if self
            .drift_only_environments
            .iter()
            .any(|name| name == environment)
        {
            return Ok(reasons);
        }
        let mut reduced = self.google_iam.permissions_reduced(plan);
        reduced.extend(self.google_iam.retired_accounts(plan));
        for (index, resource) in plan.resource_changes.iter().enumerate() {
            if let Some(reason) = self.reason(resource, reduced.contains(&index))? {
                reasons.push(format!("{} {reason}", resource.address));
            }
        }
        Ok(reasons)
    }
}

fn in_module(mut address: &str, expected: &str) -> bool {
    while let Some(module) = address.strip_prefix("module.") {
        let Some(index) = module.find(['.', '[']) else {
            break;
        };
        let name = &module[..index];
        let remaining = &module[index..];
        if name == expected {
            return true;
        }
        if let Some(rest) = remaining.strip_prefix('.') {
            address = rest;
            continue;
        }
        let remaining = &remaining[1..];
        if let Some(quoted) = remaining.strip_prefix('"') {
            let mut escaped = false;
            let end = quoted.char_indices().find_map(|(index, character)| {
                if escaped {
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == '"' {
                    return Some(index);
                }
                None
            });
            let Some(rest) = end.and_then(|index| quoted[index + 1..].strip_prefix("].")) else {
                break;
            };
            address = rest;
        } else if let Some((_, rest)) = remaining.split_once("].") {
            address = rest;
        } else {
            break;
        }
    }
    false
}
