use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Boundary {
    primary: PathBuf,
    isolated: PathBuf,
    forbidden_primary_text: Vec<String>,
    binding: PathBuf,
    binding_values: BTreeMap<String, Value>,
    binding_defaults: BTreeMap<String, Value>,
    provider: String,
}

pub fn check(file: &Path, roots: &[(PathBuf, bool)]) -> Result<()> {
    let base = file.parent().context("missing boundary file directory")?;
    let boundaries: Vec<Boundary> = serde_json::from_slice(&fs::read(file)?)
        .with_context(|| format!("invalid Terraform boundary file {}", file.display()))?;
    for boundary in boundaries {
        let primary = fs::canonicalize(base.join(&boundary.primary))?;
        let isolated = fs::canonicalize(base.join(&boundary.isolated))?;
        ensure!(
            primary != isolated,
            "isolated root must differ from its primary"
        );
        for root in [&primary, &isolated] {
            ensure!(
                roots.iter().any(|(path, tests)| path == root && *tests),
                "missing selected Terraform root or tests under {}",
                root.display()
            );
        }
        boundary.verify(&primary, &isolated)?;
    }
    Ok(())
}

impl Boundary {
    fn verify(&self, primary: &Path, isolated: &Path) -> Result<()> {
        for file in primary.read_dir()? {
            let path = file?.path();
            if !path.is_file() || path.extension().is_none_or(|ext| ext != "tf") {
                continue;
            }
            let text = fs::read_to_string(&path)?;
            for forbidden in &self.forbidden_primary_text {
                ensure!(
                    !text.contains(forbidden),
                    "{} must not declare {forbidden}",
                    path.display()
                );
            }
        }

        for file in isolated.read_dir()? {
            let path = file?.path();
            if !path.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("non-UTF-8 Terraform filename")?;
            if !name.starts_with('.') {
                let name = name.strip_suffix(".json").unwrap_or(name);
                ensure!(
                    name != "override.tf" && !name.ends_with("_override.tf"),
                    "{} can override the isolated root binding",
                    path.display()
                );
            }
        }

        let path = isolated.join(&self.binding);
        let config: Value = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("invalid JSON in {}", path.display()))?;
        for (pointer, expected) in &self.binding_values {
            let value = config
                .pointer(pointer)
                .or_else(|| self.binding_defaults.get(pointer));
            ensure!(
                value == Some(expected),
                "{} does not have the required value at {pointer}",
                path.display()
            );
        }
        let providers = lock_versions(isolated)?;
        ensure!(
            providers.len() == 1 && providers.contains_key(&self.provider),
            "{} must lock only {}",
            isolated.display(),
            self.provider
        );
        let primary_versions = lock_versions(primary)?;
        ensure!(
            primary_versions.get(&self.provider) == providers.get(&self.provider),
            "{} version mismatch between {} and {}",
            self.provider,
            primary.display(),
            isolated.display()
        );
        Ok(())
    }
}

fn lock_versions(root: &Path) -> Result<BTreeMap<String, String>> {
    let path = root.join(super::LOCK);
    let body: hcl::Body = fs::read_to_string(&path)?
        .parse()
        .with_context(|| format!("invalid lockfile {}", path.display()))?;
    let mut versions = BTreeMap::new();
    for block in body.blocks().filter(|b| b.identifier() == "provider") {
        let [address] = block.labels() else {
            anyhow::bail!("invalid provider address in {}", path.display());
        };
        let version = block
            .body()
            .attributes()
            .find_map(|attribute| {
                if attribute.key() != "version" {
                    return None;
                }
                match attribute.expr() {
                    hcl::Expression::String(version) => Some(version),
                    _ => None,
                }
            })
            .with_context(|| format!("missing provider version in {}", path.display()))?;
        ensure!(
            versions
                .insert(address.as_str().to_owned(), version.to_owned())
                .is_none(),
            "repeated provider {} in {}",
            address.as_str(),
            path.display()
        );
    }
    Ok(versions)
}
