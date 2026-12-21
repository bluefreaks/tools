use std::ops::RangeInclusive;

pub struct Grid {
    pub width: usize,
    pub height: usize,
}

impl Grid {
    pub fn zero(&self) -> Vec<f32> {
        vec![0.0; self.width * self.height]
    }

    fn coordinates(&self, index: usize) -> (usize, usize) {
        (index % self.width, index / self.width)
    }

    fn window(mid: usize, radius: usize, bound: usize) -> RangeInclusive<usize> {
        mid.saturating_sub(radius)..=mid.saturating_add(radius).min(bound - 1)
    }

    pub fn extrema(&self, source: &[f32], radius: usize, combine: fn(f32, f32) -> f32) -> Vec<f32> {
        let mut horizontal = self.zero();
        let mut output = self.zero();
        for (i, value) in horizontal.iter_mut().enumerate() {
            let (x, y) = self.coordinates(i);
            *value = Self::window(x, radius, self.width)
                .map(|x| source[y * self.width + x])
                .fold(source[i], combine);
        }
        for (i, value) in output.iter_mut().enumerate() {
            let (x, y) = self.coordinates(i);
            *value = Self::window(y, radius, self.height)
                .map(|y| horizontal[y * self.width + x])
                .fold(horizontal[i], combine);
        }
        output
    }

    pub fn opening_residual(&self, source: &[f32], radius: usize) -> Vec<f32> {
        self.extrema(&self.extrema(source, radius, f32::min), radius, f32::max)
            .into_iter()
            .zip(source)
            .map(|(opened, sample)| sample - opened)
            .collect()
    }

    pub fn mean3(&self, source: &[f32]) -> Vec<f32> {
        source
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let (x, y) = self.coordinates(i);
                let xs = Self::window(x, 1, self.width);
                let ys = Self::window(y, 1, self.height);
                let count = (xs.clone().count() * ys.clone().count()) as f64;
                let sum: f64 = ys
                    .flat_map(|y| {
                        xs.clone()
                            .map(move |x| f64::from(source[y * self.width + x]))
                    })
                    .sum();
                (sum / count) as f32
            })
            .collect()
    }

    pub fn distance(&self, target: impl Fn(usize) -> bool) -> Vec<f32> {
        const FAR: f64 = 1e20;
        let mut squared = (0..self.width * self.height)
            .map(|i| if target(i) { 0.0 } else { FAR })
            .collect::<Vec<_>>();
        let len = self.width.max(self.height);
        let mut data = vec![0.0; len];
        let mut output = vec![0.0; len];
        let mut sites = vec![0; len];
        let mut edges = vec![0.0; len + 1];

        for x in 0..self.width {
            for (y, sample) in data[..self.height].iter_mut().enumerate() {
                *sample = squared[y * self.width + x];
            }
            distance_axis(&data[..self.height], &mut output, &mut sites, &mut edges);
            for (y, value) in output[..self.height].iter().enumerate() {
                squared[y * self.width + x] = *value;
            }
        }
        let mut distances = self.zero();
        for (row, distances) in squared
            .chunks_exact(self.width)
            .zip(distances.chunks_exact_mut(self.width))
        {
            distance_axis(row, &mut output, &mut sites, &mut edges);
            for (distance, value) in distances.iter_mut().zip(&output) {
                *distance = value.min(FAR).sqrt() as f32;
            }
        }
        distances
    }
}

fn distance_axis(data: &[f64], output: &mut [f64], sites: &mut [usize], edges: &mut [f64]) {
    let mut k = 0;
    sites[0] = 0;
    edges[0] = f64::NEG_INFINITY;
    edges[1] = f64::INFINITY;
    for q in 1..data.len() {
        let intersection = |v: usize| {
            ((data[q] + (q * q) as f64) - (data[v] + (v * v) as f64))
                / (2.0 * (q as f64 - v as f64))
        };
        let mut s = intersection(sites[k]);
        while s <= edges[k] {
            k -= 1;
            s = intersection(sites[k]);
        }
        k += 1;
        sites[k] = q;
        edges[k] = s;
        edges[k + 1] = f64::INFINITY;
    }
    k = 0;
    for (q, value) in output[..data.len()].iter_mut().enumerate() {
        while edges[k + 1] < q as f64 {
            k += 1;
        }
        *value = (q.abs_diff(sites[k]).pow(2)) as f64 + data[sites[k]];
    }
}

pub fn smooth([low, high]: [f64; 2], value: f64) -> f64 {
    let t = ((value - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub fn oklab(rgb: [f64; 3]) -> [f64; 3] {
    // Oklab's published sRGB to LMS and LMS to Lab matrices.
    let [r, g, b] = rgb.map(|c| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

pub fn block_average(source: &image::RgbImage, width: u32, height: u32) -> image::RgbImage {
    let sx = f64::from(source.width()) / f64::from(width);
    let sy = f64::from(source.height()) / f64::from(height);
    image::RgbImage::from_fn(width, height, |x, y| {
        let x0 = (f64::from(x) * sx) as u32;
        let x1 = ((f64::from(x + 1) * sx) as u32)
            .max(x0 + 1)
            .min(source.width());
        let y0 = (f64::from(y) * sy) as u32;
        let y1 = ((f64::from(y + 1) * sy) as u32)
            .max(y0 + 1)
            .min(source.height());
        let mut sums = [0u64; 3];
        for yy in y0..y1 {
            for xx in x0..x1 {
                for (sum, channel) in sums.iter_mut().zip(source.get_pixel(xx, yy).0) {
                    *sum += u64::from(channel);
                }
            }
        }
        let count = u64::from(x1 - x0) * u64::from(y1 - y0);
        image::Rgb(sums.map(|sum| (sum as f64 * (1.0 / count as f64)) as u8))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn averages_each_populated_source_block() {
        let image = RgbImage::from_fn(5, 3, |x, y| Rgb([x as u8, y as u8, (x + y) as u8]));
        let result = block_average(&image, 3, 2);
        assert_eq!(
            result.into_raw(),
            [0, 0, 0, 1, 0, 1, 3, 0, 3, 0, 1, 1, 1, 1, 3, 3, 1, 5],
        );
    }
}
