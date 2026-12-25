use std::{collections::BTreeMap, io, path::PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::review::Pending;

#[derive(Parser)]
pub struct Args {
    /// JSON object mapping environments to expected string maps
    #[arg(long)]
    fixture: PathBuf,
    #[arg(long)]
    environment: String,
    #[arg(long)]
    output_name: String,
    #[arg(long)]
    reject_key: Regex,
    #[arg(long)]
    max_bytes: usize,
    /// Emit an evidence envelope containing version and digest
    #[arg(long)]
    receipt: bool,
    /// Changes the applied revision still leaves out, as JSON; empty when there are none
    #[arg(long, requires = "receipt", default_value = "")]
    pending: String,
}

pub fn run(args: Args) -> Result<()> {
    let fixture: BTreeMap<String, BTreeMap<String, String>> =
        serde_json::from_value(super::read_json(&args.fixture)?)?;
    ensure!(
        fixture
            .values()
            .flat_map(|map| map.values())
            .all(|value| !value.contains(['\r', '\n'])),
        "fixture contains a newline"
    );
    let expected = fixture
        .get(&args.environment)
        .context("missing fixture environment")?;
    let raw: Value =
        serde_json::from_reader(io::stdin().lock()).context("invalid Terraform output JSON")?;
    let output = raw
        .get(&args.output_name)
        .context("missing Terraform output")?;
    ensure!(
        output.get("sensitive").and_then(Value::as_bool) == Some(false),
        "Terraform output is missing its non-sensitive marker"
    );
    let values = output
        .get("value")
        .and_then(Value::as_object)
        .context("Terraform output is not an object")?;
    let rejected: Vec<_> = values
        .keys()
        .filter(|key| args.reject_key.is_match(key))
        .cloned()
        .collect();
    let missing: Vec<_> = expected
        .keys()
        .filter(|key| !values.contains_key(*key))
        .cloned()
        .collect();
    let unexpected: Vec<_> = values
        .keys()
        .filter(|key| !expected.contains_key(*key))
        .cloned()
        .collect();
    ensure!(
        rejected.is_empty(),
        "Sensitive key: {}",
        rejected.join(", ")
    );
    ensure!(missing.is_empty(), "missing keys: {}", missing.join(", "));
    ensure!(
        unexpected.is_empty(),
        "unexpected keys: {}",
        unexpected.join(", ")
    );
    let mut manifest = BTreeMap::new();
    for (key, value) in values {
        let text = value
            .as_str()
            .context("Terraform output manifest contains a non-string value")?;
        ensure!(
            !text.contains(['\r', '\n']),
            "Terraform output manifest contains a newline"
        );
        ensure!(
            !expected[key].is_empty() || text.is_empty(),
            "must be empty: {key}"
        );
        manifest.insert(key, text);
    }
    let serialized = serde_json::to_string(&manifest)?;
    ensure!(
        serialized.len() <= args.max_bytes,
        "manifest exceeds byte limit"
    );
    if args.receipt {
        let canonical = serialized.replace('\u{7f}', "\\u007f");
        let digest = format!("{:x}", Sha256::digest(canonical));
        let mut envelope = json!({ "digest": digest, "manifest": manifest, "version": 1 });
        if !args.pending.is_empty() {
            let pending: Pending =
                serde_json::from_str(&args.pending).context("invalid --pending JSON")?;
            envelope["pending"] = serde_json::to_value(pending)?;
        }
        println!("{envelope}");
    } else {
        println!("{serialized}");
    }
    Ok(())
}
