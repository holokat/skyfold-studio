//! CPU reconstruction for a level, horizontally translating pinhole camera.
//! First-frame semantics are optional. Only a visible point on the ground
//! constrains depth. Surface thickness and unlabelled categories are priors.
use super::{Frame, Item, Observation, Region};
use image::{GrayImage, RgbImage};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

mod media;
mod model;
pub use model::{Backend, helper};
mod segments;
pub use media::ingest;
use segments::{Segment, apply_hints, background, detect, distance};

const MAX_ITEMS: usize = 32;
const EYE: f32 = 1.6;
const HALF_FOV: f32 = 30.0;

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct View {
    x: f32,
    depth: f32,
    width: f32,
    height: f32,
}

impl View {
    fn lift([l, t, r, b]: [u32; 4], width: u32, height: u32) -> Self {
        let focal = 0.5 * width as f32 / HALF_FOV.to_radians().tan();
        // Intersection of the bottom-centre ray with world y = 0.
        let scale = EYE / (b as f32 - 0.5 * height as f32);
        Self {
            x: 0.5 * ((l + r) as f32 - width as f32) * scale,
            depth: focal * scale,
            width: (r - l) as f32 * scale,
            height: (b - t) as f32 * scale,
        }
    }

    fn in_range(self) -> bool {
        self.x.abs() <= 32.0
            && (1.0..=48.0).contains(&self.depth)
            && (0.05..=16.0).contains(&self.width)
            && (0.05..=16.0).contains(&self.height)
    }

    fn category(self, segment: &Segment) -> &str {
        if let Some(region) = &segment.hint {
            return &region.kind;
        }
        let [r, g, b] = segment.color;
        let [left, top, right, bottom] = segment.rect;
        let fill = segment.pixels.len() as f32 / ((right - left) * (bottom - top)) as f32;
        if g > r.max(b).saturating_add(14) && self.height > self.width && fill < 0.9 {
            "tree"
        } else if self.height > 2.5 && fill >= 0.6 {
            "building"
        } else if self.width > self.height && fill < 0.92 && r.max(g).max(b) - r.min(g).min(b) < 55
        {
            "rock"
        } else {
            "box"
        }
    }
}

fn median(mut v: Vec<f32>) -> f32 {
    v.sort_by(f32::total_cmp);
    (v[(v.len() - 1) / 2] + v[v.len() / 2]) * 0.5
}

struct Track {
    label: String,
    kind: String,
    color: [u8; 3],
    views: Vec<View>, // in the first camera's coordinate system
    evidence: Vec<usize>,
}

