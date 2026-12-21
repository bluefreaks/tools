use std::collections::HashSet;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::plan::{Action, Attributes, Plan, Resource, regex};

const SERVICE_ACCOUNT: &str = "google_service_account";
const PROJECT_MEMBER: &str = "google_project_iam_member";
const CUSTOM_ROLE: &str = "google_project_iam_custom_role";
const VIEWER_ROLE: &str = "google_iam_role";
pub const GUARDED_FIELDS: &[&str] = &["condition", "member", "members", "policy_data", "role"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IamPolicy {
    #[serde(deserialize_with = "regex")]
    pub resource_type: Regex,
    #[serde(deserialize_with = "regex")]
    sensitive_role: Regex,
    #[serde(deserialize_with = "regex")]
    scoped_workflow_principal: Regex,
    #[serde(deserialize_with = "regex")]
    excluded_service_account: Regex,
}

#[derive(Deserialize)]
struct Grant<'a> {
    #[serde(rename = "condition")]
    _condition: [(); 0],
    member: &'a str,
    project: &'a str,
    role: &'a str,
}

fn grant(values: &Attributes) -> Option<Grant<'_>> {
    let grant = Grant::deserialize(values_to_deserializer(values)).ok()?;
    (!grant.project.is_empty()
        && !grant.role.is_empty()
        && service_account_email(grant.member.strip_prefix("serviceAccount:")?))
    .then_some(grant)
}

fn values_to_deserializer(
    values: &Attributes,
) -> impl serde::Deserializer<'_, Error = serde_json::Error> {
    serde::de::value::MapDeserializer::new(values.iter().map(|(key, value)| (key.as_str(), value)))
}

fn service_account_email(value: &str) -> bool {
    let Some((name, project)) = value
        .strip_suffix(".iam.gserviceaccount.com")
        .and_then(|email| email.split_once('@'))
    else {
        return false;
    };
    (6..=30).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .as_bytes()
            .last()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && gcp_id(name)
        && gcp_id(project)
}

fn gcp_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_viewer_name(role: &str) -> bool {
    role.strip_prefix("roles/")
        .and_then(|name| name.strip_suffix(".viewer"))
        .is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn same_account(values: &Attributes, grant: &Grant<'_>) -> bool {
    values.get("project").and_then(Value::as_str) == Some(grant.project)
        && values.get("member").and_then(Value::as_str) == Some(grant.member)
}

fn stable_account(resource: &Resource, grant: &Grant<'_>) -> bool {
    let change = &resource.change;
    resource.google_managed(SERVICE_ACCOUNT)
        && matches!(change.actions.as_slice(), [Action::NoOp] | [Action::Update])
        && change.known(&["project", "member", "disabled"])
        && grant
            .member
            .ends_with(&format!("@{}.iam.gserviceaccount.com", grant.project))
        && [&change.before, &change.after].iter().all(|values| {
            values.as_ref().is_some_and(|values| {
                same_account(values, grant)
                    && values.get("disabled").and_then(Value::as_bool) == Some(false)
            })
        })
}

#[derive(Deserialize)]
struct CustomRole<'a> {
    permissions: Vec<&'a str>,
    project: &'a str,
    role_id: &'a str,
    stage: &'a str,
}

fn role_permissions<'a>(
    resource: &'a Resource,
    grant: &Grant<'_>,
    retained: bool,
) -> Option<Vec<&'a str>> {
    let change = &resource.change;
    let after = change.after.as_ref()?;
    if !resource.google_managed(CUSTOM_ROLE)
        || !change.known(&["project", "role_id", "permissions", "stage"])
    {
        return None;
    }
    let deleted = after.get("deleted");
    let existing = change.actions == [Action::NoOp]
        && !change.unknown("deleted")
        && deleted.and_then(Value::as_bool) == Some(false)
        && change.before == change.after;
    let fresh = change.actions == [Action::Create]
        && change.before.is_none()
        && !retained
        && deleted.is_none_or(|value| value.as_bool() == Some(false));
    let role = CustomRole::deserialize(values_to_deserializer(after)).ok()?;
    ((existing || fresh)
        && !role.permissions.is_empty()
        && role.project == grant.project
        && role.stage == "GA"
        && grant.role == format!("projects/{}/roles/{}", role.project, role.role_id))
    .then_some(role.permissions)
}

