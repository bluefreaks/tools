use crate::{color::Color, model::Model};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Minimum {
    ratio: f64,
    apca: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fills {
    names: Vec<String>,
    surfaces: Minimum,
    inks: Vec<String>,
    minimum: Minimum,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Foregrounds {
    names: Vec<String>,
    minimum: Minimum,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Glass {
    name: String,
    backdrops: BTreeMap<String, String>,
    foregrounds: Vec<String>,
    minimum: Minimum,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct HueRule {
    group: String,
    backdrops: Vec<String>,
    minimum: Minimum,
    inks: Option<Foregrounds>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    foreground: String,
    background: String,
    minimum: Minimum,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    surfaces: Vec<String>,
    exempt: Vec<String>,
    foregrounds: Vec<Foregrounds>,
    fills: Vec<Fills>,
    glass: Vec<Glass>,
    groups: Vec<HueRule>,
    pairs: Vec<Pair>,
}

fn pair(
    mode: &str,
    fg: (&str, &Color),
    bg: (&str, &Color),
    minimum: Minimum,
    failures: &mut Vec<String>,
) {
    for (name, color) in [fg, bg] {
        if !color.opaque() {
            let message = format!("{mode}: {name} ({}) must be opaque", color.css);
            if !failures.contains(&message) {
                failures.push(message);
            }
        }
    }
    if !fg.1.opaque() || !bg.1.opaque() {
        return;
    }
    let label = format!("{mode}: {} ({}) on {} ({})", fg.0, fg.1.css, bg.0, bg.1.css);
    let ratio = fg.1.ratio(bg.1);
    if ratio < minimum.ratio {
        failures.push(format!("{label} is {ratio:.2}:1 (< {}:1)", minimum.ratio));
    }
    if let Some(min) = minimum.apca {
        let contrast = fg.1.apca(bg.1).abs();
        if contrast < min {
            failures.push(format!("{label} is APCA Lc {contrast:.1} (< {min})"));
        }
    }
}

pub fn validate(model: &Model, policy: &Policy) -> Result<()> {
    let roles: Vec<&String> = policy
        .surfaces
        .iter()
        .chain(&policy.exempt)
        .chain(policy.foregrounds.iter().flat_map(|group| &group.names))
        .chain(policy.fills.iter().flat_map(|group| &group.names))
        .chain(policy.glass.iter().map(|group| &group.name))
        .collect();
    let mut failures = Vec::new();
    let classified: BTreeSet<_> = roles.iter().copied().collect();
    ensure!(
        classified.len() == roles.len(),
        "duplicate semantic contrast role"
    );
    for (mode, semantic) in &model.modes {
        let get = |name: &str| {
            semantic
                .colors
                .get(name)
                .with_context(|| format!("contrast role {name:?} names no semantic token"))
        };
        for name in &roles {
            get(name)?;
        }
        for name in semantic.colors.keys() {
            ensure!(
                classified.contains(name),
                "semantic token {name:?} has no contrast role"
            );
        }
        for group in &policy.foregrounds {
            for name in &group.names {
                for background in &policy.surfaces {
                    pair(
                        mode,
                        (name, get(name)?),
                        (background, get(background)?),
                        group.minimum,
                        &mut failures,
                    );
                }
            }
        }
        for group in &policy.fills {
            for name in &group.names {
                let fill = (name.as_str(), get(name)?);
                for background in &policy.surfaces {
                    pair(
                        mode,
                        fill,
                        (background, get(background)?),
                        group.surfaces,
                        &mut failures,
                    );
                }
                for ink in &group.inks {
                    pair(mode, (ink, get(ink)?), fill, group.minimum, &mut failures);
                }
            }
        }
        for glass in &policy.glass {
            let backdrop = Color::parse(
                glass
                    .backdrops
                    .get(mode)
                    .context("missing glass backdrop mode")?,
            )?;
            let composited = get(&glass.name)?.composite(&backdrop);
            let name = format!("{}@worst", glass.name);
            for foreground in &glass.foregrounds {
                pair(
                    mode,
                    (foreground, get(foreground)?),
                    (&name, &composited),
                    glass.minimum,
                    &mut failures,
                );
            }
        }
        for explicit in &policy.pairs {
            pair(
                mode,
                (&explicit.foreground, get(&explicit.foreground)?),
                (&explicit.background, get(&explicit.background)?),
                explicit.minimum,
                &mut failures,
            );
        }
    }
    for group in &policy.groups {
        for (hue, modes) in model
            .groups
            .get(&group.group)
            .context("unknown hue group")?
        {
            for (mode, semantic) in &model.modes {
                let label = format!("{}-{hue}-{mode}", group.group);
                let color = modes.get(mode).context("missing hue mode")?;
                let fill = (label.as_str(), color);
                let get = |name: &str| {
                    semantic
                        .colors
                        .get(name)
                        .with_context(|| format!("unknown token {name:?}"))
                };
                if let Some(inks) = &group.inks {
                    for ink in &inks.names {
                        pair(mode, (ink, get(ink)?), fill, inks.minimum, &mut failures);
                    }
                }
                for backdrop in &group.backdrops {
                    pair(
                        mode,
                        fill,
                        (backdrop, get(backdrop)?),
                        group.minimum,
                        &mut failures,
                    );
                }
            }
        }
    }
    ensure!(
        failures.is_empty(),
        "contrast verification failed:\n{}",
        failures.join("\n")
    );
    Ok(())
}
