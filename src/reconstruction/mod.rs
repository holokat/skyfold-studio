//! SceneAnything. All inference and fitting is off-thread. Importing a reviewed
//! plan is the only operation with access to the editor's mutable scene.
mod author;
mod detail;
mod domain;
mod jobs;
mod native;
mod provider;
mod tools;
mod vision;
mod workspace;
use bevy::prelude::*;
use domain::*;
use jobs::{Job, read_frame, save_json};
use provider::Provider;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Instant,
};
pub(crate) use tools::register;
pub(crate) use workspace::window;

pub struct ReconstructionPlugin;
impl Plugin for ReconstructionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Workspace>()
            .add_systems(PreUpdate, (native::restore_lighting, pump, review).chain())
            .add_systems(
                PostUpdate,
                tools::match_camera.before(bevy::transform::TransformSystems::Propagate),
            );
        if std::env::var_os("WB_RECONSTRUCTION").is_some() {
            app.world_mut().resource_mut::<Workspace>().open = true;
        }
        register(app);
    }
}
struct Worker {
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<Job>,
    last_poll: Instant,
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if let Some(w) = &self.worker {
            w.cancel.store(true, Ordering::Relaxed);
        }
    }
}
#[derive(Resource, Default)]
pub struct Workspace {
    pub open: bool,
    input: Option<PathBuf>,
    chat: bool,
    apple: bool,
    jobs: Vec<Job>,
    worker: Option<Worker>,
    loaded: bool,
    message: String,
    login: Option<JoinHandle<Result<(), String>>>,
    apply: Option<(String, String, [f32; 2])>,
    origin: [f32; 2],
    compare: Option<Value>,
    comparing: Option<crate::mcp_tools::McpDeferred>,
}
impl Workspace {
    fn load(&mut self) {
        if !self.loaded {
            self.jobs = jobs::recent();
            self.loaded = true;
        }
    }
    fn launch(&mut self, job: Job) -> Result<String, String> {
        if self.worker.is_some() {
            return Err("Another reconstruction is running".into());
        }
        let id = job.id.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let token = cancel.clone();
        let task = job.clone();
        let handle = std::thread::Builder::new()
            .name("Skyfold reconstruction".into())
            .spawn(move || task.execute(token))
            .map_err(|e| e.to_string())?;
        self.jobs.retain(|j| j.id != id);
        self.jobs.insert(0, job);
        self.jobs.truncate(20);
        self.worker = Some(Worker {
            cancel,
            handle,
            last_poll: Instant::now(),
        });
        self.message.clear();
        Ok(id)
    }
    fn start(
        &mut self,
        source: &std::path::Path,
        provider: Provider,
        apple: bool,
    ) -> Result<String, String> {
        self.load();
        if self.worker.is_some() {
            return Err("Another reconstruction is running".into());
        }
        if apple && vision::helper().is_none() {
            return Err("Apple Vision helper not installed".into());
        }
        self.launch(Job::new(
            source,
            provider,
            if apple {
                vision::Backend::Apple
            } else {
                vision::Backend::Analytic
            },
        )?)
    }
    fn cancel(&self, id: &str) -> Result<(), String> {
        let w = self
            .worker
            .as_ref()
            .filter(|_| self.jobs.first().is_some_and(|j| j.id == id))
            .ok_or("Job is not running")?;
        w.cancel.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn resume(&mut self, id: &str, interactive: bool) -> Result<String, String> {
        self.load();
        let job = Job::load(id)?;
        if job.ready() {
            return Err("Already reconstructed".into());
        }
        if job.provider == Provider::Chatgpt && !interactive {
            return Err("Resume a ChatGPT job in the editor".into());
        }
        self.launch(job)
    }
}
fn pump(world: &mut World) {
    let mut state = world.resource_mut::<Workspace>();
    if state.login.as_ref().is_some_and(|h| h.is_finished()) {
        state.message = match state.login.take().unwrap().join() {
            Ok(Ok(())) => "Signed in with ChatGPT".into(),
            Ok(Err(e)) => e,
            Err(_) => "Sign-in interrupted".into(),
        };
    }
    if state
        .worker
        .as_ref()
        .is_some_and(|w| w.handle.is_finished())
    {
        let worker = state.worker.take().unwrap();
        match worker.handle.join() {
            Ok(j) => state.jobs[0] = j,
            Err(_) => state.message = "Worker interrupted".into(),
        }
    } else if state
        .worker
        .as_ref()
        .is_some_and(|w| w.last_poll.elapsed().as_millis() > 250)
    {
        state.worker.as_mut().unwrap().last_poll = Instant::now();
        if let Ok(j) = Job::load(&state.jobs[0].id) {
            state.jobs[0] = j;
        }
    }
    if let Some((id, revision, origin)) = state.apply.take() {
        let info = apply(world, &id, &revision, origin);
        world.resource_mut::<Workspace>().message = match info {
            Ok(x) => format!(
                "Placed {} objects. Undo reverses the scene edit.",
                x["ids"].as_array().map_or(0, Vec::len)
            ),
            Err(e) => e,
        };
    }
}
fn revision(
    t: &crate::terrain::Terrain,
    m: &crate::world::WorldMeta,
    h: &crate::history::History,
) -> String {
    format!(
        "{}-{}-{}-{}-{}",
        t.generation,
        m.seed,
        m.revision,
        h.serial(),
        h.undo_serial().unwrap_or_default()
    )
}
fn current(w: &World) -> String {
    revision(
        w.resource::<crate::terrain::Terrain>(),
        w.resource::<crate::world::WorldMeta>(),
        w.resource::<crate::history::History>(),
    )
}
fn apply(w: &mut World, id: &str, expected: &str, origin: [f32; 2]) -> Result<Value, String> {
    if current(w) != expected {
        return Err("World changed. Review the plan and revision again".into());
    }
    if w.get_resource::<crate::prompt::selection::Selection>()
        .is_some_and(|s| s.masking())
    {
        return Err("Reconstruction changes scene lighting. Leave the masked edit first".into());
    }
    let job = Job::load(id)?;
    if !job.ready() {
        return Err("Finish reconstruction before applying".into());
    }
    let plan = job.plan.as_ref().ok_or("Missing plan")?;
    let mut response = native::apply(w, plan, origin)?;
    w.resource_mut::<crate::world::WorldMeta>().dirty = true;
    response["job"] = json!(id);
    Ok(response)
}

fn review(w: &mut World) {
    use crate::mcp_tools::McpContent;
    let mut state = w.resource_mut::<Workspace>();
    let result = if let Some(mut task) = state.comparing.take() {
        let Some(r) = (task.0)(w) else {
            w.resource_mut::<Workspace>().comparing = Some(task);
            return;
        };
        r
    } else if let Some(args) = state.compare.take() {
        crate::mcp::call_tool(w, "reconstruction_compare", args)
    } else {
        return;
    };
    let mut state = w.resource_mut::<Workspace>();
    match result {
        Err(e) => state.message = e,
        Ok(contents) => {
            for c in contents {
                match c {
                    McpContent::Deferred(task) => {
                        state.comparing = Some(task);
                        state.message = "Comparing three exposures…".into();
                    }
                    McpContent::Json(v) => {
                        if let Some(loss) = v["rgb_mae"].as_array().and_then(|a| {
                            a.iter().filter_map(|v| v.as_f64()).min_by(f64::total_cmp)
                        }) {
                            state.message = format!(
                                "Best RGB error {:.1}% at {:+.1} EV. Original exposure restored.",
                                loss * 100.,
                                v["best_offset_ev"].as_f64().unwrap_or_default()
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
