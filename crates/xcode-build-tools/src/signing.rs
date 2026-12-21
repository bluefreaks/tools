use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use clap::Args;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use uuid::Uuid;
use wait_timeout::ChildExt;

#[derive(Args)]
pub struct ResolveSigningProfiles {
    #[arg(long)]
    team: String,
    #[arg(long)]
    certificate_sha1: String,
    #[arg(long)]
    certificate_serial: String,
    #[arg(long)]
    app_group: String,
    #[arg(long)]
    profile_type: String,
    #[arg(long)]
    label: String,
    #[arg(long)]
    export_method: String,
    #[arg(long)]
    export_destination: Option<String>,
    #[arg(long)]
    certificates: PathBuf,
    #[arg(long)]
    bundle_ids: PathBuf,
    #[arg(long)]
    profiles: PathBuf,
    /// Enabled device listing for Ad Hoc, absent for App Store.
    #[arg(long)]
    devices: Option<PathBuf>,
    /// Bundle identifier and requested entitlements file as ID=PATH.
    #[arg(long, required = true)]
    target: Vec<String>,
    #[arg(long)]
    profile_directory: PathBuf,
    #[arg(long)]
    profile_map: PathBuf,
    #[arg(long)]
    export_options: PathBuf,
}

#[derive(Deserialize)]
struct Listing {
    data: Vec<Resource>,
}

#[derive(Deserialize)]
struct Resource {
    id: String,
    attributes: Value,
    #[serde(default)]
    relationships: Value,
}

struct Target {
    id: String,
    resource_id: String,
    requested: Map<String, Value>,
}

struct Resolution {
    file: PathBuf,
    uuid: String,
    resource_id: String,
    expires_at: String,
}

struct Devices {
    resource_ids: Vec<String>,
    udids: BTreeSet<String>,
}

fn identifiers(path: &Path) -> Result<Vec<Resource>> {
    let reader = File::open(path).with_context(|| format!("Read {}", path.display()))?;
    let listing: Listing =
        serde_json::from_reader(reader).with_context(|| format!("Parse {}", path.display()))?;
    Ok(listing.data)
}

fn lookup<'a>(entry: &'a Value, key: &str) -> &'a str {
    entry[key].as_str().unwrap_or_default()
}

fn normalized_serial(serial: &str) -> String {
    serial.trim_start_matches('0').to_ascii_uppercase()
}

fn is_current(expiration: &str, now: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(expiration).is_ok_and(|expires| expires > now)
}

