use std::fmt::Write;

use anyhow::{Result, ensure};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use image::{Rgba, RgbaImage, imageops};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

use crate::{SHEET, Target, Tile, dark};

const GAP: u32 = 12;
const HEADER: u32 = 32;
const MAX_COLUMNS: u32 = 4;
const MAX_TILE_WIDTH: u32 = 360;
const MAX_PIXELS: u64 = 80_000_000;

pub fn compose(tiles: &[Tile]) -> Result<RgbaImage> {
    let cols = MAX_COLUMNS.min(tiles.len() as u32);
    let rows = (tiles.len() as u32).div_ceil(cols);
    let cell_w = tiles.iter().map(|tile| tile.image.width()).max().unwrap();
    let cell_h = tiles.iter().map(|tile| tile.image.height()).max().unwrap();
    let width = cols * cell_w + (cols + 1) * GAP;
    let height = u64::from(rows) * u64::from(cell_h + HEADER + GAP) + u64::from(GAP);
    ensure!(
        u64::from(width) * height <= MAX_PIXELS,
        "contact sheet exceeds {MAX_PIXELS} pixels"
    );
    let mut sheet = RgbaImage::from_pixel(width, height as u32, Rgba([18, 22, 30, 255]));
    for (index, tile) in tiles.iter().enumerate() {
        let index = index as u32;
        let x = GAP + index % cols * (cell_w + GAP);
        let y = GAP + index / cols * (cell_h + HEADER + GAP);
        let stripe = if tile.reference {
            Rgba([245, 158, 11, 255])
        } else if tile.dark {
            Rgba([129, 140, 248, 255])
        } else {
            Rgba([56, 189, 248, 255])
        };
        for yy in y..y + HEADER {
            let color = if yy < y + 3 {
                stripe
            } else {
                Rgba([30, 37, 48, 255])
            };
            for xx in x..x + cell_w {
                sheet.put_pixel(xx, yy, color);
            }
        }
        let max_chars = cell_w.saturating_sub(16) / 8;
        for (index, c) in tile.label.chars().take(max_chars as usize).enumerate() {
            let glyph = BASIC_FONTS.get(c).or_else(|| BASIC_FONTS.get('?')).unwrap();
            for (dy, row) in glyph.into_iter().enumerate() {
                for dx in 0..8 {
                    if row & (1 << dx) != 0 {
                        sheet.put_pixel(
                            x + 8 + 8 * index as u32 + dx,
                            y + 8 + 2 * dy as u32,
                            Rgba([232, 238, 248, 255]),
                        );
                        sheet.put_pixel(
                            x + 8 + 8 * index as u32 + dx,
                            y + 9 + 2 * dy as u32,
                            Rgba([232, 238, 248, 255]),
                        );
                    }
                }
            }
        }
        imageops::overlay(
            &mut sheet,
            &tile.image,
            (x + (cell_w - tile.image.width()) / 2).into(),
            (y + HEADER).into(),
        );
    }
    Ok(sheet)
}

pub fn fit_image(image: RgbaImage) -> RgbaImage {
    if image.width() <= MAX_TILE_WIDTH {
        return image;
    }
    let scale = f64::from(image.width()) / f64::from(MAX_TILE_WIDTH);
    let height = (f64::from(image.height()) / scale).round().max(1.0) as u32;
    let step_y = f64::from(image.height()) / f64::from(height);
    RgbaImage::from_fn(MAX_TILE_WIDTH, height, |x, y| {
        let x0 = (f64::from(x) * scale) as u32;
        let x1 = ((f64::from(x + 1) * scale) as u32)
            .max(x0 + 1)
            .min(image.width());
        let y0 = (f64::from(y) * step_y) as u32;
        let y1 = ((f64::from(y + 1) * step_y) as u32)
            .max(y0 + 1)
            .min(image.height());
        let mut sums = [0u64; 4];
        for yy in y0..y1 {
            for xx in x0..x1 {
                for (sum, channel) in sums.iter_mut().zip(image.get_pixel(xx, yy).0) {
                    *sum += u64::from(channel);
                }
            }
        }
        let count = u64::from(x1 - x0) * u64::from(y1 - y0);
        Rgba(sums.map(|sum| (sum as f64 * (1.0 / count as f64)) as u8))
    })
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn index(title: &str, targets: &[Target]) -> String {
    let total: usize = targets.iter().map(|target| target.shots.len()).sum();
    let title = escape(title);
    let mut html = format!(
        "<!doctype html>\n<html lang=\"en\">\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<title>{title} ({total} shots)</title>\n<style>{}</style>\n<header><h1>{title}</h1><nav>\n",
        include_str!("index.css"),
    );
    for (index, target) in targets.iter().enumerate() {
        writeln!(
            html,
            "<a href=\"#target-{index}\">{} ({})</a>",
            escape(&target.name),
            target.shots.len()
        )
        .unwrap();
    }
    html.push_str("</nav></header><main>\n");
    for (index, target) in targets.iter().enumerate() {
        let name = escape(&target.name);
        let dir = utf8_percent_encode(&target.name, NON_ALPHANUMERIC);
        writeln!(html, "<section id=\"target-{index}\"><h2>{name}</h2>").unwrap();
        if target.has_sheet {
            writeln!(html, "<details open><summary>Contact sheet</summary><a href=\"{dir}/{SHEET}\"><img loading=\"lazy\" src=\"{dir}/{SHEET}\" alt=\"{name} contact sheet\"></a></details>").unwrap();
        }
        html.push_str("<div class=\"grid\">\n");
        for shot in &target.shots {
            let label = escape(&shot.name);
            let url = utf8_percent_encode(&shot.name, NON_ALPHANUMERIC);
            let mode = if dark(&shot.name) { "Dark" } else { "Light" };
            writeln!(html, "<figure><figcaption>{mode} · {label} · {}×{}</figcaption><a href=\"{dir}/{url}.png\"><img loading=\"lazy\" src=\"{dir}/{url}.png\" alt=\"{label}\"></a></figure>", shot.width, shot.height).unwrap();
        }
        html.push_str("</div></section>\n");
    }
    html.push_str("</main></html>\n");
    html
}
