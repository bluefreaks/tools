use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use clap::Parser;
use svgtypes::{PathParser, PathSegment};

#[derive(Parser)]
#[command(about, version)]
struct Args {
    /// SVG with one named path per output constant.
    input: PathBuf,
    /// Output Dart part file.
    #[arg(long)]
    output: PathBuf,
    /// Library URI for the Dart part declaration.
    #[arg(long)]
    part_of: String,
}

fn encode(data: &str) -> Result<String> {
    let mut bytes = Vec::new();
    for path in PathParser::from(data) {
        let (verb, coords): (u8, &[f64]) = match path? {
            PathSegment::MoveTo { abs: true, x, y } => (0, &[x, y]),
            PathSegment::LineTo { abs: true, x, y } => (1, &[x, y]),
            PathSegment::Quadratic {
                abs: true,
                x1,
                y1,
                x,
                y,
            } => (2, &[x1, y1, x, y]),
            PathSegment::CurveTo {
                abs: true,
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => (3, &[x1, y1, x2, y2, x, y]),
            PathSegment::ClosePath { .. } => (4, &[]),
            _ => bail!("expected absolute M, L, Q, C or Z path data"),
        };
        bytes.push(verb);
        for c in coords {
            let rounded = (c * 100.0).round_ties_even();
            ensure!(
                (0.0..=f64::from(u16::MAX)).contains(&rounded),
                "coordinate {c} exceeds the fixed-point range"
            );
            bytes.extend_from_slice(&(rounded as u16).to_le_bytes());
        }
    }
    ensure!(!bytes.is_empty(), "empty path data");
    Ok(STANDARD.encode(bytes))
}

fn generate(args: Args) -> Result<()> {
    ensure!(
        !args.part_of.is_empty()
            && args
                .part_of
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_./-".contains(&c)),
        "invalid Dart part URI"
    );
    let input = fs::read_to_string(&args.input)
        .with_context(|| format!("read {}", args.input.display()))?;
    let svg = roxmltree::Document::parse(&input)?;
    let root = svg.root_element();
    const SVG: &str = "http://www.w3.org/2000/svg";
    ensure!(root.has_tag_name((SVG, "svg")), "expected an SVG document");
    let mut output = format!(
        "// GENERATED CODE - DO NOT MODIFY BY HAND\n\npart of '{}';\n",
        args.part_of,
    );
    let mut ids = HashSet::new();
    for node in root
        .descendants()
        .filter(|node| node.has_tag_name((SVG, "path")))
    {
        if !node.ancestors().all(|ancestor| {
            ancestor.attribute("transform").is_none() && ancestor.attribute("style").is_none()
        }) {
            bail!("flatten path and group transforms before packing");
        }
        let id = node.attribute("id").context("every SVG path needs an id")?;
        let mut chars = id.bytes();
        ensure!(
            chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                && chars.all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            "invalid path id {id}",
        );
        ensure!(ids.insert(id), "duplicate path id {id}");
        let encoded = encode(node.attribute("d").context("missing path data")?)
            .with_context(|| format!("pack {id}"))?;
        output.push_str(&format!("\nconst _{id} =\n"));
        let mut chunks = encoded.as_bytes().chunks(80).peekable();
        while let Some(chunk) = chunks.next() {
            let separator = if chunks.peek().is_some() { "" } else { ";" };
            output.push_str(&format!(
                "    '{}'{}\n",
                std::str::from_utf8(chunk)?,
                separator
            ));
        }
    }
    ensure!(!ids.is_empty(), "no named paths");
    let parent = args
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tempfile = tempfile::NamedTempFile::new_in(parent)?;
    tempfile.write_all(output.as_bytes())?;
    tempfile.persist(&args.output)?;
    Ok(())
}

fn main() -> Result<()> {
    generate(Args::parse())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_fixed_point_coordinates_and_verbs() {
        let encoded = encode("M1.125 2 L3 4 Z").unwrap();
        assert_eq!(
            STANDARD.decode(encoded).unwrap(),
            [0, 112, 0, 200, 0, 1, 44, 1, 144, 1, 4],
        );
    }
}
