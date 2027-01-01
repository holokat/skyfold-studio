//! Typed specialists operate on observations, never on the ECS or on executable text.
use super::{Item, Observation, Plan, check_plan, provider::Brief};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Audit {
    pub agents: Vec<String>,
    pub projection_iou: Vec<f32>,
    pub overlapping_bounds: Vec<[usize; 2]>,
    pub nav_triangles: usize,
}
struct Scene<'a> {
    source: &'a Observation,
    brief: &'a Brief,
    plan: Plan,
}
trait Specialist {
    fn run(&self, s: &mut Scene);
}
struct Geometry;
impl Specialist for Geometry {
    fn run(&self, s: &mut Scene) {
        s.plan.items.clone_from(&s.source.items);
    }
}
struct Architecture;
impl Specialist for Architecture {
    fn run(&self, s: &mut Scene) {
        for i in s.plan.items.iter_mut().filter(|i| i.kind == "building") {
            // Back walls are unseen. Bound the inferred footprint by the façade.
            i.size[2] = (i.size[0] * 0.7).clamp(0.05, 16.);
        }
    }
}
struct Vegetation;
impl Specialist for Vegetation {
    fn run(&self, s: &mut Scene) {
        for i in s.plan.items.iter_mut().filter(|i| i.kind == "tree") {
            i.size[2] = i.size[0];
        }
    }
}
struct Materials;
impl Specialist for Materials {
    fn run(&self, s: &mut Scene) {
        s.plan.ground = s.source.ground;
        s.plan.roughness = s.brief.roughness.unwrap_or(0.82);
    }
}
struct Lighting;
impl Specialist for Lighting {
    fn run(&self, s: &mut Scene) {
        s.plan.sky = s.source.sky;
        // Single images cannot determine the sun direction without shadow correspondences.
        s.plan.sun_elevation = s.brief.elevation.unwrap_or(45.);
    }
}

fn bounds(i: &Item, pad: f32) -> [f32; 4] {
    let w = i.size[0] * 0.5 + pad;
    let d = i.size[2] * 0.5 + pad;
    [i.x - w, i.center_depth() - d, i.x + w, i.center_depth() + d]
}
fn intersects(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}
/// Conservative triangulation of the leveled patch, in camera-local X/depth.
/// Split on expanded obstacle boundaries so adjacent free cells share edges.
#[derive(Serialize)]
struct Navigation {
    vertices: Vec<[f32; 2]>,
    triangles: Vec<[usize; 3]>,
}
struct Physics;
impl Physics {
    fn bake(plan: &Plan) -> (Navigation, Vec<[usize; 2]>) {
        let mut overlaps = Vec::new();
        let mut xs = vec![0.];
        let mut zs = vec![0.];
        let mut objects = vec![];
        for (a, i) in plan.items.iter().enumerate() {
            for (b, j) in plan.items[..a].iter().enumerate() {
                if intersects(bounds(i, 0.), bounds(j, 0.)) {
                    overlaps.push([b, a]);
                }
            }
            let area = bounds(i, 0.3);
            xs.extend([area[0], area[2]]);
            zs.extend([area[1], area[3]]);
            objects.push(area);
        }
        for axis in [&mut xs, &mut zs] {
            axis.sort_by(f32::total_cmp);
            axis.dedup();
        }
        let mut mesh = Navigation {
            vertices: Vec::new(),
            triangles: Vec::new(),
        };
        let n = xs.len();
        for (r, &z) in zs.iter().enumerate() {
            for (c, &x) in xs.iter().enumerate() {
                let k = r * n + c;
                mesh.vertices.push([x, z]);
                if r > 0
                    && c > 0
                    && !objects
                        .iter()
                        .any(|b| intersects([xs[c - 1], zs[r - 1], x, z], *b))
                {
                    mesh.triangles
                        .extend([[k - n - 1, k - n, k], [k - n - 1, k, k - 1]]);
                }
            }
        }
        (mesh, overlaps)
    }
}

