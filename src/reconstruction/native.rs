//! Commit a checked reconstruction through Skyfold's ordinary imported model, terrain,
//! collision and history paths. No renderer or GPU is needed to prepare the model data.

mod mesh;

use std::fs;
use std::io::{self, Write};
use std::sync::Arc;

use bevy::prelude::*;
use serde_json::{Value, json};

use super::Plan;
use crate::history::History;
use crate::io::{ImportedAsset, imported_entry};
use crate::objects::{Library, ObjectStore, Placed};
use crate::placement::{Footprint, ground::grid_rect};
use crate::sky::Lighting;
use crate::terrain::{GridRect, Terrain, brush::falloff_weight, layers::Layer};

const STEP: &str = "Reconstruct scene";
const LIGHT_KEY: &str = "reconstruction.lighting";

// Snapshot only the settings this edit owns. Changing another setting after reconstruction
// (weather, graphics quality, etc.) must not make undo restore an unrelated old value.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Light {
    hour: f32,
    playing: bool,
    tilt: f32,
    clouds: f32,
}

impl Light {
    fn read(l: &Lighting) -> Self {
        Self {
            hour: l.hour,
            playing: l.playing,
            tilt: l.sun_tilt,
            clouds: l.cloud_coverage,
        }
    }
    fn infer(plan: &Plan) -> Self {
        // Invert sky::sun_direction for the afternoon arc with the engine's tilt limits.
        let elevation = plan.sun_elevation.clamp(-85.0, 85.0);
        let tilt = (90.0 - elevation.abs()).clamp(5.0, 75.0);
        let sine = elevation.to_radians().sin() / tilt.to_radians().cos();
        let hour = 18.0 - sine.clamp(-1.0, 1.0).asin() * 12.0 / std::f32::consts::PI;
        let [r, g, b] = plan.sky.map(|v| v as f32);
        let brightest = r.max(g).max(b);
        let saturation = (brightest - r.min(g).min(b)) / brightest.max(1.0);
        let clouds = ((1.0 - 1.75 * saturation) * (brightest / 160.0).min(1.0)).clamp(0.0, 1.0);
        Self {
            hour,
            playing: false,
            tilt,
            clouds,
        }
    }
    fn write(self, l: &mut Lighting) {
        l.hour = self.hour;
        l.playing = self.playing;
        l.sun_tilt = self.tilt;
        l.cloud_coverage = self.clouds;
    }
}

pub(super) fn restore_lighting(mut history: ResMut<History>, mut light: ResMut<Lighting>) {
    if history.ext_apply.iter().any(|(k, _)| *k == LIGHT_KEY) {
        history.ext_apply.retain(|(key, snapshot)| {
            if *key != LIGHT_KEY {
                return true;
            }
            if let Some(saved) = snapshot.downcast_ref::<Light>() {
                saved.write(&mut light);
            }
            false
        });
    }
}

struct Ground {
    area: Footprint,
    rect: GridRect,
    margin: f32,
    y: f32,
    layer: Layer,
}

