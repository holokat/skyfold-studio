//! MCP exposes local processing only. A remote submission requires editor consent.
use super::*;
use crate::mcp_tools::{McpAppExt, McpContent, McpTool, arg};

type Response = Result<Vec<McpContent>, String>;
fn reply(v: Value) -> Response {
    Ok(vec![McpContent::Json(v)])
}
fn id_schema() -> Value {
    json!({"type":"object","properties":{"job":{"type":"string","description":"Reconstruction ID"}},"required":["job"]})
}
pub(crate) fn register(app: &mut App) {
    app.mcp_tool(McpTool {
        name: "reconstruction_start",
        description: "Start an offline image or continuous video reconstruction from an absolute local file path. A level, side-moving camera and visible object bases are required. Returns a job ID. Never uploads footage.",
        input_schema: || json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Absolute path to image or video"
                },
                "apple_vision": {
                    "type": "boolean",
                    "default": false,
                    "description": "Also use the local Apple Vision helper for foreground masks"
                }
            },
            "required": [
                "path"
            ]
        }),
        run: |w, a| {
            let path: PathBuf = arg(&a, "path")?;
            if !path.is_absolute() {
                return Err("Use an absolute source path".into());
            }
            let apple = a["apple_vision"].as_bool().unwrap_or(false);
            let id = w.resource_mut::<Workspace>().start(&path, Provider::Local, apple)?;
            reply(json!({"job":id}))
        },
    });
    app.mcp_tool(McpTool {
        name: "reconstruction_status",
        description: "Read reconstruction progress, evidence, object plan, fit and current world revision. Omit job for recent jobs and supported authoring operations.",
        input_schema: || json!({
            "type": "object",
            "properties": {
                "job": {
                    "type": "string"
                }
            }
        }),
        run: |w, a| {
            let revision = current(w);
            if let Some(id) = a["job"].as_str() {
                let job = Job::load(id)?;
                let state=w.resource::<Workspace>();
                let running=state.worker.is_some() && state.jobs.first().is_some_and(|j| j.id == id);
                return reply(json!({
                    "job":job.id, "progress":job.progress, "stage":job.stage, "error":job.error,
                    "elapsed_ms":job.elapsed_ms, "frames":job.frames, "provider":job.provider,
                    "vision":job.vision, "plan":job.plan, "audit":job.audit,
                    "camera_x":job.observation.as_ref().map(|o|&o.camera_x),
                    "revision":revision, "running":running
                }));
            }
            let recent:Vec<_>=jobs::recent().into_iter().map(|j|json!({
                "job":j.id, "stage":j.stage, "progress":j.progress
            })).collect();
            reply(json!({
                "jobs":recent, "revision":revision, "apple_vision_available":vision::helper().is_some(),
                "providers":["local","ChatGPT via editor"], "classes":["box","building","tree","rock"],
                "operations":["reconstruction_start","reconstruction_cancel","reconstruction_resume",
                              "reconstruction_apply","reconstruction_compare"]
            }))
        },
    });
    app.mcp_tool(McpTool {
        name: "reconstruction_cancel",
        description: "Cancel a running reconstruction and retain its last checkpoint.",
        input_schema: id_schema,
        run: |w, a| {
            w.resource::<Workspace>()
                .cancel(&arg::<String>(&a, "job")?)?;
            reply(json!({"cancelling":true}))
        },
    });
    app.mcp_tool(McpTool {
        name: "reconstruction_resume",
        description: "Resume an interrupted local reconstruction using its saved observations.",
        input_schema: id_schema,
        run: |w, a| {
            let id = w
                .resource_mut::<Workspace>()
                .resume(&arg::<String>(&a, "job")?, false)?;
            reply(json!({"job":id}))
        },
    });
    app.mcp_tool(McpTool {
        name: "reconstruction_apply",
        description: "Apply a reviewed reconstruction to the current world in one undo step. Levels and paints a patch, places objects and changes sunlight. Supply the revision from reconstruction_status and the camera origin [x,z] in metres. Depth runs towards negative Z.",
        input_schema: || json!({
            "type": "object",
            "properties": {
                "job": {
                    "type": "string"
                },
                "revision": {
                    "type": "string"
                },
                "origin": {
                    "type": "array",
                    "items": {
                        "type": "number"
                    },
                    "minItems": 2,
                    "maxItems": 2
                }
            },
            "required": [
                "job",
                "revision",
                "origin"
            ]
        }),
        run: |w, a| {
            let id=arg::<String>(&a,"job")?;
            let revision=arg::<String>(&a,"revision")?;
            reply(apply(w,&id,&revision,arg(&a,"origin")?)?)
        },
    });
    app.mcp_tool(McpTool {
        name: "reconstruction_compare",
        description: "Compare native renders to a job frame using its estimated camera at the supplied origin. Render exposure candidates with the same camera, restore exposure, and report normalized RGB errors and the best offset in stops. The best render is saved in the job folder.",
        input_schema: || json!({
            "type": "object",
            "properties": {
                "job": {
                    "type": "string"
                },
                "origin": {
                    "type": "array",
                    "items": {
                        "type": "number"
                    },
                    "minItems": 2,
                    "maxItems": 2
                },
                "frame": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 8
                }
            },
            "required": [
                "job",
                "origin"
            ]
        }),
        run: compare
    });
}

