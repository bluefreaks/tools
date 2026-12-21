use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Plan {
    pub runtime: PathBuf,
    pub output: PathBuf,
    pub command: Vec<String>,
    pub spec_input: String,
    pub modes: Vec<String>,
    pub styles: Vec<String>,
    pub contrasting_styles: Vec<String>,
    pub special: Vec<(String, String, Option<String>)>,
    pub boundaries: Vec<i32>,
    pub boundary_style: String,
    pub ring_styles: [String; 2],
    pub ring_step: usize,
    pub cusp_step: usize,
    pub forward_step: usize,
    pub forward_axes: Vec<[f64; 2]>,
    pub forward_extras: Vec<[f64; 3]>,
    pub srgb_samples: Vec<[u8; 3]>,
    pub color_names: Vec<String>,
    pub parse_inputs: Vec<String>,
}

#[derive(Serialize)]
struct Request<'a> {
    method: &'a str,
    args: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Preset {
    id: String,
    seed_hex: String,
    #[serde(rename = "nameEn")]
    _name_en: String,
    #[serde(rename = "nameJa")]
    _name_ja: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PaletteCase<'a> {
    brightness: &'a str,
    high_contrast: bool,
    label: String,
    palette: Palette<'a>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Palette<'a> {
    Default {
        style: &'a str,
    },
    Custom {
        #[serde(rename = "seedHex")]
        seed_hex: &'a str,
        style: &'a str,
    },
    Cylindrical {
        axes: [f64; 3],
        style: &'a str,
    },
}

fn batch(
    command: &[String],
    runtime: &Path,
    requests: &[Request<'_>],
) -> Result<Vec<Box<RawValue>>> {
    let (program, arguments) = command
        .split_first()
        .context("conformance needs an evaluator command")?;
    let mut child = Command::new(program)
        .args(arguments)
        .arg(runtime)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting evaluator {program}"))?;
    let input = serde_json::to_vec(requests)?;
    let mut stdin = child.stdin.take().context("missing evaluator input")?;
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .context("missing evaluator output")?
        .read_to_end(&mut output)?;
    ensure!(child.wait()?.success(), "conformance evaluator failed");
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("conformance input thread panicked"))??;
    let results: Vec<Box<RawValue>> =
        serde_json::from_slice(&output).context("invalid conformance evaluator reply")?;
    ensure!(
        results.len() == requests.len(),
        "conformance evaluator returned the wrong number of rows"
    );
    Ok(results)
}

fn palette_cases<'a>(plan: &'a Plan, presets: &'a [Preset]) -> Vec<PaletteCase<'a>> {
    let mut cases = Vec::new();
    for style in &plan.styles {
        for mode in &plan.modes {
            for (high_contrast, variant) in [(false, "std"), (true, "hc")] {
                cases.push(PaletteCase {
                    brightness: mode,
                    high_contrast,
                    label: format!("default:{style}:{mode}:{variant}"),
                    palette: Palette::Default { style },
                });
            }
        }
    }
    for preset in presets {
        let Preset { id, seed_hex, .. } = preset;
        for style in &plan.styles {
            for mode in &plan.modes {
                cases.push(PaletteCase {
                    brightness: mode,
                    high_contrast: false,
                    label: format!("preset:{id}:{style}:{mode}:std"),
                    palette: Palette::Custom { seed_hex, style },
                });
            }
        }
        for mode in &plan.modes {
            for style in &plan.contrasting_styles {
                cases.push(PaletteCase {
                    brightness: mode,
                    high_contrast: true,
                    label: format!("preset:{id}:{style}:{mode}:hc"),
                    palette: Palette::Custom { seed_hex, style },
                });
            }
        }
    }
    let standard = &plan.styles[0];
    for (name, seed_hex, contrasting_style) in &plan.special {
        for mode in &plan.modes {
            cases.push(PaletteCase {
                brightness: mode,
                high_contrast: false,
                label: format!("special:{name}:{standard}:{mode}:std"),
                palette: Palette::Custom {
                    seed_hex,
                    style: standard,
                },
            });
            if let Some(style) = contrasting_style {
                cases.push(PaletteCase {
                    brightness: mode,
                    high_contrast: true,
                    label: format!("special:{name}:{style}:{mode}:hc"),
                    palette: Palette::Custom { seed_hex, style },
                });
            }
        }
    }
    let boundary = &plan.boundary_style;
    for &hue in &plan.boundaries {
        for mode in &plan.modes {
            cases.push(PaletteCase {
                brightness: mode,
                high_contrast: false,
                label: format!("warm-boundary:{hue}deg:{mode}"),
                palette: Palette::Cylindrical {
                    axes: [f64::from(hue), 0.85, 0.62],
                    style: boundary,
                },
            });
        }
    }
    for (index, hue) in (0..360).step_by(plan.ring_step).enumerate() {
        let style = &plan.ring_styles[index % plan.ring_styles.len()];
        for mode in &plan.modes {
            cases.push(PaletteCase {
                brightness: mode,
                high_contrast: false,
                label: format!("ring:{hue}deg:{style}:{mode}"),
                palette: Palette::Cylindrical {
                    axes: [f64::from(hue), 0.7, 0.62],
                    style,
                },
            });
        }
    }
    cases
}

pub fn generate(plan: &Plan, runtime: &Path, spec: &Value) -> Result<String> {
    ensure!(
        !plan.modes.is_empty()
            && !plan.styles.is_empty()
            && plan.ring_step > 0
            && plan.cusp_step > 0
            && plan.forward_step > 0,
        "invalid conformance axes"
    );
    let presets: Vec<Preset> =
        serde_json::from_value(spec.get("presets").context("missing presets")?.clone())?;
    let mut requests = Vec::new();
    let mut layout = Vec::new();
    let mut push = |group, method, args| {
        requests.push(Request { method, args });
        layout.push(group);
    };
    for deg in (0..360).step_by(plan.cusp_step) {
        push("cuspVectors", "cusp", json!([deg]));
    }
    for hex in presets
        .iter()
        .map(|item| &item.seed_hex)
        .chain(&plan.color_names)
    {
        push("naturalColorNameVectors", "name", json!([hex]));
    }
    for hue in (0..360).step_by(plan.forward_step) {
        for [s, l] in &plan.forward_axes {
            push("okhslToSrgbVectors", "forward", json!([hue, s, l]));
        }
    }
    for [h, s, l] in &plan.forward_extras {
        push("okhslToSrgbVectors", "forward", json!([h, s, l]));
    }
    for case in palette_cases(plan, &presets) {
        push("paletteVectors", "palette", json!([case]));
    }
    for raw in &plan.parse_inputs {
        push("parseHexVectors", "parse", json!([raw]));
    }
    for channels in &plan.srgb_samples {
        push("srgbToOkhslVectors", "reverse", json!(channels));
    }
    let vectors = batch(&plan.command, runtime, &requests)?;
    // Preserve the evaluator's shortest numeric representation and indent each row uniformly.
    let mut result = String::from("{\n");
    let mut groups = layout.iter().zip(&vectors).peekable();
    while let Some((name, first)) = groups.next() {
        result.push_str(&format!("  \"{name}\": [\n"));
        for row in std::iter::once(first).chain(std::iter::from_fn(|| {
            if groups
                .peek()
                .is_some_and(|(following, _)| *following == name)
            {
                groups.next().map(|(_, row)| row)
            } else {
                None
            }
        })) {
            let value: Value = serde_json::from_str(row.get())?;
            ensure!(value.is_object(), "expected a conformance vector object");
            if !result.ends_with("[\n") {
                result.truncate(result.len() - 1);
                result.push_str(",\n");
            }
            for line in format_vector(row)?.lines() {
                result.push_str("    ");
                result.push_str(line);
                result.push('\n');
            }
        }
        result.push_str(if groups.peek().is_some() {
            "  ],\n"
        } else {
            "  ]\n"
        });
    }
    result.push_str("}\n");
    Ok(result)
}

fn format_vector(raw: &RawValue) -> Result<String> {
    // Deserialize leaves as raw JSON so that formatting doesn't round JS numbers again.
    fn indent(raw: &RawValue, depth: usize) -> Result<String> {
        let gap = "  ".repeat(depth);
        if raw.get().starts_with('{') {
            let children: indexmap::IndexMap<String, Box<RawValue>> =
                serde_json::from_str(raw.get())?;
            let rows = children
                .iter()
                .map(|(key, value)| {
                    Ok(format!(
                        "{gap}  {}: {}",
                        serde_json::to_string(key)?,
                        indent(value, depth + 1)?
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            if rows.is_empty() {
                return Ok("{}".to_owned());
            }
            return Ok(format!("{{\n{}\n{gap}}}", rows.join(",\n")));
        }
        Ok(raw.get().to_owned())
    }
    indent(raw, 0)
}
