use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Parser)]
#[command(about = "Align expected record pairs and measure output changes")]
struct Args {}

type Record = (String, Value);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Comparison {
    keys: Vec<String>,
    left: Vec<Record>,
    right: Vec<Record>,
}

#[derive(Serialize)]
struct Alignment<'a> {
    matched: Vec<&'a str>,
    missing: Vec<&'a str>,
    changed: usize,
}

fn index<'a>(records: &'a [Record], keys: &BTreeSet<&str>) -> Result<BTreeMap<&'a str, &'a Value>> {
    let mut index = BTreeMap::new();
    for (key, value) in records {
        ensure!(
            keys.contains(key.as_str()),
            "run file contains an unexpected key"
        );
        ensure!(
            index.insert(key.as_str(), value).is_none(),
            "run file has a duplicate case and repeat"
        );
    }
    Ok(index)
}

fn align(comparison: &Comparison) -> Result<Alignment<'_>> {
    let keys: BTreeSet<_> = comparison.keys.iter().map(String::as_str).collect();
    ensure!(
        keys.len() == comparison.keys.len(),
        "expected keys contain duplicates"
    );
    let left = index(&comparison.left, &keys)?;
    let right = index(&comparison.right, &keys)?;
    let mut result = Alignment {
        matched: Vec::new(),
        missing: Vec::new(),
        changed: 0,
    };
    for key in &comparison.keys {
        match (left.get(key.as_str()), right.get(key.as_str())) {
            (Some(a), Some(b)) => {
                result.matched.push(key);
                result.changed += usize::from(a != b);
            }
            _ => result.missing.push(key),
        }
    }
    Ok(result)
}

fn main() -> Result<()> {
    Args::parse();
    let comparison =
        serde_json::from_reader(BufReader::new(io::stdin().lock())).context("read comparison")?;
    Ok(serde_json::to_writer(
        io::stdout().lock(),
        &align(&comparison)?,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_changed_are_independent() {
        let comparison = serde_json::from_str(
            r#"{"keys":["second","first"],"left":[["first",null],["second",[0]]],"right":[["second",[1]]]}"#,
        )
        .unwrap();
        let alignment = align(&comparison).unwrap();
        assert_eq!(alignment.matched, ["second"]);
        assert_eq!(alignment.missing, ["first"]);
        assert_eq!(alignment.changed, 1);
    }
}