#[derive(Deserialize)]
struct ViewerResource<'a> {
    mode: &'a str,
    provider_name: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    values: Viewer<'a>,
}

#[derive(Deserialize)]
struct Viewer<'a> {
    id: &'a str,
    name: &'a str,
    stage: &'a str,
    included_permissions: Vec<&'a str>,
}

fn prior_viewers(plan: &Plan) -> Vec<Viewer<'_>> {
    plan.prior_resources()
        .iter()
        .filter_map(|value| {
            let resource = ViewerResource::deserialize(value).ok()?;
            let viewer = resource.values;
            (resource.mode == "data"
                && resource.kind == VIEWER_ROLE
                && resource.provider_name == "registry.terraform.io/hashicorp/google"
                && viewer.stage == "GA"
                && viewer.id == viewer.name
                && is_viewer_name(viewer.name)
                && viewer.included_permissions.len() >= 2)
                .then_some(viewer)
        })
        .collect()
}

fn reduces_access(
    grant: &Grant<'_>,
    resource: &Resource,
    changes: &[Resource],
    viewers: &[Viewer<'_>],
) -> bool {
    let change = &resource.change;
    let retained = change.actions == [Action::NoOp];
    if !matches!(
        change.actions.as_slice(),
        [Action::NoOp] | [Action::Create, Action::Delete]
    ) || !change.known(&["project", "member", "condition", "role"])
    {
        return false;
    }
    let Some(old) = change.before.as_ref().and_then(self::grant) else {
        return false;
    };
    if old.project != grant.project
        || old.member != grant.member
        || (retained && old.role != grant.role)
        || !changes
            .iter()
            .any(|resource| stable_account(resource, grant))
    {
        return false;
    }
    let mut roles = changes
        .iter()
        .filter_map(|resource| role_permissions(resource, grant, retained));
    let (Some(permissions), None) = (roles.next(), roles.next()) else {
        return false;
    };
    viewers.iter().any(|viewer| {
        (retained || old.role == viewer.name)
            && permissions.len() < viewer.included_permissions.len()
            && permissions
                .iter()
                .all(|permission| viewer.included_permissions.contains(permission))
    })
}

struct DeletedAccount<'a> {
    email: &'a str,
    id: &'a str,
    index: usize,
}

impl IamPolicy {
    fn scoped_workflow_grant(&self, resource: &Resource) -> bool {
        let change = &resource.change;
        if !resource.google_managed("google_service_account_iam_member")
            || !change.known(&["service_account_id", "role", "member", "condition"])
        {
            return false;
        }
        let Some(after) = change.after.as_ref() else {
            return false;
        };
        after.get("role").and_then(Value::as_str) == Some("roles/iam.workloadIdentityUser")
            && after
                .get("condition")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            && after
                .get("member")
                .and_then(Value::as_str)
                .is_some_and(|member| self.scoped_workflow_principal.is_match(member))
            && after
                .get("service_account_id")
                .and_then(Value::as_str)
                .is_some_and(|id| {
                    !self.excluded_service_account.is_match(id)
                        && id
                            .strip_prefix("projects/")
                            .and_then(|id| id.split_once("/serviceAccounts/"))
                            .is_some_and(|(project, email)| {
                                gcp_id(project) && service_account_email(email)
                            })
                })
    }

    pub fn sensitive_create(&self, resource: &Resource) -> bool {
        if !self.resource_type.is_match(&resource.kind) || self.scoped_workflow_grant(resource) {
            return false;
        }
        let change = &resource.change;
        let Some(after) = &change.after else {
            return true;
        };
        let public =
            |value: &Value| matches!(value.as_str(), Some("allUsers" | "allAuthenticatedUsers"));
        !change.known(GUARDED_FIELDS)
            || after.get("member").is_some_and(public)
            || after
                .get("members")
                .and_then(Value::as_array)
                .is_some_and(|members| members.iter().any(public))
            || after
                .get("role")
                .and_then(Value::as_str)
                .is_none_or(|role| {
                    !role.starts_with("roles/") || self.sensitive_role.is_match(role)
                })
    }

