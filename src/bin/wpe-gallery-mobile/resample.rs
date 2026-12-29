//! High-acuity cover thumbnails. Decode in sRGB, filter premultiplied linear
//! light, then return straight RGBA for GPUI's sprite shader.
use image::{Rgba, RgbaImage};
use std::{collections::VecDeque, f32::consts::PI};

type Linear = [f32; 4];
const TILE_SIDE: u32 = 768;

struct Kernel {
    first: usize,
    weights: Vec<f32>,
    core: std::ops::RangeInclusive<usize>,
}

fn sinc(x: f32) -> f32 {
    if x.abs() < f32::EPSILON {
        1.
    } else {
        (PI * x).sin() / (PI * x)
    }
}

impl Kernel {
    fn lanczos3(index: u32, source: u32, destination: u32) -> Self {
        let scale = source as f32 / destination as f32;
        let center = (index as f32 + 0.5) * scale - 0.5;
        let first = (center - 3. * scale).ceil().max(0.) as usize;
        let last = (center + 3. * scale).floor().min((source - 1) as f32) as usize;
        let mut weights: Vec<_> = (first..=last)
            .map(|tap| {
                let d = (tap as f32 - center) / scale;
                sinc(d) * sinc(d / 3.)
            })
            .collect();
        let total = weights.iter().sum::<f32>();
        for weight in &mut weights {
            *weight /= total;
        }
        // Restrict each pass to the extrema in the covered source footprint.
        // Include both neighbours when the ratio is close to 1:1.
        let radius = (scale * 0.5).max(1.);
        let low = (center - radius).ceil().max(0.) as usize - first;
        let high = (center + radius).floor() as usize - first;
        Self {
            first,
            weights,
            core: low..=high,
        }
    }

    fn sample(&self, read: impl Fn(usize) -> Linear) -> Linear {
        let mut value = [0.; 4];
        let mut min = [1.0_f32; 4];
        let mut max = [0.0_f32; 4];
        for (i, weight) in self.weights.iter().enumerate() {
            let sample = read(i);
            let nearby = self.core.contains(&i);
            for c in 0..4 {
                value[c] += weight * sample[c];
                if nearby {
                    min[c] = min[c].min(sample[c]);
                    max[c] = max[c].max(sample[c]);
                }
            }
        }
        std::array::from_fn(|i| value[i].clamp(min[i], max[i]))
    }
}

fn linear_lut() -> [f32; 256] {
    std::array::from_fn(|i| {
        let s = i as f32 / 255.;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
}

fn encode([r, g, b, a]: Linear) -> Rgba<u8> {
    let alpha = (a * 255.).round() as u8;
    if alpha == 0 {
        return Rgba([0; 4]);
    }
    let channel = |c: f32| {
        let x = (c / a).clamp(0., 1.);
        let s = if x <= 0.0031308 {
            x * 12.92
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        };
        (s * 255.).round() as u8
    };
    Rgba([channel(r), channel(g), channel(b), alpha])
}

pub fn tile(image: RgbaImage) -> RgbaImage {
    cover(image, TILE_SIDE)
}

fn cover(image: RgbaImage, bound: u32) -> RgbaImage {
    let (width, height) = image.dimensions();
    if width.max(height) <= bound {
        return image;
    }
    // Grid tiles always fill a square. Crop the invisible overflow before
    // filtering, so panoramic sources retain the full visible resolution.
    let source = width.min(height);
    let left = (width - source) / 2;
    let top = (height - source) / 2;
    if source <= bound {
        return image::imageops::crop_imm(&image, left, top, source, source).to_image();
    }
    let lut = linear_lut();
    let kernels: Vec<_> = (0..bound)
        .map(|i| Kernel::lanczos3(i, source, bound))
        .collect();
    let mut result = RgbaImage::new(bound, bound);
    let mut row = vec![[0.; 4]; source as usize];
    // Retain just the rows used by the current vertical kernel.
    let mut first = 0;
    let mut rows = VecDeque::<Vec<Linear>>::new();
    for (y, vertical) in kernels.iter().enumerate() {
        while first < vertical.first {
            rows.pop_front();
            first += 1;
        }
        while rows.len() < vertical.weights.len() {
            let src_y = top + (first + rows.len()) as u32;
            for (x, pixel) in row.iter_mut().enumerate() {
                let [r, g, b, a] = image.get_pixel(left + x as u32, src_y).0;
                let alpha = a as f32 / 255.;
                *pixel = [
                    lut[r as usize] * alpha,
                    lut[g as usize] * alpha,
                    lut[b as usize] * alpha,
                    alpha,
                ];
            }
            rows.push_back(
                kernels
                    .iter()
                    .map(|k| k.sample(|i| row[k.first + i]))
                    .collect(),
            );
        }
        for x in 0..bound {
            result.put_pixel(
                x,
                y as u32,
                encode(vertical.sample(|i| rows[i][x as usize])),
            );
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_small_rectangles_and_averages_in_linear_light() {
        let input = RgbaImage::from_fn(2, 2, |x, _| {
            let grey = x as u8 * 255;
            Rgba([grey, grey, grey, 255])
        });
        assert_eq!(
            cover(input.clone(), 1).get_pixel(0, 0).0,
            [188, 188, 188, 255]
        );
        let small = RgbaImage::from_pixel(63, 34, Rgba([1, 2, 3, 73]));
        assert_eq!(tile(small.clone()), small);
    }

    #[test]
    fn invisible_rgb_does_not_bleed_and_step_edges_do_not_ring() {
        let alpha = RgbaImage::from_fn(2, 2, |_, y| {
            if y == 0 {
                Rgba([255, 0, 0, 0])
            } else {
                Rgba([0, 0, 255, 255])
            }
        });
        assert_eq!(cover(alpha, 1).get_pixel(0, 0).0, [0, 0, 255, 128]);
        let edge = RgbaImage::from_fn(31, 29, |x, y| {
            let v = if x < 12 && y < 16 { 80 } else { 180 };
            Rgba([v, v, v, 255])
        });
        let output = cover(edge, 14);
        assert!(output.pixels().all(|p| (80..=180).contains(&p[0])));
        assert_eq!(output.get_pixel(1, 1).0, [80, 80, 80, 255]);
    }
}
