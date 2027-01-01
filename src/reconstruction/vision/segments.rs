//! Foreground masks for simple scenes, plus optional first-frame semantic hints.
use super::{Region, check};
use image::RgbImage;
use std::sync::atomic::AtomicBool;

#[derive(Debug)]
pub(super) struct Segment {
    pub rect: [u32; 4], // pixel boundaries, exclusive max
    pub pixels: Vec<usize>,
    pub color: [u8; 3],
    pub hint: Option<Region>,
}

pub(super) fn distance(a: [u8; 3], b: [u8; 3]) -> u32 {
    (0..3)
        .map(|i| (a[i] as i32 - b[i] as i32).unsigned_abs().pow(2))
        .sum()
}

fn median(img: &RgbImage, indices: impl Iterator<Item = usize>) -> [u8; 3] {
    let mut hist = [[0usize; 256]; 3];
    let mut n = 0;
    for i in indices {
        for (channel, &c) in hist.iter_mut().zip(&img.as_raw()[3 * i..3 * i + 3]) {
            channel[c as usize] += 1;
        }
        n += 1;
    }
    hist.map(|bins| {
        let mut sum = 0;
        for (v, count) in bins.into_iter().enumerate() {
            sum += count;
            if sum > n / 2 {
                return v as u8;
            }
        }
        0
    })
}

pub(super) fn background(img: &RgbImage) -> ([u8; 3], [u8; 3]) {
    let n = img.width() as usize * img.height() as usize;
    (
        median(img, (0..n / 12).step_by(3)),
        median(img, (n - n / 12..n).step_by(3)),
    )
}

fn bounds(pixels: &[usize], w: usize) -> [u32; 4] {
    let mut b = [u32::MAX, u32::MAX, 0, 0];
    for &i in pixels {
        let (x, y) = ((i % w) as u32, (i / w) as u32);
        b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
    }
    b
}

fn usable([l, t, r, b]: [u32; 4], w: u32, h: u32) -> bool {
    // A cut-off base or an almost horizontal ray does not constrain distance.
    l > 0 && t > 0 && r < w && b < h && r >= l + 5 && b >= t + 5 && b > h / 2 + (w / 60).max(3)
}

pub(super) fn detect(
    img: &RgbImage,
    sky: [u8; 3],
    ground: [u8; 3],
    cancel: &AtomicBool,
) -> Result<Vec<Segment>, String> {
    let (width, height) = img.dimensions();
    let (w, h) = (width as usize, height as usize);
    let middle = std::array::from_fn(|i| ((sky[i] as u16 + ground[i] as u16) / 2) as u8);
    let mut fg: Vec<bool> = img
        .pixels()
        .enumerate()
        .map(|(i, p)| {
            // H.264 chroma subsampling blends the two sides of the horizon.
            distance(p.0, sky).min(distance(p.0, ground)) > 44 * 44
                && ((i / w).abs_diff(h / 2) > 2 || distance(p.0, middle) > 32 * 32)
        })
        .collect();
    let mut segments = Vec::new();
    let mut pixels = Vec::new();
    let minimum = (w * h / 1800).max(30);
    for start in 0..w * h {
        if start % (w * 32) == 0 {
            check(cancel)?;
        }
        if !fg[start] {
            continue;
        }
        pixels.clear();
        pixels.push(start);
        fg[start] = false;
        let mut head = 0;
        while head < pixels.len() {
            let i = pixels[head];
            head += 1;
            let mut add = |j| {
                if fg[j] {
                    fg[j] = false;
                    pixels.push(j);
                }
            };
            if i % w > 0 {
                add(i - 1);
            }
            if i % w + 1 < w {
                add(i + 1);
            }
            if i >= w {
                add(i - w);
            }
            if i + w < w * h {
                add(i + w);
            }
        }
        if pixels.len() < minimum || pixels.len() > w * h / 2 {
            continue;
        }
        let color = median(img, pixels.iter().copied());
        // Trim weak, colour-bleeding pixels outside a silhouette. Keep interior
        // details such as trunks and doors, even when they differ from its mode.
        pixels.retain(|&i| {
            let c = img.get_pixel((i % w) as u32, (i / w) as u32).0;
            let d = distance(c, sky).min(distance(c, ground));
            d > 80 * 80 || d >= distance(c, color)
        });
        if pixels.len() < minimum {
            continue;
        }
        let rect @ [l, t, r, b] = bounds(&pixels, w);
        if usable(rect, width, height) && pixels.len() * 5 >= ((r - l) * (b - t)) as usize {
            segments.push(Segment {
                rect,
                color,
                pixels: std::mem::take(&mut pixels),
                hint: None,
            });
        }
    }
    segments.sort_by_key(|s| std::cmp::Reverse(s.pixels.len()));
    segments.truncate(super::MAX_ITEMS);
    segments.sort_by_key(|s| s.rect[0]);
    Ok(segments)
}

