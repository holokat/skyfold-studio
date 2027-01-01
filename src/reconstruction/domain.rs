//! Persistent values only. Image buffers and engine handles never enter a checkpoint.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub time: f32,
    pub file: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Region {
    pub label: String,
    pub kind: String,
    pub rect: [f32; 4],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub label: String,
    pub kind: String,
    pub x: f32,
    pub depth: f32,
    pub size: [f32; 3],
    pub rgb: [u8; 3],
    pub evidence: Vec<usize>,
    #[serde(default)]
    pub conifer: bool,
    /// Left, right, height on the façade in 255ths of object bounds.
    #[serde(default)]
    pub panel: Option<[u8; 3]>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Observation {
    pub items: Vec<Item>,
    pub camera_x: Vec<f32>,
    pub width: u32,
    pub height: u32,
    pub ground: [u8; 3],
    pub sky: [u8; 3],
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub items: Vec<Item>,
    pub ground: [u8; 3],
    pub sky: [u8; 3],
    pub sun_elevation: f32,
    pub roughness: f32,
}

impl Item {
    // The contact ray hits the visible front wall of a rectilinear
    // structure. A stem or boulder is measured near its center instead.
    pub fn center_depth(&self) -> f32 {
        if matches!(self.kind.as_str(), "building" | "box") {
            self.depth + self.size[2] * 0.5
        } else {
            self.depth
        }
    }
}

pub fn check_class(label: &str, kind: &str) -> Result<(), String> {
    if !matches!(kind, "tree" | "rock" | "building" | "box")
        || label.trim().is_empty()
        || label.len() > 96
        || label.chars().any(char::is_control)
    {
        return Err("Invalid object class or label".into());
    }
    Ok(())
}
pub fn check_plan(p: &Plan, n: usize) -> Result<(), String> {
    if !(1..=32).contains(&p.items.len())
        || !(5.0..=85.0).contains(&p.sun_elevation)
        || !(0.05..=1.0).contains(&p.roughness)
    {
        return Err("Invalid scene limits".into());
    }
    for item in &p.items {
        check_class(&item.label, &item.kind)?;
        if item
            .panel
            .is_some_and(|[l, r, h]| item.kind != "building" || l >= r || h == 0 || h > 185)
            || (item.conifer && item.kind != "tree")
            || !(-32.0..=32.0).contains(&item.x)
            || !(1.0..=48.0).contains(&item.depth)
            || !item.size.iter().all(|v| (0.05..=16.0).contains(v))
            || item.evidence.is_empty()
            || item.evidence.iter().any(|&i| i >= n)
        {
            return Err(format!(
                "Unsupported bounds or missing evidence for {}",
                item.label
            ));
        }
    }
    Ok(())
}
