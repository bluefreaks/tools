use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::Value;

#[derive(Args)]
pub struct VerifyBundle {
    #[arg(long)]
    app: PathBuf,
    #[arg(long)]
    policy: PathBuf,
    #[arg(long)]
    variant: String,
    /// Repeated paths with glob patterns containing {target}; omitted for export-only checks.
    #[arg(long)]
    objects: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    variants: BTreeMap<String, Variant>,
    forbidden_names: Vec<String>,
    forbidden_root_items: Vec<String>,
    app: Bundle,
    extensions: Vec<Bundle>,
    common_info: Checks,
    common_privacy: Checks,
    common_entitlements: Checks,
    forbidden_strings: Vec<String>,
    forbidden_native: String,
    forbidden_extension: String,
    forbidden_links: Vec<String>,
    required_app_symbol: String,
    required_app_link: String,
    extension_resource_ignored_names: Vec<String>,
    extension_resource_ignored_suffixes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Variant {
    app_id: String,
    app_group: String,
    associated_domains: Vec<String>,
    app_entitlements: Checks,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Bundle {
    path: PathBuf,
    target: String,
    bundle_id_suffix: String,
    #[serde(default)]
    info: Checks,
    #[serde(default)]
    privacy: Checks,
    #[serde(default)]
    entitlements: Checks,
    #[serde(default)]
    required_files: Vec<PathBuf>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Checks {
    equal: BTreeMap<String, Value>,
    optional_equal: BTreeMap<String, Value>,
    includes: BTreeMap<String, Vec<Value>>,
    nonempty_strings: Vec<String>,
    absent: Vec<String>,
    present: Vec<String>,
    contains_strings: Vec<String>,
}

impl Checks {
    fn verify(&self, plist: &Value, path: &Path) -> Result<()> {
        for (key, expected) in &self.equal {
            ensure!(
                plist.get(key) == Some(expected),
                "{} expected {key} = {expected}",
                path.display()
            );
        }
        for (key, expected) in &self.optional_equal {
            ensure!(
                plist.get(key).is_none_or(|actual| actual == expected),
                "{} expected {key} = {expected} if present",
                path.display()
            );
        }
        for (key, expected) in &self.includes {
            ensure!(
                plist[key]
                    .as_array()
                    .is_some_and(|actual| expected.iter().all(|value| actual.contains(value))),
                "{} missing values for {key}",
                path.display()
            );
        }
        for key in &self.nonempty_strings {
            ensure!(
                plist[key]
                    .as_str()
                    .is_some_and(|value| !value.trim().is_empty()
                        && !value.contains("$(")
                        && !value.contains("${")),
                "{} has empty or unresolved {key}",
                path.display()
            );
        }
        for key in &self.absent {
            ensure!(
                plist.get(key).is_none(),
                "{} must omit {key}",
                path.display()
            );
        }
        for key in &self.present {
            ensure!(
                plist.get(key).is_some(),
                "{} must contain {key}",
                path.display()
            );
        }
        for text in &self.contains_strings {
            ensure!(
                has_string(plist, text),
                "{} must contain {text}",
                path.display()
            );
        }
        Ok(())
    }
}

fn has_string(value: &Value, text: &str) -> bool {
    match value {
        Value::String(value) => value == text,
        Value::Array(values) => values.iter().any(|value| has_string(value, text)),
        Value::Object(values) => values.values().any(|value| has_string(value, text)),
        _ => false,
    }
}

impl VerifyBundle {
    pub fn run(self) -> Result<()> {
        let policy: Policy = serde_json::from_reader(File::open(&self.policy)?)
            .with_context(|| format!("Read bundle policy {}", self.policy.display()))?;
        let variant = policy
            .variants
            .get(&self.variant)
            .with_context(|| format!("Unknown bundle variant {}", self.variant))?;
        ensure!(
            self.app.is_dir(),
            "Missing app bundle {}",
            self.app.display()
        );
        for item in &policy.forbidden_root_items {
            ensure!(
                !self.app.join(item).exists(),
                "Forbidden item {item} in {}",
                self.app.display()
            );
        }
        for item in walkdir::WalkDir::new(&self.app) {
            let item = item?;
            ensure!(
                !policy
                    .forbidden_names
                    .iter()
                    .any(|name| item.file_name() == OsStr::new(name)),
                "Forbidden item {}",
                item.path().display()
            );
        }
        let plugins = self.app.join("PlugIns");
        let mut actual = BTreeSet::new();
        if plugins.exists() {
            for entry in fs::read_dir(plugins)? {
                let entry = entry?;
                if entry.path().extension() == Some(OsStr::new("appex"))
                    && !entry.file_name().to_string_lossy().starts_with('.')
                {
                    actual.insert(entry.path());
                }
            }
        }
        let expected: BTreeSet<_> = policy
            .extensions
            .iter()
            .map(|bundle| self.app.join(&bundle.path))
            .collect();
        ensure!(
            actual == expected && actual.len() == policy.extensions.len(),
            "Unexpected extensions in {}",
            self.app.display()
        );
        let native = Regex::new(&policy.forbidden_native)?;
        let extension_native = RegexBuilder::new(&format!(
            "{}|{}",
            policy.forbidden_extension, policy.forbidden_native
        ))
        .case_insensitive(true)
        .build()?;
        for (index, bundle) in std::iter::once(&policy.app)
            .chain(&policy.extensions)
            .enumerate()
        {
            let path = self.app.join(&bundle.path);
            let is_app = index == 0;
            let binary = verify_plists(&path, bundle, &policy, variant, is_app)?;
            let mut required_symbol = false;
            if !self.objects.is_empty() {
                let target = glob::Pattern::escape(&bundle.target);
                let mut objects = BTreeSet::new();
                for pattern in &self.objects {
                    ensure!(
                        pattern.contains("{target}"),
                        "Object pattern needs {{target}}"
                    );
                    for object in glob::glob(&pattern.replace("{target}", &target))? {
                        objects.insert(object?);
                    }
                }
                ensure!(
                    !objects.is_empty(),
                    "Missing build objects for {}",
                    bundle.target
                );
                let objects: Vec<_> = objects.iter().collect();
                for files in objects.chunks(200) {
                    let symbols = output(Command::new("xcrun").args(["nm", "-u"]).args(files))?;
                    ensure!(
                        !native.is_match(&symbols),
                        "Forbidden native reference in {} build objects",
                        bundle.target
                    );
                    required_symbol |= symbols.contains(&policy.required_app_symbol);
                }
            }
            let strings = output(Command::new("strings").arg(&binary))?;
            let symbols = output(Command::new("xcrun").args(["nm", "-u"]).arg(&binary))?;
            let links = output(Command::new("otool").arg("-L").arg(&binary))?;
            for forbidden in &policy.forbidden_strings {
                ensure!(
                    !strings.contains(forbidden),
                    "Forbidden string {forbidden:?} in {}",
                    binary.display()
                );
            }
            for forbidden in &policy.forbidden_links {
                ensure!(
                    !links.contains(forbidden),
                    "Forbidden linked library {forbidden:?} in {}",
                    binary.display()
                );
            }
            ensure!(
                !native.is_match(&strings) && !native.is_match(&symbols),
                "Forbidden native reference in {}",
                binary.display()
            );
            if is_app {
                ensure!(
                    required_symbol
                        || strings.contains(&policy.required_app_symbol)
                        || symbols.contains(&policy.required_app_symbol),
                    "Missing {} in {}",
                    policy.required_app_symbol,
                    binary.display()
                );
                ensure!(
                    links.contains(&policy.required_app_link),
                    "Missing linked library {} in {}",
                    policy.required_app_link,
                    binary.display()
                );
            } else {
                ensure!(
                    !extension_native.is_match(&strings) && !extension_native.is_match(&symbols),
                    "Forbidden extension reference in {}",
                    binary.display()
                );
                verify_extension_resources(&policy, &path, &binary, &extension_native)?;
            }
        }
        Ok(())
    }
}

fn verify_plists(
    path: &Path,
    bundle: &Bundle,
    policy: &Policy,
    variant: &Variant,
    is_app: bool,
) -> Result<PathBuf> {
    let info_path = path.join("Info.plist");
    let info: Value =
        plist::from_file(&info_path).with_context(|| format!("Read {}", info_path.display()))?;
    let expected = format!("{}{}", variant.app_id, bundle.bundle_id_suffix);
    ensure!(
        info["CFBundleIdentifier"] == expected,
        "Unexpected bundle identifier in {}",
        info_path.display()
    );
    policy.common_info.verify(&info, &info_path)?;
    bundle.info.verify(&info, &info_path)?;
    let executable = info["CFBundleExecutable"]
        .as_str()
        .context("Expected CFBundleExecutable in Info.plist")?;
    let mut parts = Path::new(executable).components();
    ensure!(
        matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none(),
        "Invalid CFBundleExecutable filename"
    );
    let binary = path.join(executable);
    ensure!(binary.is_file(), "Missing executable {}", binary.display());
    for required in &bundle.required_files {
        ensure!(
            path.join(required).is_file(),
            "Missing required file {}",
            path.join(required).display()
        );
    }

    let privacy_path = path.join("PrivacyInfo.xcprivacy");
    let privacy: Value = plist::from_file(&privacy_path)
        .with_context(|| format!("Read {}", privacy_path.display()))?;
    policy.common_privacy.verify(&privacy, &privacy_path)?;
    bundle.privacy.verify(&privacy, &privacy_path)?;

    let entitlements = output(
        Command::new("codesign")
            .args(["-d", "--entitlements", "-", "--xml"])
            .arg(path),
    )?;
    let entitlements: Value = plist::from_bytes(entitlements.as_bytes())
        .with_context(|| format!("Read signed entitlements for {}", path.display()))?;
    ensure!(
        entitlements["com.apple.security.application-groups"]
            .as_array()
            .is_some_and(|groups| groups.iter().any(|value| value == &variant.app_group)),
        "Missing expected App Group in {}",
        path.display()
    );
    policy.common_entitlements.verify(&entitlements, path)?;
    bundle.entitlements.verify(&entitlements, path)?;
    if is_app {
        variant.app_entitlements.verify(&entitlements, path)?;
        ensure!(
            entitlements["com.apple.developer.associated-domains"]
                .as_array()
                .is_some_and(|domains| variant
                    .associated_domains
                    .iter()
                    .all(|domain| domains.iter().any(|value| value == domain))),
            "Missing expected associated domains in {}",
            path.display()
        );
    }
    Ok(binary)
}

fn verify_extension_resources(
    policy: &Policy,
    path: &Path,
    binary: &Path,
    forbidden: &Regex,
) -> Result<()> {
    let entries = walkdir::WalkDir::new(path)
        .into_iter()
        .filter_entry(|entry| {
            !policy
                .extension_resource_ignored_names
                .iter()
                .any(|name| entry.file_name() == OsStr::new(name))
        });
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type().is_file()
            || path == binary
            || policy
                .extension_resource_ignored_suffixes
                .iter()
                .any(|suffix| entry.file_name().to_string_lossy().ends_with(suffix))
        {
            continue;
        }
        let strings = output(Command::new("strings").arg(path))?;
        ensure!(
            !forbidden.is_match(&strings),
            "Forbidden extension resource reference in {}",
            path.display()
        );
        let kind = output(Command::new("file").arg("-b").arg(path))?;
        if kind.contains("Mach-O") {
            let links = output(Command::new("otool").arg("-L").arg(path))?;
            let symbols = output(Command::new("xcrun").args(["nm", "-u"]).arg(path))?;
            ensure!(
                !forbidden.is_match(&links) && !forbidden.is_match(&symbols),
                "Forbidden extension resource reference in {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn output(command: &mut Command) -> Result<String> {
    let result = command
        .output()
        .with_context(|| format!("Run {command:?}"))?;
    if !result.status.success() {
        bail!(
            "{command:?} failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&result.stdout).into_owned())
}