impl Track {
    fn new(segment: &Segment, view: View, id: usize) -> Self {
        let kind = view.category(segment).to_owned();
        let label = segment
            .hint
            .as_ref()
            .map(|h| h.label.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{kind} {}", id + 1));
        Self {
            label,
            kind,
            color: segment.color,
            views: Vec::new(),
            evidence: Vec::new(),
        }
    }

    fn fused(&self) -> View {
        let mid = |f: fn(&View) -> f32| median(self.views.iter().map(f).collect());
        View {
            x: mid(|v| v.x),
            depth: mid(|v| v.depth),
            width: mid(|v| v.width),
            height: mid(|v| v.height),
        }
    }

    fn item(self) -> Item {
        let v = self.fused();
        // No side view is available to measure thickness.
        let thickness = v.width
            * match self.kind.as_str() {
                "tree" => 1.0,
                "rock" => 0.85,
                "building" => 0.7,
                _ => 0.65,
            };
        Item {
            label: self.label,
            kind: self.kind,
            x: v.x,
            depth: v.depth,
            size: [v.width, v.height, thickness.max(0.05)],
            rgb: self.color,
            evidence: self.evidence,
            conifer: false,
            panel: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Pair {
    track: usize,
    segment: usize,
    camera: f32,
    score: f32,
}

// Find one-to-one correspondences using appearance and the two dimensions
// invariant to a sideways camera slide, then test their common translation.
fn associate(
    tracks: &[Track],
    segments: &[Segment],
    views: &[View],
    previous: f32,
) -> Result<(f32, Vec<Option<usize>>), String> {
    let mut pairs = Vec::new();
    let mut ids = vec![None; segments.len()];
    if tracks.is_empty() {
        return Ok((0.0, ids));
    }
    for (track, object) in tracks.iter().enumerate() {
        let world = object.fused();
        for (segment, (&v, mask)) in views.iter().zip(segments).enumerate() {
            let color = distance(mask.color, object.color);
            let scale_error = (v.depth / world.depth - 1.0).abs();
            let shape_error =
                (v.height / world.height - 1.0).abs() + (v.width / world.width - 1.0).abs();
            let camera = world.x - v.x;
            let motion = (camera - previous).abs() / world.depth;
            if color <= 50 * 50 && scale_error < 0.12 && shape_error < 0.40 && motion < 0.36 {
                pairs.push(Pair {
                    track,
                    segment,
                    camera,
                    score: (color as f32).sqrt() / 50.0 + scale_error + shape_error + motion,
                });
            }
        }
    }
    let cut =
        "Cannot match this shot. Use one continuous, level sideways pass with overlapping views";
    if pairs.is_empty() {
        return Err(cut.into());
    }
    pairs.sort_by(|a, b| a.score.total_cmp(&b.score));
    let mut used = vec![false; tracks.len()];
    let mut taken = vec![false; segments.len()];
    pairs.retain(|p| {
        if used[p.track] || taken[p.segment] {
            return false;
        }
        used[p.track] = true;
        taken[p.segment] = true;
        true
    });
    let center = median(pairs.iter().map(|p| p.camera).collect());
    let mut inliers = Vec::new();
    for p in &pairs {
        if (p.camera - center).abs() <= 0.015 * views[p.segment].depth + 0.025 {
            ids[p.segment] = Some(p.track);
            inliers.push(p.camera);
        }
    }
    if inliers.len() * 2 <= pairs.len() {
        return Err(cut.into());
    }
    // An inconsistent match must not spawn a duplicate object.
    for (id, was_matched) in ids.iter_mut().zip(taken) {
        if was_matched && id.is_none() {
            *id = Some(MAX_ITEMS);
        }
    }
    Ok((median(inliers), ids))
}

#[cfg(test)]
fn observe(
    img: &RgbImage,
    frame: usize,
    hints: &[Region],
    tracks: &mut Vec<Track>,
    previous: f32,
    cancel: &AtomicBool,
) -> Result<(f32, GrayImage), String> {
    observe_with_mask(img, frame, hints, tracks, previous, cancel, None)
}
fn observe_with_mask(
    img: &RgbImage,
    frame: usize,
    hints: &[Region],
    tracks: &mut Vec<Track>,
    previous: f32,
    cancel: &AtomicBool,
    mask: Option<&[u8]>,
) -> Result<(f32, GrayImage), String> {
    let (w, h) = img.dimensions();
    let (sky, ground) = background(img);
    let mut segments = detect(img, sky, ground, cancel)?;
    if let Some(ids) = mask {
        segments::augment(img, &mut segments, ids);
    }
    if frame == 0 {
        apply_hints(img, &mut segments, hints);
    }
    segments.retain(|s| View::lift(s.rect, w, h).in_range());
    if segments.is_empty() {
        return Err(format!(
            "No supported foreground in frame {}. Show complete objects on a clear ground plane",
            frame + 1
        ));
    }
    let views: Vec<_> = segments.iter().map(|s| View::lift(s.rect, w, h)).collect();
    let (camera, ids) = associate(tracks, &segments, &views, previous)?;
    if camera.abs() > 32.0 {
        return Err("Camera translation exceeds the supported range".into());
    }
    let mut mask = GrayImage::new(w, h);
    for ((segment, mut view), id) in segments.into_iter().zip(views).zip(ids) {
        let id = id.unwrap_or(tracks.len());
        if id >= MAX_ITEMS {
            continue;
        }
        view.x += camera;
        if !view.in_range() {
            continue;
        }
        if id == tracks.len() {
            tracks.push(Track::new(&segment, view, id));
        }
        tracks[id].views.push(view);
        tracks[id].evidence.push(frame);
        for index in segment.pixels {
            mask.as_mut()[index] = (id + 1) as u8;
        }
    }
    if !tracks.iter().any(|t| t.evidence.last() == Some(&frame)) {
        return Err("No observed objects within the supported scene bounds".into());
    }
    Ok((camera, mask))
}

pub fn estimate(
    model: &dyn model::VisionModel,
    dir: &Path,
    frames: &[Frame],
    regions: &[Region],
    cancel: &AtomicBool,
) -> Result<Observation, String> {
    if frames.is_empty() {
        return Err("No input frames".into());
    }
    let mut tracks = Vec::new();
    let mut camera_x = Vec::with_capacity(frames.len());
    let mut dimensions = (0, 0);
    let mut colors = ([0; 3], [0; 3]);
    for (i, frame) in frames.iter().enumerate() {
        check(cancel)?;
        let img = super::read_frame(&dir.join(&frame.file))
            .map_err(|e| e.to_string())?
            .into_rgb8();
        if i == 0 {
            dimensions = img.dimensions();
            colors = background(&img);
        }
        if dimensions != img.dimensions() || img.width().min(img.height()) < 32 {
            return Err("Expected matching keyframes at least 32 pixels across".into());
        }
        let previous = camera_x.last().copied().unwrap_or(0.0);
        let instances = model.instances(&dir.join(&frame.file), &img, cancel)?;
        let (camera, mask) = observe_with_mask(
            &img,
            i,
            regions,
            &mut tracks,
            previous,
            cancel,
            instances.as_deref(),
        )?;
        check(cancel)?;
        // 0 is unknown/background. The remaining IDs are 1-based item indices.
        mask.save(dir.join(format!("mask-{i:03}.png")))
            .map_err(|e| e.to_string())?;
        camera_x.push(camera);
    }
    let (width, height) = dimensions;
    let (sky, ground) = colors;
    Ok(Observation {
        items: tracks.into_iter().map(Track::item).collect(),
        camera_x,
        width,
        height,
        ground,
        sky,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn frame(dx: u32) -> RgbImage {
        RgbImage::from_fn(320, 200, |x, y| {
            Rgb(if (45..90).contains(&(x + dx)) && (85..160).contains(&y) {
                [191, 45, 30]
            } else if (200..250).contains(&(x + dx * 4 / 3)) && (40..180).contains(&y) {
                [21, 47, 159]
            } else if y < 100 {
                [185, 215, 245]
            } else {
                [220, 190, 151]
            })
        })
    }

    #[test]
    fn lifts_bottom_ray_and_tracks_mask_ids() {
        let running = AtomicBool::new(false);
        let mut tracks = Vec::new();
        let (x0, m0) = observe(&frame(0), 0, &[], &mut tracks, 0.0, &running).unwrap();
        let (x1, m1) = observe(&frame(6), 1, &[], &mut tracks, x0, &running).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(m0.get_pixel(46, 101).0, [1]);
        assert_eq!(m1.get_pixel(40, 101).0, [1]);
        assert_eq!(m1.get_pixel(195, 101).0, [2]);
        assert_eq!(m1.get_pixel(150, 101).0, [0]);
        assert!((x1 - 0.16).abs() < 0.001);
        let item = tracks.remove(0).item();
        assert!((item.depth - 7.390).abs() < 0.01);
        assert!((item.size[1] - 2.0).abs() < 0.001);
        assert_eq!(item.evidence, vec![0, 1]);
    }

    #[test]
    fn hint_refines_existing_component_without_double_counting() {
        let running = AtomicBool::new(false);
        let mut tracks = Vec::new();
        let hint = Region {
            label: "Pine".into(),
            kind: "tree".into(),
            rect: [0.12, 0.4, 0.30, 0.82],
        };
        observe(&frame(0), 0, &[hint], &mut tracks, 0.0, &running).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].kind, "tree");
        assert_eq!(tracks[0].label, "Pine");
        assert!((tracks[0].fused().width - 1.2).abs() < 0.001);
    }

    #[test]
    fn reject_shot_change_and_inconsistent_parallax() {
        let running = AtomicBool::new(false);
        let mut tracks = Vec::new();
        observe(&frame(0), 0, &[], &mut tracks, 0.0, &running).unwrap();
        // The two silhouettes move in opposite directions.
        let left = frame(15);
        let right = frame(0);
        let inconsistent = RgbImage::from_fn(320, 200, |x, y| {
            if x < 160 {
                *left.get_pixel(x, y)
            } else {
                *right.get_pixel(x - 12, y)
            }
        });
        assert!(observe(&inconsistent, 1, &[], &mut tracks, 0.0, &running).is_err());
        let cut = image::imageops::flip_horizontal(&frame(0));
        assert!(observe(&cut, 1, &[], &mut tracks, 0.0, &running).is_err());
        assert!(tracks.iter().all(|t| t.evidence == [0]));
    }

    #[test]
    fn region_only_estimates_do_not_claim_pixel_support() {
        let running = AtomicBool::new(false);
        let mut tracks = Vec::new();
        let blank = RgbImage::new(320, 200);
        let hint = Region {
            label: "Facade".into(),
            kind: "building".into(),
            rect: [0.2, 0.3, 0.6, 0.8],
        };
        let (_, mask) = observe(&blank, 0, &[hint], &mut tracks, 0.0, &running).unwrap();
        assert_eq!(tracks.len(), 1);
        assert!(mask.as_raw().iter().all(|&v| v == 0));
    }

    #[test]
    fn no_geometry_for_blank_frames_or_cancelled_jobs() {
        let mut tracks = Vec::new();
        let blank = RgbImage::new(128, 96);
        assert!(observe(&blank, 0, &[], &mut tracks, 0.0, &AtomicBool::new(false)).is_err());
        assert!(observe(&frame(0), 0, &[], &mut tracks, 0.0, &AtomicBool::new(true)).is_err());
        assert!(tracks.is_empty());
    }
}