impl ResolveSigningProfiles {
    pub fn run(mut self) -> Result<()> {
        self.certificate_sha1.make_ascii_uppercase();
        ensure!(
            self.certificate_sha1.len() == 40
                && self.certificate_sha1.bytes().all(|b| b.is_ascii_hexdigit()),
            "Expected a 40-digit certificate SHA-1 fingerprint"
        );
        let serial = normalized_serial(&self.certificate_serial);
        ensure!(
            !serial.is_empty() && serial.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid certificate serial"
        );
        let now = Utc::now();
        let certificates = identifiers(&self.certificates)?;
        let matches: Vec<_> = certificates
            .iter()
            .filter(|entry| {
                normalized_serial(lookup(&entry.attributes, "serialNumber")) == serial
                    && lookup(&entry.attributes, "certificateType") == "DISTRIBUTION"
                    && is_current(lookup(&entry.attributes, "expirationDate"), now)
            })
            .collect();
        let [certificate] = matches.as_slice() else {
            bail!("Expected exactly one unexpired distribution certificate")
        };
        ensure!(
            !certificate.id.is_empty(),
            "Empty distribution certificate identifier"
        );
        let devices = self.devices.as_deref().map(read_devices).transpose()?;
        let bundle_ids = identifiers(&self.bundle_ids)?;
        let mut unique = BTreeSet::new();
        let mut targets = Vec::new();
        for spec in &self.target {
            let (id, path) = spec.split_once('=').context("Target must be ID=PATH")?;
            ensure!(
                !id.is_empty()
                    && id.as_bytes()[0].is_ascii_alphanumeric()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
                "Invalid bundle identifier"
            );
            ensure!(unique.insert(id), "Duplicate bundle identifier {id}");
            let matches: Vec<_> = bundle_ids
                .iter()
                .filter(|entry| lookup(&entry.attributes, "identifier") == id)
                .collect();
            let [bundle] = matches.as_slice() else {
                bail!("Expected exactly one registered bundle for {id}")
            };
            ensure!(
                !bundle.id.is_empty(),
                "Empty bundle resource identifier for {id}"
            );
            let requested =
                plist::from_file(path).with_context(|| format!("Read entitlements for {id}"))?;
            targets.push(Target {
                id: id.into(),
                resource_id: bundle.id.clone(),
                requested,
            });
        }
        let mut profiles = identifiers(&self.profiles)?;
        profiles.retain(|profile| {
            lookup(&profile.attributes, "profileType") == self.profile_type
                && lookup(&profile.attributes, "profileState") == "ACTIVE"
                && is_current(lookup(&profile.attributes, "expirationDate"), now)
                && profile
                    .relationships
                    .pointer("/certificates/data")
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        items
                            .iter()
                            .any(|item| lookup(item, "id") == certificate.id)
                    })
        });
        profiles.sort_by(|a, b| {
            (lookup(&b.attributes, "createdDate"), &b.id)
                .cmp(&(lookup(&a.attributes, "createdDate"), &a.id))
        });

        println!(
            "- 署名証明書: {} / {}",
            certificate.id, self.certificate_sha1
        );
        if let Some(devices) = &devices {
            println!("- 登録端末: {} 台", devices.udids.len());
        }

        let temporary = TempDir::new_in(&self.profile_directory)?;
        let mut resolutions = Vec::new();
        for target in &targets {
            let file = temporary
                .path()
                .join(format!("{}.mobileprovision", target.id));
            let inspect = |profile: &Resource| -> Result<Resolution> {
                self.inspect(target, profile, devices.as_ref(), &file, now)
            };
            let existing = profiles
                .iter()
                .filter(|profile| {
                    profile
                        .relationships
                        .pointer("/bundleId/data/id")
                        .and_then(Value::as_str)
                        == Some(target.resource_id.as_str())
                })
                .find_map(|profile| inspect(profile).ok());

            let result = match existing {
                Some(result) => result,
                None => {
                    let name = profile_name(&self.label, &target.id, now);
                    let mut args = vec![
                        "profiles",
                        "create",
                        "--name",
                        &name,
                        "--profile-type",
                        &self.profile_type,
                        "--bundle",
                        &target.resource_id,
                        "--certificate",
                        &certificate.id,
                    ];
                    let joined;
                    if let Some(devices) = &devices {
                        joined = devices.resource_ids.join(",");
                        args.extend(["--device", &joined]);
                    }
                    #[derive(Deserialize)]
                    struct Created {
                        data: Resource,
                    }
                    let created: Created = serde_json::from_slice(&asc(&args)?)?;
                    ensure!(
                        lookup(&created.data.attributes, "profileState") == "ACTIVE"
                            && lookup(&created.data.attributes, "profileType") == self.profile_type,
                        "Expected an active {} profile for {}",
                        self.label,
                        target.id
                    );
                    inspect(&created.data).with_context(|| {
                        format!(
                            "New {} profile failed verification for {} in App Group {} (team {})",
                            self.label, target.id, self.app_group, self.team
                        )
                    })?
                }
            };
            resolutions.push(result);
        }

        let pairs: BTreeMap<_, _> = targets
            .iter()
            .zip(&resolutions)
            .map(|(target, result)| (target.id.as_str(), result.uuid.as_str()))
            .collect();
        let mut options = json!({
            "manageAppVersionAndBuildNumber": false,
            "method": self.export_method,
            "provisioningProfiles": pairs,
            "signingCertificate": self.certificate_sha1,
            "signingStyle": "manual",
            "teamID": self.team,
        });
        if let Some(destination) = self.export_destination {
            options["destination"] = Value::String(destination);
        }
        let mut export = Vec::new();
        plist::to_writer_xml(&mut export, &options)?;
        for (target, result) in targets.iter().zip(&resolutions) {
            fs::rename(
                &result.file,
                self.profile_directory
                    .join(format!("{}.mobileprovision", target.id)),
            )?;
            println!(
                "- {} プロファイル ({}): {} / {}",
                self.label, target.id, result.resource_id, result.uuid
            );
            println!(
                "- プロファイル期限 ({}, UTC): {}",
                target.id, result.expires_at
            );
        }
        write_atomic(&self.export_options, &export)?;
        let map = targets
            .iter()
            .zip(&resolutions)
            .map(|(target, result)| format!("{} {}\n", target.id, result.uuid))
            .collect::<String>();
        write_atomic(&self.profile_map, map.as_bytes())?;
        Ok(())
    }

    fn inspect(
        &self,
        target: &Target,
        resource: &Resource,
        devices: Option<&Devices>,
        path: &Path,
        now: DateTime<Utc>,
    ) -> Result<Resolution> {
        let path_str = path.to_str().context("Profile path must be UTF-8")?;
        let expected_uuid = Uuid::parse_str(lookup(&resource.attributes, "uuid"))?;
        ensure!(!resource.id.is_empty(), "Empty profile resource identifier");
        asc(&[
            "profiles",
            "download",
            "--id",
            &resource.id,
            "--output",
            path_str,
            "--overwrite",
        ])?;
        let profile: Value = serde_json::from_slice(&asc(&[
            "profiles", "inspect", "--path", path_str, "--output", "json",
        ])?)?;
        let uuid = lookup(&profile, "uuid").to_owned();
        let application_id = format!("{}.{}", self.team, target.id);
        let entitlements = profile["entitlements"]
            .as_object()
            .context("Expected profile entitlement dictionary")?;
        let expires_at = lookup(&profile, "expiresAt").to_owned();
        ensure!(
            uuid.len() == 36
                && Uuid::parse_str(&uuid)? == expected_uuid
                && lookup(&profile, "teamId") == self.team
                && lookup(&profile, "bundleId") == target.id
                && lookup(&profile, "applicationIdentifier") == application_id
                && profile["expired"] == false
                && is_current(&expires_at, now)
                && profile["platforms"]
                    .as_array()
                    .is_some_and(|platforms| platforms.iter().any(|value| value
                        .as_str()
                        .is_some_and(|platform| platform.eq_ignore_ascii_case("ios"))))
                && profile["certificates"]
                    .as_array()
                    .is_some_and(|certificates| certificates
                        .iter()
                        .any(|value| lookup(value, "sha1")
                            .eq_ignore_ascii_case(&self.certificate_sha1)))
                && entitlements
                    .get("get-task-allow")
                    .is_some_and(|value| *value == false)
                && entitlements
                    .get("com.apple.security.application-groups")
                    .and_then(Value::as_array)
                    .is_some_and(|groups| groups.iter().any(|group| group == &self.app_group)),
            "Profile mismatch for {}",
            target.id
        );
        let system = json!({
            "application-identifier": application_id,
            "beta-reports-active": true,
            "com.apple.application-identifier": application_id,
            "com.apple.developer.team-identifier": self.team,
            "get-task-allow": false
        });
        let wildcard_keychain = format!("{}.*", self.team);
        for (key, grant) in entitlements {
            if let Some(expected) = system.get(key) {
                ensure!(grant == expected, "Invalid system entitlement {key}");
            } else if key == "keychain-access-groups" {
                ensure!(
                    grant.as_array().is_some_and(|groups| groups
                        .iter()
                        .all(|group| group == "com.apple.token"
                            || group == &wildcard_keychain
                            || group == &application_id)),
                    "Unexpected keychain access group"
                );
            }
        }
        if let Some(devices) = devices {
            let actual = profile["provisionedDevices"]
                .as_array()
                .context("Missing provisioned devices")?;
            let values: BTreeSet<_> = actual
                .iter()
                .map(|value| value.as_str().unwrap_or_default().to_ascii_uppercase())
                .collect();
            ensure!(
                actual.len() == values.len() && values == devices.udids,
                "Provisioned devices do not match registered devices"
            );
        } else {
            ensure!(
                profile["provisionedDevices"].is_null() && profile["provisionsAllDevices"] != true,
                "App Store profile must not provision devices"
            );
        }
        for (key, requested) in &target.requested {
            ensure!(
                entitlements
                    .get(key)
                    .is_some_and(|grant| covers(key, requested, grant)),
                "Profile entitlement {key} does not authorize the requested value"
            );
        }
        Ok(Resolution {
            file: path.to_owned(),
            uuid,
            resource_id: resource.id.clone(),
            expires_at,
        })
    }
}

