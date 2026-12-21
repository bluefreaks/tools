use crate::color::Color;
use anyhow::{Context, Result, ensure};
use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FrontMatter {
    colors: IndexMap<String, String>,
    rounded: IndexMap<String, String>,
    spacing: IndexMap<String, String>,
    typography: IndexMap<String, RawTypography>,
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "description")]
    _description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawTypography {
    font_family: String,
    font_size: String,
    font_weight: u16,
    letter_spacing: String,
    line_height: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Typography {
    pub font_family: String,
    pub font_size: f64,
    pub font_weight: u16,
    pub letter_spacing: f64,
    pub line_height: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Rules {
    pub aliases: Vec<String>,
    pub modes: [String; 2],
    pub groups: Vec<String>,
    pub rounded: BTreeMap<String, [f64; 2]>,
    pub typography_default_min: f64,
    pub typography_min: BTreeMap<String, f64>,
}

#[derive(Serialize)]
pub struct Semantic {
    pub refs: IndexMap<String, String>,
    pub colors: IndexMap<String, Color>,
}

#[derive(Serialize)]
pub struct Model {
    pub palette: IndexMap<String, Color>,
    pub modes: IndexMap<String, Semantic>,
    pub groups: IndexMap<String, IndexMap<String, IndexMap<String, Color>>>,
    pub rounded: IndexMap<String, f64>,
    pub spacing: IndexMap<String, f64>,
    pub typography: IndexMap<String, Typography>,
}

static PX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(-?[0-9]+(?:\.[0-9]+)?)px$").unwrap());
static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*(?:-[A-Za-z0-9_]+)*$").unwrap());

fn px(value: &str) -> Result<f64> {
    let m = PX
        .captures(value)
        .with_context(|| format!("expected a px dimension, got {value:?}"))?;
    let number: f64 = m[1].parse()?;
    ensure!(number.is_finite(), "expected a finite dimension");
    Ok(number)
}

fn dimensions(values: IndexMap<String, String>) -> Result<IndexMap<String, f64>> {
    values
        .into_iter()
        .map(|(name, value)| {
            ensure!(TOKEN.is_match(&name), "invalid token name {name:?}");
            let value = px(&value).with_context(|| name.clone())?;
            ensure!(value >= 0.0, "{name}: negative dimension");
            Ok((name, value))
        })
        .collect()
}

fn reference(raw: &str) -> Option<&str> {
    raw.strip_prefix("{colors.")
        .and_then(|value| value.strip_suffix('}'))
}

fn check_alias(colors: &IndexMap<String, String>, name: &str) -> Result<()> {
    let mut current = name;
    let mut trail = Vec::new();
    loop {
        ensure!(
            !trail.contains(&current),
            "cyclic color reference through {current:?}"
        );
        trail.push(current);
        let value = colors
            .get(current)
            .with_context(|| format!("unknown color reference {current:?}"))?;
        if let Some(next) = reference(value) {
            current = next;
        } else {
            Color::parse(value).with_context(|| format!("colors.{current}"))?;
            return Ok(());
        }
    }
}

pub fn parse(markdown: &str, rules: &Rules) -> Result<Model> {
    let (yaml, _) = markdown
        .strip_prefix("---\n")
        .and_then(|text| text.split_once("\n---\n"))
        .context("design document must start with YAML front matter")?;
    let raw: FrontMatter = serde_saphyr::from_str(yaml).context("invalid front matter")?;
    let variants: Vec<String> = rules
        .modes
        .iter()
        .chain(&rules.groups)
        .map(|name| format!("{name}-"))
        .collect();
    let mut palette = IndexMap::new();
    for (name, value) in &raw.colors {
        ensure!(TOKEN.is_match(name), "invalid color token name {name:?}");
        if rules.aliases.contains(name) {
            check_alias(&raw.colors, name)?;
        } else if !variants.iter().any(|prefix| name.starts_with(prefix)) {
            palette.insert(
                name.clone(),
                Color::parse(value).with_context(|| format!("colors.{name}"))?,
            );
        }
    }

    let mut modes = IndexMap::new();
    for mode in &rules.modes {
        let mut entry = Semantic {
            refs: IndexMap::new(),
            colors: IndexMap::new(),
        };
        let prefix = format!("{mode}-");
        for (key, raw) in &raw.colors {
            if let Some(name) = key.strip_prefix(&prefix) {
                let target = reference(raw).filter(|target| palette.contains_key(*target))
                    .with_context(|| format!("semantic token {key:?} must reference a palette primitive, received {raw:?}"))?;
                entry.refs.insert(name.to_owned(), target.to_owned());
                entry
                    .colors
                    .insert(name.to_owned(), palette[target].clone());
            }
        }
        modes.insert(mode.clone(), entry);
    }
    let [first, second] = &rules.modes;
    ensure!(
        first != second
            && !modes[first].refs.is_empty()
            && modes[first].refs.len() == modes[second].refs.len()
            && modes[first]
                .refs
                .keys()
                .all(|key| modes[second].refs.contains_key(key)),
        "semantic keys do not match across modes"
    );

    let mut groups = IndexMap::new();
    for name in &rules.groups {
        let mut shades: IndexMap<String, IndexMap<String, Color>> = IndexMap::new();
        for (key, raw) in &raw.colors {
            if let Some(rest) = key.strip_prefix(&format!("{name}-")) {
                let (hue, mode) = rest
                    .rsplit_once('-')
                    .with_context(|| format!("invalid hue token {key:?}"))?;
                ensure!(
                    hue.bytes().all(|b| b.is_ascii_lowercase())
                        && !hue.is_empty()
                        && modes.contains_key(mode),
                    "invalid hue token {key:?}"
                );
                shades
                    .entry(hue.to_owned())
                    .or_default()
                    .insert(mode.to_owned(), Color::parse(raw)?);
            }
        }
        ensure!(!shades.is_empty(), "no {name} hues");
        ensure!(
            shades.values().all(|shade| shade.len() == modes.len()),
            "{name}: missing hue mode"
        );
        groups.insert(name.clone(), shades);
    }
    let rounded = dimensions(raw.rounded)?;
    for (name, [min, max]) in &rules.rounded {
        if let Some(value) = rounded.get(name) {
            ensure!(
                (min..=max).contains(&value),
                "rounded.{name} ({value}px) must be between {min}px and {max}px"
            );
        }
    }
    let typography = raw
        .typography
        .into_iter()
        .map(|(name, role)| {
            ensure!(TOKEN.is_match(&name), "invalid typography token {name:?}");
            let floor = rules
                .typography_min
                .get(&name)
                .copied()
                .unwrap_or(rules.typography_default_min);
            let size = px(&role.font_size)?;
            ensure!(
                size >= floor && size > 0.0,
                "typography.{name}.fontSize ({size}px) is below minimum floor {floor}px"
            );
            ensure!(
                (100..=900).contains(&role.font_weight) && role.font_weight.is_multiple_of(100),
                "typography.{name}.fontWeight must be a multiple of 100 between 100 and 900"
            );
            ensure!(
                role.line_height.is_finite() && role.line_height > 0.0,
                "typography.{name}.lineHeight must be positive"
            );
            Ok((
                name,
                Typography {
                    font_family: role.font_family,
                    font_size: size,
                    font_weight: role.font_weight,
                    letter_spacing: px(&role.letter_spacing)?,
                    line_height: role.line_height,
                },
            ))
        })
        .collect::<Result<_>>()?;
    Ok(Model {
        palette,
        modes,
        groups,
        rounded,
        spacing: dimensions(raw.spacing)?,
        typography,
    })
}
