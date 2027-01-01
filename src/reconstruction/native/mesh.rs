//! Build local, ground-pivoted meshes. World dimensions live on the placed instance so
//! repeated objects can share one editable model, even when their proportions differ.
use bevy::prelude::*;

use crate::export::glb::{Glb, Material, Prim};
use crate::procgen::meshes::{AssetKind, MeshData, build_asset, srgb};
use crate::terrain::layers::Surface;

pub(super) struct Model {
    pub bytes: Vec<u8>,
    pub triangles: usize,
    pub surface: Surface,
}

// A closed convex profile viewed from +Z. Duplicate vertices at hard edges for flat normals.
fn extrude(profile: &[[f32; 2]], building: bool) -> MeshData {
    let mut data = MeshData::default();
    let n = profile.len();
    let mut face = |points: &[Vec3], shade: f32| {
        let first = data.positions.len() as u32;
        let normal = (points[1] - points[0])
            .cross(points[2] - points[0])
            .normalize();
        for p in points {
            data.positions.push(p.to_array());
            data.normals.push(normal.to_array());
            data.colors.push([shade, shade, shade, 1.0]);
        }
        for i in 1..points.len() as u32 - 1 {
            data.indices.extend([first, first + i, first + i + 1]);
        }
    };
    let front: Vec<Vec3> = profile.iter().map(|&[x, y]| Vec3::new(x, y, 0.5)).collect();
    let back: Vec<Vec3> = front.iter().map(|p| *p - Vec3::Z).collect();
    face(&front, 1.0);
    for i in 0..n {
        let j = (i + 1) % n;
        let roof = building && (front[i].y.min(front[j].y) > 0.0);
        face(
            &[back[i], back[j], front[j], front[i]],
            if roof { 0.45 } else { 1.0 },
        );
    }
    face(&back.into_iter().rev().collect::<Vec<_>>(), 1.0);
    data
}

fn natural(kind: AssetKind) -> MeshData {
    let mut data = build_asset(kind, 0, 0);
    let (lo, hi) = data.bounds();
    let scale = Vec3::from_array(hi) - Vec3::from_array(lo);
    for p in &mut data.positions {
        *p = ((Vec3::from_array(*p) - Vec3::from_array(lo)) / scale - Vec3::new(0.5, 0.0, 0.5))
            .to_array();
    }
    // Apply the inverse transpose of the normalization above.
    for n in &mut data.normals {
        *n = (Vec3::from_array(*n) * scale)
            .normalize_or(Vec3::Y)
            .to_array();
    }
    // Preserve the generator's local shading but replace its hue with the observed one.
    // Its original alpha channel is a sway weight and must not become opacity.
    let luminance = |c: &[f32; 4]| c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722;
    let mean = data.colors.iter().map(luminance).sum::<f32>() / data.colors.len() as f32;
    for c in &mut data.colors {
        let value = (luminance(c) / mean.max(0.001)).clamp(0.2, 1.0);
        *c = [value, value, value, 1.0];
    }
    data
}

