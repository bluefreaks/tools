use anyhow::{Result, ensure};
use image::{Rgb, RgbImage, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::contact::{self, Settings as ContactSettings};
use crate::raster::{Grid, block_average, oklab, smooth};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub alpha: [f64; 2],
    pub crop_alpha: f64,
    pub edge_extension: usize,
    pub rim_fraction: f64,
    pub control_scale: f64,
    pub reference: [f64; 2],
    pub contact: ContactSettings,
    pub accents: AccentSettings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccentSettings {
    radius: usize,
    lift: [f64; 2],
    colors: Vec<Color>,
    core: Core,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Color {
    rgb: [u8; 3],
    hue_gate: [f64; 2],
    shift: [f64; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Core {
    lightness: [f64; 2],
    lift: [f64; 2],
    chroma: [f64; 2],
    depth: [f64; 2],
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    Contain,
    Cover,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "profile", rename_all = "snake_case", deny_unknown_fields)]
pub enum Gradient {
    Constant,
    SmoothstepToRow { bottom: usize },
    SquaredSmoothstep,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub band: f64,
    pub height: f64,
    pub fit: Fit,
    pub gradient: Gradient,
}

struct Bounds {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

#[derive(Serialize)]
pub struct Geometry {
    contact_top: f64,
    x: f64,
    y: f64,
    radius: f64,
}

pub struct Output {
    pub color: RgbaImage,
    pub controls: RgbImage,
    pub profile: RgbImage,
    pub geometry: Geometry,
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        for value in [self.crop_alpha, self.rim_fraction, self.control_scale] {
            ensure!(
                value > 0.0 && value <= 1.0,
                "invalid matte scale or fraction {value}"
            );
        }
        ensure!(
            self.edge_extension <= 64,
            "edge extension exceeds 64 pixels"
        );
        ensure!(
            self.accents.radius <= 64 && self.accents.colors.len() <= 16,
            "accent filter exceeds its limits"
        );
        ensure!(
            self.reference.iter().all(|v| v.is_finite() && *v > 0.0),
            "invalid reference dimensions"
        );
        ensure!(
            self.alpha[0] >= 0.0 && self.alpha[1] <= 1.0,
            "alpha range must lie within 0..=1"
        );
        let core = &self.accents.core;
        for [low, high] in [
            self.alpha,
            self.accents.lift,
            core.lightness,
            core.lift,
            core.chroma,
            core.depth,
        ]
        .into_iter()
        .chain(
            self.accents
                .colors
                .iter()
                .flat_map(|c| [c.hue_gate, c.shift]),
        ) {
            ensure!(
                low.is_finite() && high.is_finite() && low < high,
                "expected an increasing range"
            );
        }
        self.contact.validate()
    }
}

pub fn make(
    black: &RgbImage,
    white: &RgbImage,
    settings: &Settings,
    options: &Options,
) -> Result<Output> {
    ensure!(
        black.dimensions() == white.dimensions(),
        "background renders differ in size"
    );
    ensure!(
        (0.0..1.0).contains(&options.band) && options.band > 0.0,
        "invalid contact band"
    );
    ensure!(
        options.height > 0.0 && options.height <= 1.0,
        "invalid fitted height"
    );
    let grid = Grid {
        width: black.width() as usize,
        height: black.height() as usize,
    };
    ensure!(
        grid.width * grid.height <= 10_000_000,
        "matte exceeds 10 million pixels"
    );
    let mut alpha = grid.zero();
    let mut color = vec![[0.0f32; 3]; alpha.len()];
    let [low, high] = settings.alpha;
    for (i, (dark, light)) in black.pixels().zip(white.pixels()).enumerate() {
        let spread: i32 = dark
            .0
            .into_iter()
            .zip(light.0)
            .map(|(d, l)| i32::from(l) - i32::from(d))
            .sum();
        let coverage = 1.0 - f64::from(spread) / 765.0;
        let opacity = ((coverage - low) / (high - low)).clamp(0.0, 1.0);
        alpha[i] = opacity as f32;
        color[i] = dark
            .0
            .map(|c| (f64::from(c) / 255.0 / opacity.max(0.001)).min(1.0) as f32);
    }

    let bounds = crop(&grid, &alpha, settings.crop_alpha)?;
    let Bounds {
        left,
        top,
        width,
        height,
    } = bounds;
    let by_width = settings.reference[0] / width as f64;
    let by_height = settings.reference[1] * options.height / height as f64;
    let unit = 1.0
        / match options.fit {
            Fit::Contain => by_width.min(by_height),
            Fit::Cover => by_width.max(by_height),
        };
    let cropped: Vec<_> = alpha
        .chunks_exact(grid.width)
        .skip(top)
        .take(height)
        .flat_map(|row| row[left..left + width].iter().copied())
        .collect();
    let curve = contact::scan(
        &cropped,
        width,
        height,
        options.band,
        unit,
        &settings.contact,
    )?;
    let depths = grid.distance(|i| {
        let x = i % grid.width;
        let y = i / grid.width;
        let resting = x
            .checked_sub(left)
            .and_then(|x| curve.contact.get(x).copied().flatten())
            .is_some_and(|contact| y as f64 - top as f64 + 0.5 >= contact);
        alpha[i] < 0.5 && !resting
    });
    let accents = accents(&grid, &settings.accents, &color, &alpha, &depths);
    let rim_width = width as f64 * settings.rim_fraction;
    let mut image = RgbaImage::new(width as u32, height as u32);
    let mut controls = RgbImage::new(width as u32, height as u32);
    for y in 0..height {
        let gradient = gradient(&options.gradient, top, height, y);
        for x in 0..width {
            let i = (top + y) * grid.width + left + x;
            let a = quantize(f64::from(alpha[i]));
            if a != 0 {
                let [r, g, b] = color[i].map(|v| quantize(f64::from(v)));
                image.put_pixel(x as u32, y as u32, Rgba([r, g, b, a]));
            }
            let depth = f64::from(depths[i]);
            let rim = if depth > 0.0 {
                1.0 - smooth([0.0, rim_width], depth - 1.0)
            } else {
                0.0
            };
            controls.put_pixel(
                x as u32,
                y as u32,
                Rgb([gradient, quantize(f64::from(accents[i])), quantize(rim)]),
            );
        }
    }

    extend(&mut image, settings.edge_extension);
    let scale = |side: usize| (side as f64 * settings.control_scale).round().max(1.0) as u32;
    let controls = block_average(&controls, scale(width), scale(height));
    let profile = RgbImage::from_fn(width as u32, 1, |x, _| {
        let reflection = curve.reflection[x as usize];
        let contact = curve.contact[x as usize];
        let encode = |y| quantize((y - curve.band_top) / (height as f64 - curve.band_top));
        Rgb([
            encode(reflection),
            encode(contact.unwrap_or(reflection)),
            if contact.is_some() { 255 } else { 0 },
        ])
    });
    Ok(Output {
        color: image,
        controls,
        profile,
        geometry: Geometry {
            contact_top: curve.band_top / height as f64,
            x: curve.x / width as f64,
            y: curve.y / height as f64,
            radius: curve.radius / width as f64,
        },
    })
}

fn crop(grid: &Grid, alpha: &[f32], minimum: f64) -> Result<Bounds> {
    let mut left = grid.width;
    let mut top = grid.height;
    let mut right = 0;
    let mut bottom = 0;
    for (i, &value) in alpha.iter().enumerate() {
        if f64::from(value) > minimum {
            let x = i % grid.width;
            let y = i / grid.width;
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = y;
        }
    }
    ensure!(top != grid.height, "matte is empty");
    Ok(Bounds {
        left,
        top,
        width: right + 1 - left,
        height: bottom + 1 - top,
    })
}

fn gradient(profile: &Gradient, top: usize, height: usize, y: usize) -> u8 {
    quantize(match *profile {
        Gradient::Constant => 1.0,
        Gradient::SmoothstepToRow { bottom } => {
            let length = bottom as f64 - top as f64;
            let rise = bottom as f64 - (top + y) as f64;
            smooth([0.0, 1.0], if length == 0.0 { 1.0 } else { rise / length })
        }
        Gradient::SquaredSmoothstep => {
            smooth([0.0, 1.0], (height - y) as f64 / height as f64).powi(2)
        }
    })
}

fn quantize(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn extend(image: &mut RgbaImage, passes: usize) {
    let width = image.width();
    let height = image.height();
    let mut covered: Vec<_> = image.pixels().map(|pixel| pixel.0[3] != 0).collect();
    for _ in 0..passes {
        let mut next = covered.clone();
        for y in 0..height {
            for x in 0..width {
                let i = (y * width + x) as usize;
                if covered[i] {
                    continue;
                }
                let mut sums = [0u32; 3];
                let mut count = 0u32;
                for yy in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                    for xx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                        if covered[(yy * width + xx) as usize] {
                            for (sum, value) in sums.iter_mut().zip(image.get_pixel(xx, yy).0) {
                                *sum += u32::from(value);
                            }
                            count += 1;
                        }
                    }
                }
                if count > 0 {
                    next[i] = true;
                    let [r, g, b] = sums.map(|sum| ((sum + count / 2) / count) as u8);
                    image.put_pixel(x, y, Rgba([r, g, b, 0]));
                }
            }
        }
        covered = next;
    }
}

fn accents(
    grid: &Grid,
    settings: &AccentSettings,
    color: &[[f32; 3]],
    alpha: &[f32],
    depth: &[f32],
) -> Vec<f32> {
    let lab: Vec<_> = color.iter().map(|rgb| oklab(rgb.map(f64::from))).collect();
    let lightness: Vec<_> = lab.iter().map(|sample| sample[0] as f32).collect();
    let lift = grid.opening_residual(&lightness, settings.radius);
    let core = &settings.core;
    let mut score: Vec<_> = (0..lab.len())
        .map(|i| {
            let chroma = ((lab[i][1] * lab[i][1] + lab[i][2] * lab[i][2]).sqrt() as f32).into();
            smooth(core.lightness, f64::from(lightness[i]))
                * smooth(core.lift, f64::from(lift[i]))
                * (1.0 - smooth(core.chroma, chroma))
                * smooth(core.depth, f64::from(depth[i]))
        })
        .collect();
    for accent in &settings.colors {
        let [_, a, b] = oklab(accent.rgb.map(|c| f64::from(c) / 255.0));
        let hue = b.atan2(a);
        let (sin, cos) = hue.sin_cos();
        let projection: Vec<_> = lab
            .iter()
            .map(|&[_, a, b]| (a * cos + b * sin) as f32)
            .collect();
        let shifts = grid.opening_residual(&projection, settings.radius);
        for (i, value) in score.iter_mut().enumerate() {
            let delta = lab[i][2].atan2(lab[i][1]) - hue;
            let difference = delta.sin().atan2(delta.cos()).abs().to_degrees();
            let match_hue = f64::from((1.0 - smooth(accent.hue_gate, difference)) as f32);
            *value = value.max(
                match_hue
                    * smooth(accent.shift, f64::from(shifts[i]))
                    * smooth(settings.lift, f64::from(lift[i])),
            );
        }
    }
    let score: Vec<_> = score.into_iter().map(|value| value as f32).collect();
    let filtered = grid.mean3(&grid.mean3(&grid.extrema(&score, 1, f32::max)));
    filtered
        .into_iter()
        .zip(alpha)
        .map(|(value, opacity)| (value * opacity).clamp(0.0, 1.0))
        .collect()
}
