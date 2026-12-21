use crate::source::ObjectKind;
use crate::{
    place::{Place, first_tag},
    policy::{Policy, Tags, tag},
};
use anyhow::{Context, Result, ensure};
use geo::{BoundingRect, Contains, MultiPolygon, Validation, indexed::IntervalTreeMultiPolygon};
use geojson::Feature;
use rstar::{AABB, RTree, primitives::GeomWithData};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::Path,
    process::Command,
};

pub fn localities(
    policy: &Policy,
    osmium: &Path,
    source: &Path,
    boundaries: &HashSet<(ObjectKind, i64)>,
    places: &[Place],
) -> Result<Vec<Vec<String>>> {
    let mut names = vec![vec![HashSet::new(); policy.boundaries.len()]; places.len()];
    if policy.boundaries.is_empty() || boundaries.is_empty() || places.is_empty() {
        return Ok(vec![
            vec![String::new(); policy.boundaries.len()];
            places.len()
        ]);
    }
    let scratch = tempfile::tempdir()?;
    let boundary_file = scratch.path().join("boundaries.osm.pbf");
    let features_file = scratch.path().join("boundaries.geojsonseq");
    let config_file = scratch.path().join("export.json");
    fs::write(
        &config_file,
        r#"{"area_tags":["boundary=administrative"],"linear_tags":false}"#,
    )?;
    run(Command::new(osmium)
        .args([
            "tags-filter",
            "--no-progress",
            "--remove-tags",
            "--input-format=pbf",
            "--output",
        ])
        .arg(&boundary_file)
        .arg("--")
        .arg(source)
        .arg("wr/boundary=administrative"))?;
    run(Command::new(osmium)
        .args([
            "export",
            "--no-progress",
            "--geometry-types=polygon",
            "--attributes=type,id",
            "--output-format=geojsonseq",
            "--config",
        ])
        .arg(&config_file)
        .arg("--output")
        .arg(&features_file)
        .arg("--")
        .arg(&boundary_file))?;

    let index = RTree::bulk_load(
        places
            .iter()
            .enumerate()
            .map(|(index, place)| {
                GeomWithData::new([place.node.location.x(), place.node.location.y()], index)
            })
            .collect(),
    );
    for (line, feature) in BufReader::new(File::open(features_file)?)
        .lines()
        .enumerate()
    {
        let feature = feature?;
        let feature: Feature = serde_json::from_str(feature.trim_start_matches('\u{1e}'))
            .with_context(|| format!("invalid Osmium feature at line {}", line + 1))?;
        let properties = feature.properties.unwrap_or_default();
        let kind = match properties.get("@type").and_then(serde_json::Value::as_str) {
            Some("way") => ObjectKind::Way,
            Some("relation") => ObjectKind::Relation,
            _ => anyhow::bail!("unexpected Osmium polygon source type at line {}", line + 1),
        };
        let id = properties
            .get("@id")
            .and_then(serde_json::Value::as_i64)
            .with_context(|| format!("missing Osmium polygon source ID at line {}", line + 1))?;
        if !boundaries.contains(&(kind, id)) {
            continue;
        }
        let tags: Tags = properties
            .into_iter()
            .filter_map(|(key, value)| value.as_str().map(|value| (key, value.to_owned())))
            .collect();
        if tag(&tags, "boundary") != "administrative" {
            continue;
        }
        let name = first_tag(&tags, &policy.boundary_names);
        let Some((level, rule)) = policy
            .boundaries
            .iter()
            .enumerate()
            .find(|(_, rule)| rule.level == tag(&tags, "admin_level"))
        else {
            continue;
        };
        if name.is_empty()
            || !rule.name.is_match(name)
            || rule
                .code
                .as_ref()
                .zip(rule.code_key.as_ref())
                .is_some_and(|(pattern, key)| !pattern.is_match(tag(&tags, key)))
        {
            continue;
        }
        let geometry = feature
            .geometry
            .context("missing administrative boundary geometry")?;
        let polygon = match geometry.value {
            value @ geojson::GeometryValue::Polygon { .. } => MultiPolygon(vec![value.try_into()?]),
            value @ geojson::GeometryValue::MultiPolygon { .. } => value.try_into()?,
            _ => anyhow::bail!("expected polygonal administrative boundary"),
        };
        let Some(bounds) = polygon.bounding_rect() else {
            continue;
        };
        let envelope = AABB::from_corners(
            [bounds.min().x, bounds.min().y],
            [bounds.max().x, bounds.max().y],
        );
        let mut candidates = index.locate_in_envelope(envelope).peekable();
        if candidates.peek().is_none() || !polygon.is_valid() {
            continue;
        }
        let polygon = IntervalTreeMultiPolygon::new(&polygon);
        for point in candidates {
            if polygon.contains(&places[point.data].node.location) {
                names[point.data][level].insert(name.to_owned());
            }
        }
    }
    Ok(names
        .into_iter()
        .map(|levels| {
            levels
                .into_iter()
                .map(|names| {
                    if names.len() == 1 {
                        names.into_iter().next().unwrap()
                    } else {
                        String::new()
                    }
                })
                .collect()
        })
        .collect())
}

fn run(command: &mut Command) -> Result<()> {
    let description = format!(
        "{:?} {:?}",
        command.get_program(),
        command.get_args().next()
    );
    let status = command
        .status()
        .with_context(|| format!("start {description}"))?;
    ensure!(status.success(), "{description} exited with {status}");
    Ok(())
}
