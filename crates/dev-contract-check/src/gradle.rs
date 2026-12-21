use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::{findings, parse_toml, read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    counterparts: Vec<Counterparts>,
    required_components: Vec<RequiredComponent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Counterparts {
    marker: String,
    any_of: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredComponent {
    group: String,
    name: String,
    artifacts: Vec<String>,
}

pub fn check(metadata: &Path, policy: &Path) -> Result<()> {
    let policy: Policy = parse_toml(policy)?;
    ensure!(
        !policy.counterparts.is_empty() && !policy.required_components.is_empty(),
        "missing Gradle counterpart or component policy"
    );
    let xml = read(metadata)?;
    let doc = roxmltree::Document::parse(&xml)
        .with_context(|| format!("parsing {}", metadata.display()))?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("verification-metadata"),
        "expected verification-metadata"
    );
    let components = root
        .children()
        .find(|node| node.has_tag_name("components"))
        .context("missing components")?;
    let mut found = BTreeMap::<(&str, &str), BTreeSet<&str>>::new();
    let mut errors = Vec::new();
    for component in components
        .children()
        .filter(|node| node.has_tag_name("component"))
    {
        let group = component
            .attribute("group")
            .context("component missing group")?;
        let name = component
            .attribute("name")
            .context("component missing name")?;
        let version = component
            .attribute("version")
            .context("component missing version")?;
        ensure!(
            !group.is_empty() && !name.is_empty() && !version.is_empty(),
            "empty component coordinate"
        );
        found.entry((group, name)).or_default().insert(version);
        let names: BTreeSet<_> = component
            .children()
            .filter(|node| node.has_tag_name("artifact"))
            .map(|node| {
                node.attribute("name")
                    .filter(|name| !name.is_empty())
                    .context("artifact missing name")
            })
            .collect::<Result<_>>()?;
        for requirement in &policy.required_components {
            if group == requirement.group && name == requirement.name {
                for pattern in &requirement.artifacts {
                    let artifact = pattern.replace("{version}", version);
                    if !names.contains(artifact.as_str()) {
                        errors.push(format!("{group}:{name}:{version} missing {artifact}"));
                    }
                }
            }
        }
        for artifact in &names {
            if let Some(pair) = policy
                .counterparts
                .iter()
                .find(|pair| artifact.contains(&pair.marker))
            {
                let alternatives = pair
                    .any_of
                    .iter()
                    .map(|marker| artifact.replacen(&pair.marker, marker, 1))
                    .collect::<Vec<_>>();
                if !alternatives
                    .iter()
                    .any(|alternative| names.contains(alternative.as_str()))
                {
                    errors.push(format!(
                        "{artifact} missing ({})",
                        alternatives.join(" or ")
                    ));
                }
            }
        }
    }
    for requirement in &policy.required_components {
        if !found.contains_key(&(requirement.group.as_str(), requirement.name.as_str())) {
            errors.push(format!(
                "{} has no {}:{} component",
                metadata.display(),
                requirement.group,
                requirement.name
            ));
        }
    }
    findings(errors, "Gradle verification metadata has platform parity.")
}