#[derive(Resource)]
pub(super) struct CompareActive {
    eye: Vec3,
    aspect: f32,
    original_fov: f32,
    generation: u64,
}

// Reuse the main camera and the normal render graph. Center-crop to
// the footage aspect rather than stretching a viewport to fit the photo.
pub(super) fn match_camera(
    active: Option<Res<CompareActive>>,
    mut camera: Query<(&mut Transform, &mut Projection), With<crate::camera::MainCamera>>,
) {
    let Some(view) = active else { return };
    if let Ok((mut pose, mut projection)) = camera.single_mut()
        && let Projection::Perspective(lens) = &mut *projection
    {
        *pose = Transform::from_translation(view.eye);
        lens.fov = 2. * (30f32.to_radians().tan() / lens.aspect_ratio.min(view.aspect)).atan();
    }
}

fn restore_camera(w: &mut World) {
    let Some(view) = w.remove_resource::<CompareActive>() else {
        return;
    };
    if w.resource::<crate::terrain::Terrain>().generation != view.generation {
        return;
    }
    if let Ok(mut projection) = w
        .query_filtered::<&mut Projection, With<crate::camera::MainCamera>>()
        .single_mut(w)
        && let Projection::Perspective(lens) = &mut *projection
    {
        lens.fov = view.original_fov;
    }
}