// Compare projected support envelopes with observed mask extents. This geometric
// objective is independent of the editor's full-colour camera comparison.
fn score(i: &Item, o: &Observation, boxes: &[[u32; 4]]) -> f32 {
    let mut total = 0.;
    let mut count = 0;
    let f = o.width as f32 * 0.5 / 30f32.to_radians().tan();
    for (&cx, &b) in o.camera_x.iter().zip(boxes) {
        if b[2] == 0 {
            continue;
        }
        let scale = f / i.depth;
        let x = o.width as f32 * 0.5 + (i.x - cx) * scale;
        let y = o.height as f32 * 0.5 + 1.6 * scale;
        let w = i.size[0] * scale;
        let h = i.size[1] * scale;
        let [l, t, r, d] = b.map(|v| v as f32);
        let hit = ((x + 0.5 * w).min(r) - (x - 0.5 * w).max(l)).max(0.)
            * (y.min(d) - (y - h).max(t)).max(0.);
        total += hit / (w * h + (r - l) * (d - t) - hit).max(1.);
        count += 1;
    }
    total / count.max(1) as f32
}
pub fn assemble(
    o: &Observation,
    brief: &Brief,
    dir: &Path,
    cancel: &AtomicBool,
) -> Result<(Plan, Audit), String> {
    brief.validate()?;
    let mut s = Scene {
        source: o,
        brief,
        plan: Plan {
            items: vec![],
            ground: [0; 3],
            sky: [0; 3],
            sun_elevation: 45.,
            roughness: 1.,
        },
    };
    let mut agents = vec![];
    let steps: [(&str, &dyn Specialist); 5] = [
        ("geometry", &Geometry),
        ("architecture", &Architecture),
        ("vegetation", &Vegetation),
        ("materials", &Materials),
        ("lighting", &Lighting),
    ];
    for (name, agent) in steps {
        agent.run(&mut s);
        agents.push(name.to_string());
    }
    let mut p = s.plan;
    check_plan(&p, o.camera_x.len())?;
    let mut boxes = vec![vec![[u32::MAX, u32::MAX, 0, 0]; o.camera_x.len()]; p.items.len()];
    for frame in 0..o.camera_x.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let m = super::read_frame(&dir.join(format!("mask-{frame:03}.png")))?.into_luma8();
        for (x, y, id) in m.enumerate_pixels() {
            if id[0] == 0 {
                continue;
            }
            let b = &mut boxes.get_mut(id[0] as usize - 1).ok_or("Unknown mask ID")?[frame];
            b[0] = b[0].min(x);
            b[1] = b[1].min(y);
            b[2] = b[2].max(x + 1);
            b[3] = b[3].max(y + 1);
        }
    }
    let mask = super::read_frame(&dir.join("mask-000.png"))?.into_luma8();
    let rgb = super::read_frame(&dir.join("frame-000.png"))?.into_rgb8();
    for (n, item) in p.items.iter_mut().enumerate() {
        super::detail::refine(item, (n + 1) as u8, boxes[n][0], &mask, &rgb);
    }
    check_plan(&p, o.camera_x.len())?;
    let mut projection_iou = Vec::new();
    for step in [0., 0.01, 0.005, 0.0025] {
        let mut total = 0.;
        for (i, b) in p.items.iter_mut().zip(&boxes) {
            let mut best = score(i, o, b);
            for offset in [-step, step] {
                let mut next = i.clone();
                next.x += offset * i.size[0];
                let value = score(&next, o, b);
                if value > best && next.x.abs() <= 32. {
                    *i = next;
                    best = value;
                }
            }
            total += best;
        }
        projection_iou.push(total / p.items.len() as f32);
    }
    let (nav, overlapping_bounds) = Physics::bake(&p);
    agents.push("physics".into());
    super::save_json(dir, "navigation.json", &nav)?;
    Ok((
        p,
        Audit {
            agents,
            projection_iou,
            overlapping_bounds,
            nav_triangles: nav.triangles.len(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation_excludes_clearance_and_reports_overlaps() {
        let item = Item {
            label: "box".into(),
            kind: "box".into(),
            size: [1., 2., 1.],
            rgb: [90; 3],
            depth: 4.,
            x: 2.,
            conifer: false,
            panel: None,
            evidence: vec![0],
        };
        let plan = Plan {
            items: vec![item.clone(), item],
            ground: [90; 3],
            sky: [180; 3],
            sun_elevation: 35.,
            roughness: 0.8,
        };
        let (nav, overlaps) = Physics::bake(&plan);
        assert_eq!(overlaps, [[0, 1]]);
        assert!(!nav.triangles.is_empty());
        for triangle in nav.triangles {
            let [x, z] = triangle.iter().fold([0., 0.], |[x, z], &i| {
                [x + nav.vertices[i][0] / 3., z + nav.vertices[i][1] / 3.]
            });
            let [l, t, r, b] = bounds(&plan.items[0], 0.3);
            assert!(!(l < x && x < r && t < z && z < b));
        }
    }
}
