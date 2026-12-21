use anyhow::{Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub opaque: f64,
    pub plane_quantile: f64,
    pub footprint_quantile: f64,
    pub reflection_window: f64,
    pub contact_window: f64,
    pub reflection_sigma: f64,
    pub min_radius: f64,
    pub footprint_spread: f64,
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        for value in [
            self.opaque,
            self.plane_quantile,
            self.footprint_quantile,
            self.footprint_spread,
        ] {
            ensure!(
                (0.0..=1.0).contains(&value),
                "contact fraction is outside 0..=1"
            );
        }
        for value in [
            self.reflection_window,
            self.contact_window,
            self.reflection_sigma,
            self.min_radius,
        ] {
            ensure!(
                value.is_finite() && value >= 0.0,
                "invalid contact window or radius"
            );
        }
        Ok(())
    }
}

pub struct Curve {
    pub reflection: Vec<f64>,
    pub contact: Vec<Option<f64>>,
    pub x: f64,
    pub y: f64,
    pub radius: f64,
    pub band_top: f64,
}

pub fn scan(
    alpha: &[f32],
    width: usize,
    height: usize,
    band: f64,
    unit: f64,
    settings: &Settings,
) -> Result<Curve> {
    let mut top = height;
    let mut bottom = 0;
    let mut touches = vec![None; width];
    for (i, &value) in alpha.iter().enumerate() {
        if f64::from(value) > settings.opaque {
            let y = i / width;
            top = top.min(y);
            bottom = bottom.max(y);
            touches[i % width] = Some(y as f64 + 0.5);
        }
    }
    ensure!(
        top != height,
        "matte has no pixels above the contact threshold"
    );
    let band_top = bottom as f64 + 0.5 - (bottom - top) as f64 * band;
    for touch in &mut touches {
        *touch = touch.filter(|&y| y >= band_top);
    }
    let plane = quantile(
        touches.iter().copied().flatten().collect(),
        settings.plane_quantile,
    );
    let mut reflection = vec![plane; width];
    let mut contact = vec![None; width];
    let mut columns = Vec::new();
    let reflection_window = (settings.reflection_window * unit).round() as usize;
    let contact_window = (settings.contact_window * unit).round() as usize;
    for (x, touch) in touches.iter().enumerate() {
        if let Some(y) = *touch {
            columns.push(x as f64 + 0.5);
            reflection[x] = 0.55 * y + 0.45 * window_mean(&touches, x, reflection_window);
            contact[x] = Some(0.6 * y + 0.4 * window_mean(&touches, x, contact_window));
        }
    }
    let sigma = settings.reflection_sigma * unit;
    ensure!(
        sigma <= 1024.0,
        "reflection blur radius exceeds 3072 pixels"
    );
    let x = columns.iter().sum::<f64>() / columns.len() as f64;
    let radius = (settings.min_radius * unit)
        .max((columns[columns.len() - 1] - columns[0]) * settings.footprint_spread);
    let y = quantile(
        contact.iter().copied().flatten().collect(),
        settings.footprint_quantile,
    );
    Ok(Curve {
        reflection: gaussian(reflection, sigma),
        contact,
        x,
        y,
        radius,
        band_top,
    })
}

fn window_mean(touches: &[Option<f64>], x: usize, radius: usize) -> f64 {
    let low = x.saturating_sub(radius);
    let high = x.saturating_add(radius).min(touches.len() - 1);
    let (sum, count) = touches[low..=high]
        .iter()
        .flatten()
        .fold((0.0, 0), |(sum, count), y| (sum + y, count + 1));
    sum / f64::from(count)
}

fn quantile(mut values: Vec<f64>, q: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    let position = (values.len() - 1) as f64 * q;
    let low = position.floor() as usize;
    let high = (low + 1).min(values.len() - 1);
    values[low] + (values[high] - values[low]) * position.fract()
}

fn gaussian(samples: Vec<f64>, sigma: f64) -> Vec<f64> {
    if sigma == 0.0 {
        return samples;
    }
    let radius = (3.0 * sigma).ceil() as isize;
    let weights: Vec<_> = (-radius..=radius)
        .map(|i| (-(i * i) as f64 / (2.0 * sigma * sigma)).exp())
        .collect();
    let total: f64 = weights.iter().sum();
    (0..samples.len())
        .map(|x| {
            (-radius..=radius)
                .zip(&weights)
                .map(|(i, weight)| {
                    weight * samples[(x.saturating_add_signed(i)).min(samples.len() - 1)]
                })
                .sum::<f64>()
                / total
        })
        .collect()
}