fn iou(a: [u32; 4], b: [u32; 4]) -> f32 {
    let overlap = a[2].min(b[2]).saturating_sub(a[0].max(b[0]))
        * a[3].min(b[3]).saturating_sub(a[1].max(b[1]));
    let area = |r: [u32; 4]| (r[2] - r[0]) * (r[3] - r[1]);
    overlap as f32 / (area(a) + area(b) - overlap) as f32
}

pub(super) fn apply_hints(img: &RgbImage, segments: &mut Vec<Segment>, hints: &[Region]) {
    let (w, h) = img.dimensions();
    for hint in hints.iter().take(super::MAX_ITEMS) {
        if !matches!(hint.kind.as_str(), "box" | "tree" | "building" | "rock")
            || !hint.rect.iter().all(|v| (0.0..=1.0).contains(v))
        {
            continue;
        }
        let rect @ [l, t, r, b] = std::array::from_fn(|i| {
            (hint.rect[i] * if i % 2 == 0 { w } else { h } as f32).round() as u32
        });
        if !usable(rect, w, h) {
            continue;
        }
        if let Some(segment) = segments
            .iter_mut()
            .filter(|s| iou(s.rect, rect) >= 0.35)
            .max_by(|a, b| iou(a.rect, rect).total_cmp(&iou(b.rect, rect)))
        {
            if segment.hint.is_none() {
                segment.hint = Some(hint.clone());
            }
        } else if segments.len() < super::MAX_ITEMS {
            // A loose box alone is not measured pixel support. Leave its mask
            // empty and use the central patch for a representative colour.
            let (mx, my) = ((r - l) / 4, (b - t) / 4);
            let color = median(
                img,
                (t + my..b - my).flat_map(|y| (l + mx..r - mx).map(move |x| (y * w + x) as usize)),
            );
            segments.push(Segment {
                rect,
                pixels: Vec::new(),
                color,
                hint: Some(hint.clone()),
            });
        }
    }
    segments.sort_by_key(|s| s.rect[0]);
}

// Vision can recover an instance that has very little contrast against the
// backdrop. Don't duplicate a detected object or merge several tracked ones.
pub(super) fn augment(img: &RgbImage, segments: &mut Vec<Segment>, ids: &[u8]) {
    let (w, h) = img.dimensions();
    let mut instances = vec![Vec::new(); 256];
    for (i, &id) in ids.iter().enumerate() {
        if id > 0 {
            instances[id as usize].push(i);
        }
    }
    for pixels in instances {
        if pixels.len() < 30 || segments.len() >= super::MAX_ITEMS {
            continue;
        }
        let rect = bounds(&pixels, w as usize);
        if !usable(rect, w, h) || segments.iter().any(|s| iou(s.rect, rect) > 0.1) {
            continue;
        }
        let color = median(img, pixels.iter().copied());
        segments.push(Segment {
            rect,
            pixels,
            color,
            hint: None,
        });
    }
    segments.sort_by_key(|s| s.rect[0]);
}