fn compare(w: &mut World, a: Value) -> Response {
    use crate::sky::Lighting;
    if w.contains_resource::<CompareActive>() {
        return Err("Comparison already in progress".into());
    }
    let job = Job::load(&arg::<String>(&a, "job")?)?;
    if !job.ready() {
        return Err("Finish reconstruction first".into());
    }
    let n = a["frame"].as_u64().unwrap_or(0) as usize;
    let frame = job.frames.get(n).ok_or("Frame out of range")?;
    let reference = read_frame(&job.dir().join(&frame.file))?
        .thumbnail(320, 320)
        .to_rgb8();
    let [x, z] = arg::<[f32; 2]>(&a, "origin")?;
    let obs = job.observation.as_ref().ok_or("Missing camera track")?;
    let aspect = reference.width() as f32 / reference.height() as f32;
    let terrain = w.resource::<crate::terrain::Terrain>();
    let eye = Vec3::new(x + obs.camera_x[n], terrain.height_at(x, z) + 1.6, z);
    if !eye.is_finite() || !terrain.in_bounds(eye.x, z) {
        return Err("Camera outside terrain".into());
    }
    let original_fov = match w
        .query_filtered::<&Projection, With<crate::camera::MainCamera>>()
        .single(w)
    {
        Ok(Projection::Perspective(p)) => p.fov,
        _ => return Err("A perspective editor camera is required".into()),
    };
    let initial = w.resource::<Lighting>().exposure_comp;
    let start = current(w);
    let generation = w.resource::<crate::terrain::Terrain>().generation;
    let capture = |w: &mut World| {
        let result = crate::mcp::call_tool(
            w,
            "screenshot",
            json!({"hide_ui":true,"max_size":960,"settle_frames":20}),
        )?;
        result
            .into_iter()
            .find_map(|v| {
                if let McpContent::Deferred(d) = v {
                    Some(d)
                } else {
                    None
                }
            })
            .ok_or_else(|| "Screenshot unavailable".to_string())
    };
    let mut pending = capture(w)?;
    w.insert_resource(CompareActive {
        eye,
        aspect,
        original_fov,
        generation,
    });
    let mut best_frame = None;
    let mut best_loss = f32::INFINITY;
    let offsets = [0f32, -0.5, 0.5].map(|v| (initial + v).clamp(-3., 3.) - initial);
    let mut errors = Vec::new();
    let mut interrupted = false;
    Ok(vec![McpContent::deferred(move |w| {
        let i = errors.len();
        let exposure = initial + offsets[i];
        interrupted |= current(w) != start || w.resource::<Lighting>().exposure_comp != exposure;
        let result = (pending.0)(w)?;
        let scored = (|| -> Result<f32, String> {
            if interrupted {
                return Err("Scene changed during comparison".into());
            }
            let png = result?
                .into_iter()
                .find_map(|v| {
                    if let McpContent::Png(p) = v {
                        Some(p)
                    } else {
                        None
                    }
                })
                .ok_or("Missing render")?;
            let raw = image::load_from_memory(&png).map_err(|e| e.to_string())?;
            let width = raw
                .width()
                .min((raw.height() as f32 * aspect).round() as u32)
                .max(1);
            let height = raw
                .height()
                .min((raw.width() as f32 / aspect).round() as u32)
                .max(1);
            let crop = raw.crop_imm(
                (raw.width() - width) / 2,
                (raw.height() - height) / 2,
                width,
                height,
            );
            let img = crop
                .resize_exact(
                    reference.width(),
                    reference.height(),
                    image::imageops::FilterType::Triangle,
                )
                .to_rgb8();
            let sum = img
                .as_raw()
                .iter()
                .zip(reference.as_raw())
                .map(|(x, y)| x.abs_diff(*y) as u64)
                .sum::<u64>();
            let loss = sum as f32 / (reference.as_raw().len() as f32 * 255.);
            if loss < best_loss {
                best_loss = loss;
                best_frame = Some(crop);
            }
            Ok(loss)
        })();
        if w.resource::<Lighting>().exposure_comp == exposure
            && w.resource::<crate::terrain::Terrain>().generation == generation
        {
            w.resource_mut::<Lighting>().exposure_comp = initial;
        }

        let error = match scored {
            Ok(v) => v,
            Err(e) => {
                restore_camera(w);
                return Some(Err(e));
            }
        };
        errors.push(error);
        if errors.len() == offsets.len() {
            restore_camera(w);
            let name = format!("comparison-{n:03}.png");
            let path = job.dir().join(&name);
            if path.is_symlink() {
                return Some(Err("Linked render refused".into()));
            }
            if let Some(img) = best_frame.take()
                && let Err(e) = img.save(path)
            {
                return Some(Err(e.to_string()));
            }
            let best = (0..errors.len())
                .min_by(|&a, &b| errors[a].total_cmp(&errors[b]))
                .unwrap();
            return Some(reply(
                json!({"frame":n,"render":name,"eye":eye.to_array(),"offsets_ev":offsets,"rgb_mae":errors,"best_offset_ev":offsets[best]}),
            ));
        }
        match capture(w) {
            Ok(d) => {
                pending = d;

                w.resource_mut::<Lighting>().exposure_comp = initial + offsets[errors.len()];
                None
            }
            Err(e) => {
                restore_camera(w);
                Some(Err(e))
            }
        }
    })])
}