    pub fn permissions_reduced(&self, plan: &Plan) -> HashSet<usize> {
        let mut verified = HashSet::new();
        let changes = &plan.resource_changes;
        let members = || {
            changes
                .iter()
                .enumerate()
                .filter(|(_, resource)| resource.google_managed(PROJECT_MEMBER))
        };
        if plan.resource_drift.iter().any(|resource| {
            resource.kind.starts_with("google_project_iam_") || resource.kind == SERVICE_ACCOUNT
        }) || !members().any(|(_, resource)| resource.change.actions.contains(&Action::Delete))
        {
            return verified;
        }
        let viewers = prior_viewers(plan);
        if viewers.is_empty() {
            return verified;
        }
        for (index, resource) in members() {
            let Some(grant) = resource.change.after.as_ref().and_then(grant) else {
                continue;
            };
            if !reduces_access(&grant, resource, changes, &viewers) {
                continue;
            }
            verified.insert(index);
            for (index, other) in members() {
                let change = &other.change;
                if change.actions == [Action::Delete]
                    && change.after.is_none()
                    && change.before.as_ref().is_some_and(|before| {
                        same_account(before, &grant)
                            && self::grant(before).is_some_and(|old| is_viewer_name(old.role))
                    })
                {
                    verified.insert(index);
                }
            }
        }
        if changes.iter().enumerate().any(|(index, resource)| {
            resource.mutates()
                && self.resource_type.is_match(&resource.kind)
                && !verified.contains(&index)
        }) {
            verified.clear();
        }
        verified
    }

    fn deleted_account<'a>(
        &self,
        index: usize,
        resource: &'a Resource,
    ) -> Option<DeletedAccount<'a>> {
        let change = &resource.change;
        if !resource.google_managed(SERVICE_ACCOUNT)
            || change.actions != [Action::Delete]
            || change.after.is_some()
        {
            return None;
        }
        let before = change.before.as_ref()?;
        let project = before.get("project")?.as_str()?;
        let email = before.get("email")?.as_str()?;
        let id = before.get("id")?.as_str()?;
        (email.ends_with(&format!("@{project}.iam.gserviceaccount.com"))
            && id == format!("projects/{project}/serviceAccounts/{email}")
            && !self.excluded_service_account.is_match(email))
        .then_some(DeletedAccount { index, id, email })
    }

    pub fn retired_accounts(&self, plan: &Plan) -> HashSet<usize> {
        let is_sa_or_iam = |resource: &Resource| {
            self.resource_type.is_match(&resource.kind) || resource.kind == SERVICE_ACCOUNT
        };
        if plan.resource_drift.iter().any(|resource| {
            resource.change.actions.contains(&Action::Delete) && is_sa_or_iam(resource)
        }) {
            return HashSet::new();
        }
        let accounts: Vec<_> = plan
            .resource_changes
            .iter()
            .enumerate()
            .filter_map(|(index, resource)| self.deleted_account(index, resource))
            .collect();
        if accounts.is_empty() {
            return HashSet::new();
        }
        for resource in &plan.resource_changes {
            if resource.change.actions != [Action::Delete]
                && resource.mode == "managed"
                && let Some(after) = &resource.change.after
            {
                let rendered = Value::Object(after.clone()).to_string();
                if accounts.iter().any(|account| {
                    rendered.contains(account.email) || rendered.contains(account.id)
                }) {
                    return HashSet::new();
                }
            }
        }
        let mut verified: HashSet<_> = accounts.iter().map(|account| account.index).collect();
        for (index, resource) in plan.resource_changes.iter().enumerate() {
            if !resource.mutates() || verified.contains(&index) || !is_sa_or_iam(resource) {
                continue;
            }
            let change = &resource.change;
            let retired_binding = change.actions == [Action::Delete]
                && change.after.is_none()
                && self.resource_type.is_match(&resource.kind)
                && change.before.as_ref().is_some_and(|before| {
                    let member = before.get("member").and_then(Value::as_str);
                    let id = before.get("service_account_id").and_then(Value::as_str);
                    accounts.iter().any(|account| {
                        member.and_then(|member| member.strip_prefix("serviceAccount:"))
                            == Some(account.email)
                            || matches!(id, Some(id) if id == account.id || id == account.email)
                    })
                });
            if !retired_binding {
                return HashSet::new();
            }
            verified.insert(index);
        }
        verified
    }
}
