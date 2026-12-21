mod areas;
mod facility;
mod place;
mod policy;
mod rail;
mod selection;
mod source;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use policy::Policy;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Write},
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    version,
    about = "Compile a place and entrance catalog from an OpenStreetMap extract"
)]
struct Args {
    /// OSM PBF snapshot
    snapshot: PathBuf,
    /// Destination UTF-8 TSV
    output: PathBuf,
    /// Expected SHA-256 of the snapshot
    #[arg(long)]
    sha256: String,
    /// JSON describing names, eligibility, labels and locality rules
    #[arg(long)]
    policy: PathBuf,
    /// Reviewed places TSV
    #[arg(long)]
    verified: PathBuf,
    /// Osmium Tool executable
    #[arg(long, default_value = "osmium")]
    osmium: PathBuf,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut snapshot =
        File::open(&args.snapshot).with_context(|| format!("open {}", args.snapshot.display()))?;
    let mut digest = Sha256::new();
    io::copy(&mut snapshot, &mut digest)?;
    ensure!(
        format!("{:x}", digest.finalize()) == args.sha256,
        "snapshot SHA-256 does not match"
    );
    let policy: Policy = serde_json::from_reader(File::open(&args.policy)?)
        .with_context(|| format!("read policy {}", args.policy.display()))?;
    ensure!(
        policy.stations.area_name.static_captures_len() == Some(3),
        "area_name must have two capture groups"
    );
    ensure!(
        policy.stations.article_locality.static_captures_len() == Some(2),
        "article_locality must have one capture group"
    );
    ensure!(
        policy
            .boundaries
            .iter()
            .all(|rule| rule.code.is_some() == rule.code_key.is_some()),
        "boundary code and code_key must be supplied together"
    );
    let selection = &policy.selection;
    ensure!(
        [
            selection.station_duplicate_metres,
            selection.other_duplicate_metres,
            selection.station_entrance_metres,
            selection.other_entrance_metres,
        ]
        .iter()
        .all(|distance| distance.is_finite() && *distance >= 0.0),
        "selection distances must be finite and nonnegative"
    );
    let verified = source::verified(&args.verified)
        .with_context(|| format!("read verified places {}", args.verified.display()))?;
    let candidates = source::collect(&args.snapshot, &policy, &verified)
        .with_context(|| format!("process {}", args.snapshot.display()))?;
    let distinct = selection::distinct(&policy, candidates.places);
    let areas = areas::localities(
        &policy,
        &args.osmium,
        &args.snapshot,
        &candidates.boundaries,
        &distinct,
    )?;
    let qualified = selection::qualify(
        &policy,
        distinct,
        areas,
        &verified.keys().copied().collect(),
    );
    let mut rows = selection::consolidate(&policy, selection::remove_ambiguous(qualified))
        .into_iter()
        .map(|place| place.owned_fields())
        .collect::<Vec<_>>();
    rows.sort();
    let mut output = tempfile::NamedTempFile::new_in(
        args.output
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new(".")),
    )?;
    if rows.is_empty() {
        writeln!(output)?;
    }
    for row in rows {
        ensure!(
            !row.iter().any(|field| field.contains(['\t', '\r', '\n'])),
            "TSV field contains a record delimiter"
        );
        writeln!(output, "{}", row.join("\t"))?;
    }
    output
        .persist(&args.output)
        .with_context(|| format!("write {}", args.output.display()))?;
    Ok(())
}
