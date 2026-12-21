use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

static HEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?$").unwrap());
static OKLCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^oklch\(([0-9]+(?:\.[0-9]+)?) ([0-9]+(?:\.[0-9]+)?) ([0-9]+(?:\.[0-9]+)?)\)$")
        .unwrap()
});

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Color {
    pub hex6: String,
    pub css: String,
    pub dart: String,
    pub argb: u32,
}

impl Color {
    pub fn parse(raw: &str) -> Result<Self> {
        let [r, g, b, a] = if HEX.is_match(raw) {
            let byte = |offset| u8::from_str_radix(&raw[offset..offset + 2], 16);
            [
                byte(1)?,
                byte(3)?,
                byte(5)?,
                if raw.len() == 9 { byte(7)? } else { 255 },
            ]
        } else {
            let captures = OKLCH.captures(raw).with_context(|| {
                format!("unsupported color {raw:?}; use #RRGGBB, #RRGGBBAA or oklch(L C H)")
            })?;
            let l: f64 = captures[1].parse()?;
            let c: f64 = captures[2].parse()?;
            let h: f64 = captures[3].parse()?;
            ensure!(
                (0.0..=1.0).contains(&l) && c.is_finite() && h.is_finite(),
                "{raw:?} needs a lightness from 0 to 1 and finite chroma and hue"
            );
            let h = h * std::f64::consts::PI / 180.0;
            let (a, b) = (c * h.cos(), c * h.sin());
            // https://bottosson.github.io/posts/oklab/
            let v1 = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
            let v2 = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
            let v3 = (l - 0.0894841775 * a - 1.291485548 * b).powi(3);
            let encoded = [
                4.0767416621 * v1 - 3.3077115913 * v2 + 0.2309699292 * v3,
                -1.2684380046 * v1 + 2.6097574011 * v2 - 0.3413193965 * v3,
                -0.0041960863 * v1 - 0.7034186147 * v2 + 1.707614701 * v3,
            ]
            .map(|linear| {
                if linear <= 0.0031308 {
                    12.92 * linear
                } else {
                    1.055 * linear.powf(1.0 / 2.4) - 0.055
                }
            });
            let half_step = 0.5 / 255.0;
            ensure!(
                encoded
                    .iter()
                    .all(|v| (-half_step..=1.0 + half_step).contains(v)),
                "{raw:?} lies outside sRGB; lower its chroma until it fits"
            );
            let [r, g, b] = encoded.map(|value| (value * 255.0).round() as u8);
            [r, g, b, 255]
        };
        Ok(Self::from_bytes([a, r, g, b]))
    }

    fn from_bytes(bytes: [u8; 4]) -> Self {
        let [a, r, g, b] = bytes;
        let hex6 = format!("#{r:02x}{g:02x}{b:02x}");
        let argb = u32::from_be_bytes(bytes);
        let css = if a == 255 {
            hex6.clone()
        } else {
            format!("{hex6}{a:02x}")
        };
        Self {
            hex6,
            css,
            dart: format!("0x{argb:08X}"),
            argb,
        }
    }

    pub fn opaque(&self) -> bool {
        self.argb >> 24 == 255
    }

    pub fn composite(&self, backdrop: &Self) -> Self {
        let [a, r, g, b] = self.argb.to_be_bytes();
        let [_, br, bg, bb] = backdrop.argb.to_be_bytes();
        let a = f64::from(a) / 255.0;
        let blend = |fg: u8, bg: u8| (f64::from(fg) * a + f64::from(bg) * (1.0 - a)).round() as u8;
        Self::from_bytes([255, blend(r, br), blend(g, bg), blend(b, bb)])
    }

    fn channels(&self) -> [f64; 3] {
        let [_, r, g, b] = self.argb.to_be_bytes();
        [r, g, b].map(|value| f64::from(value) / 255.0)
    }

    fn luminance(&self) -> f64 {
        let [r, g, b] = self.channels().map(|v| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    pub fn ratio(&self, background: &Self) -> f64 {
        let (l1, l2) = (self.luminance(), background.luminance());
        (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
    }

    fn apca_y(&self) -> f64 {
        let [r, g, b] = self.channels().map(|v| v.powf(2.4));
        let raw = 0.2126729 * r + 0.7151522 * g + 0.072175 * b;
        if raw > 0.022 {
            raw
        } else {
            raw + (0.022 - raw).powf(1.414)
        }
    }

    pub fn apca(&self, background: &Self) -> f64 {
        let (text, bg) = (self.apca_y(), background.apca_y());
        if (bg - text).abs() < 0.0005 {
            return 0.0;
        }
        if bg > text {
            let sapc = (bg.powf(0.56) - text.powf(0.57)) * 1.14;
            if sapc < 0.1 {
                0.0
            } else {
                (sapc - 0.027) * 100.0
            }
        } else {
            let sapc = (bg.powf(0.65) - text.powf(0.62)) * 1.14;
            if sapc > -0.1 {
                0.0
            } else {
                (sapc + 0.027) * 100.0
            }
        }
    }
}