pub(super) fn make(
    kind: &str,
    rgb: [u8; 3],
    roughness: f32,
    conifer: bool,
    panel: Option<[u8; 3]>,
) -> Result<Model, String> {
    let (mut data, surface) = match kind {
        "box" => (
            extrude(&[[-0.5, 0.0], [0.5, 0.0], [0.5, 1.0], [-0.5, 1.0]], false),
            Surface::Wood,
        ),
        "building" => (
            extrude(
                &[
                    [-0.5, 0.0],
                    [0.5, 0.0],
                    [0.5, 0.74],
                    [0.0, 1.0],
                    [-0.5, 0.74],
                ],
                true,
            ),
            Surface::Stone,
        ),
        "tree" => (
            natural(if conifer {
                AssetKind::Fir
            } else {
                AssetKind::Oak
            }),
            Surface::Wood,
        ),
        "rock" => (natural(AssetKind::Boulder), Surface::Stone),
        _ => return Err(format!("Unknown reconstruction geometry '{kind}'")),
    };
    if let Some([l, r, h]) = panel {
        let first = data.positions.len() as u32;
        let mut relief = extrude(&[[-0.5, 0.], [0.5, 0.], [0.5, 1.], [-0.5, 1.]], false);
        for v in &mut relief.positions {
            v[0] = (l as f32 + (v[0] + 0.5) * (r - l) as f32) / 255. - 0.5;
            v[1] *= h as f32 / 255.;
            v[2] = 0.5 + (v[2] - 0.5) * 0.015;
        }
        // A solid trim panel, not a passable opening.
        // Offset face to avoid coplanar depth flicker.
        for v in &mut relief.positions {
            v[2] += 0.005;
        }
        data.positions.extend(relief.positions);
        data.normals.extend(relief.normals);
        data.colors
            .extend(relief.colors.iter().map(|_| [0.18, 0.18, 0.18, 1.]));
        data.indices
            .extend(relief.indices.into_iter().map(|v| v + first));
    }
    let mut glb = Glb::new();
    let mut mat = Material::new(surface.name());
    let [r, g, b] = rgb.map(|v| v as f32 / 255.0);
    let [r, g, b] = srgb(r, g, b);
    mat.base_color = [r, g, b, 1.0];
    mat.roughness = roughness;
    let material = glb.material(&mat);
    let prim = Prim {
        positions: &data.positions,
        normals: Some(&data.normals),
        colors: Some(&data.colors),
        indices: &data.indices,
        material: Some(material),
        ..default()
    };
    let mesh = glb.mesh(kind, &[prim]).ok_or("Empty reconstructed mesh")?;
    let root = glb.node(kind, Some(mesh), vec![]);
    if kind == "tree" {
        // Skyfold reads a named node outside the scene as the walk collider. Use the lower
        // trunk from this very tree, keeping the canopy out of the player's way.
        let indices: Vec<u32> = data
            .indices
            .chunks_exact(3)
            .filter(|t| t.iter().any(|&i| data.positions[i as usize][1] < 0.30))
            .flatten()
            .copied()
            .collect();
        let collision = glb
            .mesh(
                "collision",
                &[Prim {
                    positions: &data.positions,
                    indices: &indices,
                    ..default()
                }],
            )
            .ok_or("Empty tree collider")?;
        glb.node("collision", Some(collision), vec![]);
    }
    Ok(Model {
        bytes: glb.finish(&[root]),
        triangles: data.triangle_count(),
        surface,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::glb::{flat_parts, glb_json};

    #[test]
    fn generated_glbs_have_exact_bounds_and_pbr_materials() {
        for kind in ["box", "building", "tree", "rock"] {
            let model = make(kind, [255, 128, 0], 0.75, false, None).unwrap();
            let doc = glb_json(&model.bytes).unwrap();
            let pbr = &doc["materials"][0]["pbrMetallicRoughness"];
            assert_eq!(pbr["roughnessFactor"], 0.75);
            assert_eq!(pbr["metallicFactor"], 0.0);
            assert!((pbr["baseColorFactor"][1].as_f64().unwrap() - 0.21586).abs() < 0.0001);
            let parts = flat_parts(&model.bytes, None).unwrap();
            assert_eq!(parts.len(), 1);
            let p = &parts[0];
            assert_eq!(p.idx.len(), 3 * model.triangles);
            assert!(p.idx.iter().all(|&i| (i as usize) < p.pos.len()));
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for v in &p.pos {
                lo = lo.min(Vec3::from_array(*v));
                hi = hi.max(Vec3::from_array(*v));
            }
            assert!(lo.abs_diff_eq(Vec3::new(-0.5, 0.0, -0.5), 1e-5));
            assert!(hi.abs_diff_eq(Vec3::new(0.5, 1.0, 0.5), 1e-5));
            if kind == "tree" {
                let trunk = flat_parts(&model.bytes, Some("collision")).unwrap();
                assert!(trunk[0].idx.len() < p.idx.len());
            }
        }
    }
}
