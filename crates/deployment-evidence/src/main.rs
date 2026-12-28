use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::io::{self, Read};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Parser)]
#[command(about = "Check immutable input digests and time-bounded deployment evidence")]
struct Args {
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Compose a versioned snapshot from a string-valued JSON object.
    Snapshot {
        #[arg(long)]
        max_bytes: usize,
    },
    /// Select unambiguous revisions at a supplied millisecond boundary.
    Select {
        #[arg(long)]
        mode: Selection,
        #[arg(long, allow_hyphen_values = true)]
        boundary: i64,
    },
    /// Return the unique latest status time when the status is accepted.
    LatestStatus {
        #[arg(long, allow_hyphen_values = true)]
        started: i64,
        #[arg(long, allow_hyphen_values = true)]
        boundary: i64,
    },
    /// Validate a first successful confirmation against its exclusive upper bound.
    Confirm {
        #[arg(long, allow_hyphen_values = true)]
        started: i64,
        #[arg(long, allow_hyphen_values = true)]
        boundary: i64,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Selection {
    Current,
    Latest,
    Transition,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    id: u64,
    created: i64,
    trusted: bool,
}

fn select(mut rows: Vec<Candidate>, mode: Selection, boundary: i64) -> Result<Value> {
    let mut ids = HashSet::new();
    ensure!(
        rows.iter().all(|row| row.id > 0 && ids.insert(row.id)),
        "Invalid or repeated deployment ID"
    );
    if matches!(mode, Selection::Current) {
        ensure!(
            rows.iter()
                .all(|row| row.trusted && row.created <= boundary),
            "Unexpected runtime transition"
        );
    }
    rows.retain(|row| row.trusted && row.created <= boundary);
    rows.sort_unstable_by_key(|row| Reverse(row.created));
    let required = if matches!(mode, Selection::Transition) {
        2
    } else {
        1
    };
    if rows.len() < required
        || rows
            .windows(2)
            .take(required)
            .any(|w| w[0].created == w[1].created)
    {
        return Ok(json!(null));
    }
    Ok(json!(
        rows.iter()
            .take(required)
            .map(|row| row.id)
            .collect::<Vec<_>>()
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    time: i64,
    accepted: bool,
}

fn confirm(time: i64, started: i64, boundary: i64) -> bool {
    time >= started && time < boundary
}

fn latest_status(mut statuses: Vec<Status>, started: i64, boundary: i64) -> Option<i64> {
    statuses.sort_unstable_by_key(|status| Reverse(status.time));
    let latest = statuses.first()?;
    let distinct = statuses.get(1).is_none_or(|prior| prior.time < latest.time);
    (latest.accepted && distinct && confirm(latest.time, started, boundary)).then_some(latest.time)
}

fn snapshot(manifest: BTreeMap<String, String>, max_bytes: usize) -> Result<Value> {
    let body = serde_json::to_string(&manifest)?;
    ensure!(body.len() <= max_bytes, "Manifest too large");
    // jq -cS encodes DEL as an escape.
    let body = body.replace('\u{7f}', "\\u007f");
    let digest = format!("{:x}", Sha256::digest(body));
    Ok(json!({ "digest": digest, "manifest": manifest, "version": 1 }))
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut input = Vec::new();
    io::stdin()
        .take(128 * 1024 * 1024 + 1)
        .read_to_end(&mut input)?;
    ensure!(
        input.len() <= 128 * 1024 * 1024,
        "Evidence input exceeds 128 MiB"
    );
    let output = match args.command {
        Operation::Snapshot { max_bytes } => snapshot(decode(&input)?, max_bytes)?,
        Operation::Select { mode, boundary } => select(decode(&input)?, mode, boundary)?,
        Operation::LatestStatus { started, boundary } => {
            json!(latest_status(decode(&input)?, started, boundary))
        }
        Operation::Confirm { started, boundary } => {
            json!(decode::<Option<i64>>(&input)?.filter(|t| confirm(*t, started, boundary)))
        }
    };
    serde_json::to_writer(io::stdout().lock(), &output)?;
    println!();
    Ok(())
}

fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).context("Invalid evidence JSON")
}
