use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use roxmltree::{Document, Node};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, path::PathBuf};

const ANDROID_NS: &str = "http://schemas.android.com/apk/res/android";

#[derive(Parser)]
#[command(about = "Verify a merged Android manifest against a JSON policy")]
struct Args {
    /// Merged AndroidManifest.xml
    manifest: PathBuf,
    /// JSON policy file
    #[arg(long)]
    policy: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    package: String,
    allowed_permissions: BTreeSet<String>,
    forbidden_permissions: BTreeSet<String>,
    allow_sdk_23_permissions: bool,
    application_attributes: BTreeMap<String, String>,
    application_metadata: BTreeMap<String, String>,
    allow_foreground_service_types: bool,
    allowed_exported_components: BTreeMap<ComponentKind, BTreeSet<String>>,
    required_components: Vec<RequiredComponent>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
enum ComponentKind {
    Activity,
    ActivityAlias,
    Receiver,
    Service,
    Provider,
}

impl ComponentKind {
    const ALL: [Self; 5] = [
        Self::Activity,
        Self::ActivityAlias,
        Self::Receiver,
        Self::Service,
        Self::Provider,
    ];

    fn tag(self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::ActivityAlias => "activity-alias",
            Self::Receiver => "receiver",
            Self::Service => "service",
            Self::Provider => "provider",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredComponent {
    kind: ComponentKind,
    name: String,
    #[serde(default)]
    attributes: BTreeMap<String, String>,
    #[serde(default)]
    required_metadata: BTreeSet<String>,
    #[serde(default)]
    forbidden_metadata_name_substrings: BTreeSet<String>,
}

fn elements<'a, 'input>(
    node: Node<'a, 'input>,
    tag: &'static str,
) -> impl Iterator<Item = Node<'a, 'input>> {
    node.children()
        .filter(move |child| child.tag_name().namespace().is_none() && child.has_tag_name(tag))
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attribute((ANDROID_NS, name))
}

fn verify_attributes(
    element: Node<'_, '_>,
    label: &str,
    expected: &BTreeMap<String, String>,
    errors: &mut Vec<String>,
) {
    for (key, value) in expected {
        let actual = attr(element, key);
        if actual != Some(value) {
            errors.push(format!(
                "{label} android:{key} must be {value:?} (got {actual:?})"
            ));
        }
    }
}

fn metadata<'a>(
    parent: Node<'a, '_>,
    label: &str,
    errors: &mut Vec<String>,
) -> BTreeMap<&'a str, Option<&'a str>> {
    let mut entries = BTreeMap::new();
    for element in elements(parent, "meta-data") {
        match attr(element, "name") {
            Some(name) if !name.is_empty() => {
                if entries.insert(name, attr(element, "value")).is_some() {
                    errors.push(format!("Duplicate <meta-data> {name:?} in {label}"));
                }
            }
            _ => errors.push(format!("<meta-data> in {label} has no android:name")),
        }
    }
    entries
}

fn verify_permissions(root: Node<'_, '_>, policy: &Policy, errors: &mut Vec<String>) {
    let mut forbidden = BTreeSet::new();
    let mut unexpected = BTreeSet::new();
    for tag in [
        "uses-permission",
        "uses-permission-sdk-23",
        "uses-permission-sdk-m",
    ] {
        for element in elements(root, tag) {
            let Some(permission) = attr(element, "name").filter(|name| !name.is_empty()) else {
                errors.push(format!("<{tag}> has no android:name"));
                continue;
            };
            if tag != "uses-permission" && !policy.allow_sdk_23_permissions {
                errors.push(format!("Unexpected {tag} entry: {permission}"));
            }
            if policy.forbidden_permissions.contains(permission) {
                forbidden.insert(permission);
            }
            if !policy.allowed_permissions.contains(permission) {
                unexpected.insert(permission);
            }
        }
    }
    if !forbidden.is_empty() {
        errors.push(format!("Forbidden permissions present: {forbidden:?}"));
    }
    if !unexpected.is_empty() {
        errors.push(format!("Unexpected permissions present: {unexpected:?}"));
    }
}

fn verify_components(app: Node<'_, '_>, policy: &Policy, errors: &mut Vec<String>) {
    for kind in ComponentKind::ALL {
        let tag = kind.tag();
        let allowed = policy.allowed_exported_components.get(&kind);
        let mut unexpected = BTreeSet::new();
        for element in elements(app, tag) {
            let Some(name) = attr(element, "name").filter(|name| !name.is_empty()) else {
                errors.push(format!("<{tag}> has no android:name"));
                continue;
            };
            if attr(element, "exported") == Some("true")
                && !allowed.is_some_and(|names| names.contains(name))
            {
                unexpected.insert(name);
            }
            if kind == ComponentKind::Service
                && !policy.allow_foreground_service_types
                && let Some(service_type) =
                    attr(element, "foregroundServiceType").filter(|value| !value.is_empty())
            {
                errors.push(format!(
                    "Unexpected foregroundServiceType declaration: {name} ({service_type})"
                ));
            }
        }
        if !unexpected.is_empty() {
            errors.push(format!(
                "Unexpected exported <{tag}> components: {unexpected:?}"
            ));
        }
    }
}

fn verify(root: Node<'_, '_>, policy: &Policy) -> Vec<String> {
    let mut errors = Vec::new();
    if root.attribute("package") != Some(policy.package.as_str()) {
        errors.push(format!(
            "Unexpected package name: {:?}",
            root.attribute("package")
        ));
    }

    verify_permissions(root, policy, &mut errors);
    let mut applications = elements(root, "application");
    let Some(app) = applications.next() else {
        errors.push("Missing <application> element".to_owned());
        return errors;
    };
    if applications.next().is_some() {
        errors.push("Multiple <application> elements".to_owned());
    }
    verify_attributes(
        app,
        "<application>",
        &policy.application_attributes,
        &mut errors,
    );
    verify_components(app, policy, &mut errors);

    let app_metadata = metadata(app, "<application>", &mut errors);
    for (key, expected) in &policy.application_metadata {
        let actual = app_metadata.get(key.as_str()).copied().flatten();
        if actual != Some(expected) {
            errors.push(format!(
                "<meta-data android:name={key:?}> must be {expected:?} (got {actual:?})"
            ));
        }
    }

    for requirement in &policy.required_components {
        let mut matches = elements(app, requirement.kind.tag())
            .filter(|node| attr(*node, "name") == Some(requirement.name.as_str()));
        let label = format!(
            "<{} android:name={:?}>",
            requirement.kind.tag(),
            requirement.name
        );
        let Some(component) = matches.next() else {
            errors.push(format!("Missing {label}"));
            continue;
        };
        if matches.next().is_some() {
            errors.push(format!("Duplicate {label}"));
        }
        verify_attributes(component, &label, &requirement.attributes, &mut errors);
        let component_metadata = metadata(component, &label, &mut errors);
        for name in &requirement.required_metadata {
            if !component_metadata.contains_key(name.as_str()) {
                errors.push(format!("Missing {label} metadata: {name}"));
            }
        }
        for name in component_metadata.keys() {
            let lower = name.to_ascii_lowercase();
            if requirement
                .forbidden_metadata_name_substrings
                .iter()
                .any(|part| lower.contains(&part.to_ascii_lowercase()))
            {
                errors.push(format!("Forbidden {label} metadata: {name}"));
            }
        }
    }
    errors
}

fn main() -> Result<()> {
    let args = Args::parse();
    let policy: Policy = serde_json::from_slice(
        &fs::read(&args.policy)
            .with_context(|| format!("read policy {}", args.policy.display()))?,
    )
    .with_context(|| format!("parse policy {}", args.policy.display()))?;
    let xml = fs::read_to_string(&args.manifest)
        .with_context(|| format!("read manifest {}", args.manifest.display()))?;
    let xml = Document::parse(&xml)
        .with_context(|| format!("parse manifest {}", args.manifest.display()))?;
    let root = xml.root_element();
    ensure!(
        root.tag_name().namespace().is_none() && root.has_tag_name("manifest"),
        "expected a <manifest> root"
    );
    let errors = verify(root, &policy);
    if !errors.is_empty() {
        for error in &errors {
            eprintln!("ERROR: {error}");
        }
        bail!("merged manifest violates {} policy checks", errors.len());
    }
    println!("Merged manifest verified: {}", args.manifest.display());
    Ok(())
}