fn read_devices(path: &Path) -> Result<Devices> {
    let mut resource_ids = Vec::new();
    let mut udids = BTreeSet::new();
    for entry in identifiers(path)? {
        let udid = lookup(&entry.attributes, "udid").to_ascii_uppercase();
        ensure!(
            !udid.is_empty() && !entry.id.is_empty() && udids.insert(udid),
            "Missing or duplicate registered device"
        );
        resource_ids.push(entry.id);
    }
    ensure!(
        !resource_ids.is_empty(),
        "Ad Hoc provisioning requires at least one registered device"
    );
    resource_ids.sort();
    Ok(Devices {
        resource_ids,
        udids,
    })
}

fn covers(key: &str, requested: &Value, granted: &Value) -> bool {
    let value_covered = |value: &Value, grant: &Value| match grant.as_str() {
        Some("*") => value.as_str().is_some_and(|value| !value.is_empty()),
        Some(pattern) if pattern.ends_with(".*") => value.as_str().is_some_and(|value| {
            value.starts_with(&pattern[..pattern.len() - 1]) && value.len() >= pattern.len()
        }),
        _ => value == grant,
    };
    match (requested.as_array(), granted.as_array()) {
        (None, Some(grants))
            if key == "com.apple.developer.devicecheck.appattest-environment"
                && requested == "production" =>
        {
            grants.iter().any(|grant| grant == "production")
                && grants
                    .iter()
                    .all(|grant| grant == "development" || grant == "production")
                && (grants.len() == 1 || (grants.len() == 2 && grants[0] != grants[1]))
        }
        (None, None) => value_covered(requested, granted),
        (None, Some(_)) => false,
        (Some(requests), _) if requests.is_empty() => granted.is_array(),
        (Some(requests), _) if granted == "*" => {
            requests.iter().all(|value| value_covered(value, granted))
        }
        (Some(requests), Some(grants)) => {
            !grants.is_empty()
                && requests
                    .iter()
                    .all(|value| grants.iter().any(|grant| value_covered(value, grant)))
        }
        (Some(_), None) => false,
    }
}