impl Ground {
    fn plan(t: &Terrain, plan: &Plan, origin: Vec2) -> Result<Self, String> {
        // History snapshots all four grids. A simulation-only terrain cannot be edited.
        let vertices = t.n().saturating_mul(t.n());
        if t.res == 0
            || [
                t.heights.len(),
                t.splat.len(),
                t.zones.len(),
                t.biomes.len(),
            ]
            .into_iter()
            .any(|n| n != vertices)
        {
            return Err("Open an editable terrain before reconstructing a scene".into());
        }
        if !t.in_bounds(origin.x, origin.y)
            || !plan.sun_elevation.is_finite()
            || !(0.0..=1.0).contains(&plan.roughness)
            || !(1..=32).contains(&plan.items.len())
        {
            return Err(
                "Invalid reconstruction origin, materials, lighting or object count".into(),
            );
        }
        let (mut lo, mut hi) = (origin, origin);
        for (i, item) in plan.items.iter().enumerate() {
            let p = origin + Vec2::new(item.x, -item.center_depth());
            if !p.is_finite() || !item.size.iter().all(|s| s.is_finite() && *s > 0.0) {
                return Err(format!(
                    "Invalid dimensions or coordinates for object {}",
                    i + 1
                ));
            }
            let half = Vec2::new(item.size[0], item.size[2]) * 0.5;
            lo = lo.min(p - half);
            hi = hi.max(p + half);
        }
        if !t.in_bounds(lo.x, lo.y) || !t.in_bounds(hi.x, hi.y) {
            return Err("Reconstructed objects extend outside the terrain. Move the origin closer to the world center.".into());
        }
        // Include all four bilinear samples for the camera and every footprint.
        let area = Footprint {
            center: (lo + hi) * 0.5,
            half: (hi - lo) * 0.5 + Vec2::splat(t.cell.max(1.0)),
            ax: Vec2::X,
        };
        let margin = (t.cell * 3.0).max(4.0);
        let (a, b) = area.aabb(margin);
        let rect = grid_rect(t, a, b).ok_or("Reconstruction is outside the terrain")?;
        if rect.width().saturating_mul(rect.height()) > 1_048_576 {
            return Err("Reconstruction would cover too many terrain vertices".into());
        }
        let y = t.height_at(origin.x, origin.y).max(t.sea_level + 0.25);
        let layer = Layer::ALL
            .into_iter()
            .min_by_key(|l| {
                l.swatch()
                    .into_iter()
                    .zip(plan.ground)
                    .map(|(a, b)| (a as i32 - b as i32).pow(2))
                    .sum::<i32>()
            })
            .unwrap();
        Ok(Self {
            area,
            rect,
            margin,
            y,
            layer,
        })
    }

    fn paint(&self, t: &mut Terrain, h: &mut History) {
        h.touch_terrain(t, self.rect);
        for j in self.rect.z0..=self.rect.z1 {
            for i in self.rect.x0..=self.rect.x1 {
                let d = self.area.sdist(t.grid_to_world(i, j));
                let w = falloff_weight(d / self.margin, 1.0);
                if w <= 0.0 {
                    continue;
                }
                let k = t.idx(i, j);
                t.heights[k] = t.heights[k] * (1.0 - w) + self.y * w;
                let paint = &mut t.splat[k];
                for v in &mut *paint {
                    *v = (*v as f32 * (1.0 - w)).floor() as u8;
                }
                paint[self.layer as usize] += (255.0 * w).floor() as u8;
            }
        }
        t.mark_heights_dirty(self.rect);
        t.mark_splat_dirty(self.rect);
    }
}

struct Asset {
    import: ImportedAsset,
    model: mesh::Model,
}

struct Prepared {
    ground: Ground,
    assets: Vec<Asset>,
    instances: Vec<usize>,
}

impl Prepared {
    fn new(t: &Terrain, plan: &Plan, origin: Vec2) -> Result<Self, String> {
        let ground = Ground::plan(t, plan, origin)?;
        let mut assets = vec![];
        let mut instances = vec![];
        let mut by_material = std::collections::HashMap::new();
        for item in &plan.items {
            let key = (item.kind.as_str(), item.rgb, item.conifer, item.panel);
            if let Some(&index) = by_material.get(&key) {
                instances.push(index);
                continue;
            }
            let model = mesh::make(
                &item.kind,
                item.rgb,
                plan.roughness,
                item.conifer,
                item.panel,
            )?;
            let hash = crate::model_render::compress::content_hash(&model.bytes);
            let id = format!("reconstruction/{hash:016x}.glb");
            let import = ImportedAsset {
                path: crate::paths::user_asset_path(&id),
                id,
                name: item.label.clone(),
                radius: 0.55,
                surface: model.surface,
                walkable: item.kind != "tree",
            };
            by_material.insert(key, assets.len());
            instances.push(assets.len());
            assets.push(Asset { import, model });
        }
        Ok(Self {
            ground,
            assets,
            instances,
        })
    }

