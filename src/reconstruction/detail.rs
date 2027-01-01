//! Recover supported secondary shapes from tracked pixels. Keep an open wall
//! when there is no evidence for a panel, regardless of the object's label.
use super::Item;
use image::{GrayImage, RgbImage};

pub fn refine(item: &mut Item, id: u8, bounds: [u32; 4], mask: &GrayImage, frame: &RgbImage) {
    let [l, t, r, b] = bounds;
    if r <= l || b <= t || mask.dimensions() != frame.dimensions() {
        return;
    }
    let w = r - l;
    let h = b - t;
    if w < 12 || h < 16 {
        return;
    }
    let owned = |x, y| mask.get_pixel(x, y).0[0] == id;
    if item.kind == "tree" {
        let row = |y| (l..r).filter(|&x| owned(x, y)).count();
        let band = |fraction| {
            (0..h / 10)
                .map(|i| row(t + h * fraction / 100 + i))
                .sum::<usize>()
        };
        let middle = band(50u32);
        item.conifer = middle > 0 && band(10u32) * 2 < middle && band(30u32) < middle;
    }
    if item.kind != "building" {
        return;
    }
    // Require a darker, floor-connected interior rectangle with two wall
    // margins. Ignore narrow vertical shadows and irregular discoloration.
    let light = |c: [u8; 3]| 2 * c[0] as u32 + 5 * c[1] as u32 + c[2] as u32;
    let base = light(item.rgb);
    let dark = |x, y| owned(x, y) && light(frame.get_pixel(x, y).0) * 5 < 3 * base;
    let y = b - 1 - h / 12;
    let mut x = l;
    let mut best = 0;
    while x < r {
        if !dark(x, y) {
            x += 1;
            continue;
        }
        let start = x;
        while x < r && dark(x, y) {
            x += 1;
        }
        let width = x - start;
        if width < w / 10 || width * 2 > w || start <= l + w / 16 || x >= r - w / 16 {
            continue;
        }
        let solid = |v| (start..x).filter(|&u| dark(u, v)).count() * 5 >= 4 * width as usize;
        if !solid(b - 1 - h / 25) {
            continue;
        }
        let mut top = y;
        while top > t && solid(top - 1) {
            top -= 1;
        }
        let height = b - top;
        if height < h / 5 || height * 10 > h * 7 || width * height <= best {
            continue;
        }
        best = width * height;
        item.panel = Some([
            ((start - l) * 255 / w) as u8,
            ((x - l) * 255 / w) as u8,
            (height * 255 / h) as u8,
        ]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Luma, Rgb};
    #[test]
    fn facade_requires_a_dark_region_reaching_the_floor() {
        let mut i = Item {
            kind: "building".into(),
            label: "building".into(),
            x: 0.,
            depth: 5.,
            size: [3., 4., 2.],
            rgb: [130; 3],
            evidence: vec![0],
            panel: None,
            conifer: false,
        };
        let mask = GrayImage::from_pixel(48, 64, Luma([1]));
        for floor in [false, true] {
            let frame = RgbImage::from_fn(48, 64, |x, y| {
                if (14..26).contains(&x) && y > 34 && (floor || y < 58) {
                    Rgb([30; 3])
                } else {
                    Rgb([130; 3])
                }
            });
            refine(&mut i, 1, [0, 0, 48, 64], &mask, &frame);
            assert_eq!(i.panel.is_some(), floor);
        }
        assert_eq!(i.center_depth(), 6.);
    }
}