fn profile_name(label: &str, id: &str, now: DateTime<Utc>) -> String {
    let stamp = now.format("%Y%m%d%H%M%S").to_string();
    let prefix = format!("{label} {id}");
    let full = format!("{prefix} {stamp}");
    if full.chars().count() <= 64 {
        return full;
    }
    let digest = hex::encode(Sha256::digest(full.as_bytes()));
    let shortened: String = prefix.chars().take(40 - stamp.len()).collect();
    format!("{}-{} {stamp}", shortened.trim_end(), &digest[..8])
}

fn asc(args: &[&str]) -> Result<Vec<u8>> {
    let stdout = NamedTempFile::new()?;
    let mut child = Command::new("asc")
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout.reopen()?)
        .stderr(Stdio::null())
        .spawn()?;
    let status = child.wait_timeout(Duration::from_secs(120))?;
    let Some(status) = status else {
        child.kill()?;
        child.wait()?;
        bail!("Timed out running asc {} {}", args[0], args[1]);
    };
    ensure!(
        status.success(),
        "asc {} {} failed ({status})",
        args[0],
        args[1]
    );
    Ok(fs::read(stdout.path())?)
}

fn write_atomic(path: &Path, content: &[u8]) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = NamedTempFile::new_in(directory)?;
    temporary.write_all(content)?;
    temporary.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::covers;
    use serde_json::json;

    #[test]
    fn app_attest_accepts_only_exact_production_or_a_supported_allowlist() {
        let key = "com.apple.developer.devicecheck.appattest-environment";
        assert!(covers(
            key,
            &json!("production"),
            &json!(["development", "production"])
        ));
        assert!(!covers(
            key,
            &json!("production"),
            &json!(["development", "production", "production"])
        ));
        assert!(!covers(key, &json!("production"), &json!(["development"])));
    }

    #[test]
    fn wildcard_grants_do_not_cover_prefix_only_or_non_string_requests() {
        assert!(covers(
            "example",
            &json!(["com.example.item"]),
            &json!(["com.example.*"])
        ));
        assert!(!covers(
            "example",
            &json!(["com.example."]),
            &json!(["com.example.*"])
        ));
        assert!(!covers(
            "example",
            &json!(["com.example.item", true]),
            &json!(["com.example.*"])
        ));
    }
}
