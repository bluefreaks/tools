use std::{fs, io::Write, path::Path};

use anyhow::{Context, Result, anyhow, ensure};
use hcl_edit::{expr::Expression, structure::Body};
use recovery_check::is_digest;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

pub fn update(
    digest: &str,
    hcl: &Path,
    desired: &Path,
    block_kind: &str,
    block_label: &str,
    key_path: &str,
) -> Result<()> {
    ensure!(is_digest(digest), "invalid target image digest");
    let original = fs::read_to_string(hcl).with_context(|| format!("read {}", hcl.display()))?;
    let mut document: Body = original.parse().context("invalid HCL")?;
    ensure!(
        document.to_string() == original,
        "unable to round-trip HCL without changes"
    );
    let mut candidates = document.blocks_mut().filter(|block| {
        block.ident.value().as_str() == block_kind
            && block.labels.len() == 1
            && block.labels[0].as_str() == block_label
    });
    let block = candidates.next().context("missing HCL target block")?;
    ensure!(candidates.next().is_none(), "duplicate HCL target block");
    let mut keys = key_path.split('.');
    let first = keys.next().context("missing HCL target key")?;
    let mut attributes = block
        .body
        .attributes_mut()
        .filter(|attribute| attribute.key.value().as_str() == first);
    let mut attribute = attributes.next().context("missing HCL target attribute")?;
    ensure!(
        attributes.next().is_none(),
        "duplicate HCL target attribute"
    );
    let mut value = attribute.value_mut();
    for key in keys {
        let object = value
            .as_object_mut()
            .with_context(|| format!("expected object containing {key}"))?;
        let mut values = object.iter_mut().filter(|(candidate, _)| {
            candidate
                .as_ident()
                .is_some_and(|name| name.as_str() == key)
                || candidate.as_expr().and_then(Expression::as_str) == Some(key)
        });
        let (_, item) = values
            .next()
            .with_context(|| format!("missing HCL key {key}"))?;
        ensure!(values.next().is_none(), "duplicate HCL key {key}");
        value = item.expr_mut();
    }
    let Expression::String(current) = value else {
        anyhow::bail!("expected a literal HCL image digest");
    };
    ensure!(is_digest(current.value()), "invalid prior HCL image digest");
    *current.value_mut() = digest.to_owned();
    drop(attributes);
    drop(candidates);
    let rewritten = document.to_string();

    let desired_original =
        fs::read_to_string(desired).with_context(|| format!("read {}", desired.display()))?;
    let mut decoded: Value =
        serde_json::from_str(&desired_original).context("invalid desired JSON")?;
    let current = decoded
        .get_mut("image_digest")
        .ok_or_else(|| anyhow!("missing desired image digest"))?;
    ensure!(
        current.as_str().is_some_and(is_digest),
        "invalid desired image digest"
    );
    let desired_stage = if *current == digest {
        None
    } else {
        *current = json!(digest);
        Some(stage(
            desired,
            &format!("{}\n", serde_json::to_string_pretty(&decoded)?),
        )?)
    };
    let hcl_stage = (rewritten != original)
        .then(|| stage(hcl, &rewritten))
        .transpose()?;
    if let Some(file) = hcl_stage {
        file.persist(hcl)?;
    }
    if let Some(file) = desired_stage {
        file.persist(desired)?;
    }
    Ok(())
}

fn stage(path: &Path, text: &str) -> Result<NamedTempFile> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::metadata(path)?.permissions())?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    Ok(file)
}