    // Generated names contain only the hash of the GLB. Never write to paths specified
    // by input media, labels, existing world imports, or user-provided tool arguments.
    fn persist(&self) -> io::Result<()> {
        let base = crate::paths::user_assets_dir();
        let dir = base.join("reconstruction");
        fs::create_dir_all(&dir)?;
        if dir.symlink_metadata()?.file_type().is_symlink() {
            return Err(io::Error::other(
                "The reconstruction asset directory is a link",
            ));
        }
        for asset in &self.assets {
            let path = base.join(&asset.import.id);
            let bytes = &asset.model.bytes;
            match fs::File::create_new(&path) {
                Ok(mut out) => out.write_all(bytes)?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let meta = path.symlink_metadata()?;
                    if !meta.is_file()
                        || meta.len() != bytes.len() as u64
                        || fs::read(&path)? != *bytes
                    {
                        return Err(io::Error::other(format!(
                            "Refusing to replace {}",
                            asset.import.id
                        )));
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    // All fallible work (including writing every GLB) precedes the first world edit.
    fn commit(&self, world: &mut World, plan: &Plan, origin: Vec2) -> Value {
        let mut lib = world.resource_mut::<Library>();
        for asset in &self.assets {
            if lib.get(&asset.import.id).is_none() {
                lib.add(imported_entry(&asset.import));
            }
        }
        let mut ids = vec![];
        let mut objects = vec![];
        let after = Light::infer(plan);
        world.resource_scope(|world, mut h: Mut<History>| {
            h.begin(STEP);
            self.ground
                .paint(&mut world.resource_mut::<Terrain>(), &mut h);
            let mut light = world.resource_mut::<Lighting>();
            let before = Light::read(&light);
            h.push_ext(STEP, LIGHT_KEY, Arc::new(before), Arc::new(after));
            after.write(&mut light);
            let mut store = world.resource_mut::<ObjectStore>();
            for (item, &index) in plan.items.iter().zip(&self.instances) {
                let asset = &self.assets[index];
                let id = store.new_id();
                let mut p = Placed {
                    id,
                    asset: asset.import.id.clone(),
                    variant: 0,
                    pos: [
                        origin.x + item.x,
                        self.ground.y,
                        origin.y - item.center_depth(),
                    ],
                    rot: Quat::IDENTITY.to_array(),
                    scale: 1.0,
                    stretch: None,
                    group: 0,
                    locked: false,
                    glow: None,
                };
                p.set_scale3(Vec3::from_array(item.size));
                ids.push(id);
                objects.push(json!({"id":id, "label":item.label, "asset":p.asset,
                    "position":p.pos,"size":item.size,"evidence":item.evidence,
                    "triangles":asset.model.triangles}));
                h.touch_object(&store, id);
                store.insert(p);
            }
            h.commit(&store);
        });
        json!({
            "ids":ids, "objects":objects, "origin":origin.to_array(), "ground_y":self.ground.y,
            "ground_layer":self.ground.layer.name(), "sun_elevation":plan.sun_elevation.clamp(-85.0,85.0),
            "cloud_coverage":after.clouds, "unique_models":self.assets.len(),
            "glb_bytes":self.assets.iter().map(|a| a.model.bytes.len()).sum::<usize>(),
            "undo":"one step"
        })
    }
}

pub(super) fn apply(world: &mut World, plan: &Plan, origin: [f32; 2]) -> Result<Value, String> {
    let origin = Vec2::from_array(origin);
    let lib = world
        .get_resource::<Library>()
        .ok_or("The model library is not ready")?;
    if !world.contains_resource::<ObjectStore>() || !world.contains_resource::<Lighting>() {
        return Err("The scene editor is not ready".into());
    }
    let history = world
        .get_resource::<History>()
        .ok_or("The editor history is not ready")?;
    if history.is_recording() && !history.in_group() {
        return Err("Finish the active edit before applying the reconstruction".into());
    }
    let terrain = world
        .get_resource::<Terrain>()
        .ok_or("The terrain is not ready")?;
    let prepared = Prepared::new(terrain, plan, origin)?;
    for asset in &prepared.assets {
        if let Some(entry) = lib.get(&asset.import.id)
            && entry.import_path.as_ref() != Some(&asset.import.path)
        {
            return Err(format!("Conflicting asset for {}", asset.import.id));
        }
    }
    prepared
        .persist()
        .map_err(|e| format!("Could not save reconstructed models: {e}"))?;
    Ok(prepared.commit(world, plan, origin))
}

#[cfg(test)]
mod tests {
    use super::super::Item;
    use super::*;
    use bevy::ecs::system::RunSystemOnce;

    fn plan() -> Plan {
        Plan {
            items: [-2.0, 2.0]
                .into_iter()
                .map(|x| Item {
                    kind: "building".into(),
                    label: "Building".into(),
                    x,
                    depth: 5.0,
                    size: [2.0, 3.0, 1.5],
                    rgb: [120, 70, 50],
                    evidence: vec![0],
                    conifer: false,
                    panel: None,
                })
                .collect(),
            ground: Layer::Grass.swatch(),
            sky: [150, 190, 230],
            sun_elevation: 35.0,
            roughness: 0.7,
        }
    }

    fn step(world: &mut World, redo: bool) {
        world.resource_scope(|w, mut h: Mut<History>| {
            w.resource_scope(|w, mut t: Mut<Terrain>| {
                let label = h.step(
                    redo,
                    &mut t,
                    &mut w.resource_mut::<ObjectStore>(),
                    &mut crate::water::WaterBodies::default(),
                    &mut crate::world::Zones::default(),
                    &mut crate::gameplay::Gameplay::default(),
                    &mut crate::roads::Roads::default(),
                );
                assert_eq!(label.as_deref(), Some(STEP));
            });
        });
        world.run_system_once(restore_lighting).unwrap();
    }

    #[test]
    fn instance_save_and_grouped_undo_round_trip() {
        let mut w = World::new();
        w.insert_resource(Terrain::new(64, 1.0, 0.0));
        w.insert_resource(History::default());
        w.insert_resource(ObjectStore::default());
        w.insert_resource(Library::empty_for_tests());
        w.insert_resource(Lighting::default());
        let old = Light::read(w.resource::<Lighting>());
        let plan = plan();
        let origin = Vec2::new(1.25, 3.5);
        let staged = Prepared::new(w.resource::<Terrain>(), &plan, origin).unwrap();
        let result = staged.commit(&mut w, &plan, origin);
        assert_eq!(result["unique_models"], 1);
        assert_eq!(result["ids"], json!([1, 2]));
        let t = w.resource::<Terrain>();
        assert_eq!(t.height_at(origin.x, origin.y), 0.25);
        assert_eq!(t.h(0, 0), -20.0);
        assert_eq!(t.splat[t.idx(33, 32)][Layer::Grass as usize], 255);
        let store = w.resource::<ObjectStore>();
        let objects = crate::bigworld::decode_objects(&crate::bigworld::encode_objects(&[
            &store.items[&1],
            &store.items[&2],
        ]))
        .unwrap();
        assert_eq!(objects[0].pos, [-0.75, 0.25, -2.25]);
        // The measured ray hits the façade, not the center of the solid.
        assert_eq!(
            objects[0].pos[2] + objects[0].scale3().z * 0.5,
            origin.y - plan.items[0].depth
        );
        assert_eq!(objects[0].asset, objects[1].asset);
        assert_eq!(objects[0].scale3(), Vec3::new(2.0, 3.0, 1.5));
        let light = w.resource::<Lighting>();
        let angle = crate::sky::sun_direction(light.hour, light.sun_tilt, light.sun_azimuth)
            .y
            .asin()
            .to_degrees();
        assert!((angle - plan.sun_elevation).abs() < 0.01);
        w.resource_mut::<Lighting>().haze = 0.88;

        step(&mut w, false);
        assert!(!w.resource::<History>().can_undo());
        assert_eq!(w.resource::<ObjectStore>().count(), 0);
        assert_eq!(w.resource::<Terrain>().height_at(origin.x, origin.y), -20.0);
        assert_eq!(Light::read(w.resource::<Lighting>()), old);
        assert_eq!(w.resource::<Lighting>().haze, 0.88);
        step(&mut w, true);
        assert_eq!(w.resource::<ObjectStore>().count(), 2);
        assert_eq!(w.resource::<Terrain>().height_at(origin.x, origin.y), 0.25);
        assert_eq!(Light::read(w.resource::<Lighting>()), Light::infer(&plan));
    }

    #[test]
    fn preflight_checks_entire_footprints_and_finite_scales() {
        let t = Terrain::new(32, 1.0, 0.0);
        let mut plan = plan();
        assert!(Prepared::new(&t, &plan, Vec2::new(14.0, 0.0)).is_err());
        plan.items[1].size[0] = f32::NAN;
        assert!(Prepared::new(&t, &plan, Vec2::ZERO).is_err());
    }
}
