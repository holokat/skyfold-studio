//! The worker never owns an engine reference. Only the explicit Apply operation
//! can change the open world. Checkpoints contain bounded evidence, not credentials.
use super::{
    Frame, Observation, Plan,
    author::{self, Audit},
    provider::{Astra, Brief, Inference, Local, Provider},
    vision,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub version: u32,
    pub id: String,
    pub source: PathBuf,
    pub provider: Provider,
    #[serde(default)]
    pub vision: vision::Backend,
    pub stage: String,
    pub progress: u8,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    pub frames: Vec<Frame>,
    pub brief: Option<Brief>,
    pub observation: Option<Observation>,
    pub plan: Option<Plan>,
    pub audit: Option<Audit>,
}
pub fn root() -> PathBuf {
    crate::paths::user_data_dir().join("reconstructions")
}
pub fn read_frame(path: &Path) -> Result<image::DynamicImage, String> {
    let m = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !m.is_file() || m.len() > 8_000_000 {
        return Err("Invalid cached frame".into());
    }
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(960);
    limits.max_image_height = Some(960);
    limits.max_alloc = Some(32 << 20);
    reader.limits(limits);
    reader.decode().map_err(|e| e.to_string())
}
pub fn save_json(dir: &Path, name: &str, data: &impl Serialize) -> Result<(), String> {
    let buffer = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
    let temp = dir.join(format!(".{name}.tmp"));
    if temp.is_symlink() {
        return Err("Linked checkpoint refused".into());
    }
    let mut out = fs::File::create(&temp).map_err(|e| e.to_string())?;
    use std::io::Write;
    out.write_all(&buffer)
        .and_then(|_| out.sync_all())
        .and_then(|_| fs::rename(&temp, dir.join(name)))
        .map_err(|e| e.to_string())
}
impl Job {
    pub fn new(path: &Path, provider: Provider, vision: vision::Backend) -> Result<Self, String> {
        let source = fs::canonicalize(path).map_err(|e| e.to_string())?;
        if !source.is_file() || source.to_str().is_none() {
            return Err("Choose an image or video".into());
        }
        let mut bytes = [0u8; 12];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let id = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let dir = root().join(&id);
        fs::create_dir_all(root()).map_err(|e| e.to_string())?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).map_err(|e| e.to_string())?;
        let job = Self {
            version: 1,
            id,
            source,
            provider,
            vision,
            stage: "Queued".into(),
            progress: 0,
            error: None,
            elapsed_ms: 0,
            frames: vec![],
            brief: None,
            observation: None,
            plan: None,
            audit: None,
        };
        job.save()?;
        Ok(job)
    }
    pub fn dir(&self) -> PathBuf {
        root().join(&self.id)
    }
    pub fn save(&self) -> Result<(), String> {
        save_json(&self.dir(), "job.json", self)
    }
    pub fn load(id: &str) -> Result<Self, String> {
        if id.len() != 24 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid reconstruction ID".into());
        }
        let dir = root().join(id);
        let file = dir.join("job.json");
        let m = file.symlink_metadata().map_err(|e| e.to_string())?;
        if dir.is_symlink() || !m.is_file() || m.len() > 512 * 1024 {
            return Err("Invalid reconstruction checkpoint".into());
        }
        let j: Self = serde_json::from_slice(&fs::read(file).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        if j.version != 1
            || j.id != id
            || j.frames.len() > 9
            || j.frames
                .iter()
                .enumerate()
                .any(|(n, f)| f.file != format!("frame-{n:03}.png") || !f.time.is_finite())
            || j.observation.as_ref().is_some_and(|o| {
                o.camera_x.len() != j.frames.len()
                    || o.items.len() > 32
                    || o.width > 960
                    || o.height > 960
            })
        {
            return Err("Invalid reconstruction metadata".into());
        }
        if j.ready() && (j.observation.is_none() || j.frames.is_empty() || j.audit.is_none()) {
            return Err("Incomplete reconstruction checkpoint".into());
        }
        if let Some(obs) = &j.observation {
            if obs.width.min(obs.height) < 32
                || obs.camera_x.iter().any(|v| !(-32.0..=32.0).contains(v))
            {
                return Err("Invalid camera track".into());
            }
            super::check_plan(
                &Plan {
                    items: obs.items.clone(),
                    ground: obs.ground,
                    sky: obs.sky,
                    sun_elevation: 45.,
                    roughness: 0.82,
                },
                j.frames.len(),
            )?;
        }
        if let Some(b) = &j.brief {
            b.validate()?;
        }
        if let Some(p) = &j.plan {
            super::check_plan(p, j.frames.len())?;
        }
        Ok(j)
    }
    pub fn ready(&self) -> bool {
        self.stage == "Ready" && self.plan.is_some() && self.progress == 100
    }
    fn checkpoint(&mut self, stage: &str, progress: u8, cancel: &AtomicBool) -> Result<(), String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        self.stage = stage.into();
        self.progress = progress;
        self.save()
    }
    fn pipeline(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        self.error = None;
        let dir = self.dir();
        if self.frames.is_empty() {
            self.checkpoint("Reading keyframes", 5, cancel)?;
            // A cancelled decoder may have left partial files. Keep these out of
            // the new attempt so recovery never consumes an incomplete frame.
            let mut nonce = [0u8; 8];
            getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
            let attempt = dir.join(format!("decode-{:016x}", u64::from_le_bytes(nonce)));
            fs::create_dir(&attempt).map_err(|e| e.to_string())?;
            let frames = vision::ingest(&self.source, &attempt, cancel)?;
            for f in &frames {
                let dest = dir.join(&f.file);
                if dest.symlink_metadata().is_ok() {
                    fs::rename(&dest, attempt.join(format!("previous-{}", f.file)))
                        .map_err(|e| e.to_string())?;
                }
                fs::rename(attempt.join(&f.file), dest).map_err(|e| e.to_string())?;
            }
            self.frames = frames;
        }
        if self.frames.is_empty() {
            return Err("No usable frames".into());
        }
        for f in &self.frames {
            read_frame(&dir.join(&f.file))?;
        }
        if self.brief.is_none() {
            self.checkpoint("Identifying objects", 25, cancel)?;
            let provider: &dyn Inference = match self.provider {
                Provider::Local => &Local,
                Provider::Chatgpt => &Astra,
            };
            self.brief = Some(provider.observe(&dir.join(&self.frames[0].file), cancel)?);
        }
        let brief = self.brief.clone().ok_or("No author brief")?;
        if self.observation.is_none() {
            self.checkpoint("Solving camera and depth", 45, cancel)?;
            self.observation = Some(vision::estimate(
                &self.vision,
                &dir,
                &self.frames,
                &brief.regions,
                cancel,
            )?);
        }
        self.checkpoint("Fitting geometry and materials", 75, cancel)?;
        let (p, a) = author::assemble(
            self.observation.as_ref().ok_or("No observations")?,
            &brief,
            &dir,
            cancel,
        )?;
        self.audit = Some(a);
        self.plan = Some(p);
        self.checkpoint("Ready", 100, cancel)
    }
    pub fn execute(mut self, cancel: Arc<AtomicBool>) -> Self {
        let now = Instant::now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.pipeline(&cancel)))
            .unwrap_or_else(|_| Err("Reconstruction worker interrupted".into()));
        self.elapsed_ms = self
            .elapsed_ms
            .saturating_add(now.elapsed().as_millis() as u64);
        if let Err(e) = r {
            self.stage = if cancel.load(Ordering::Relaxed) {
                "Cancelled"
            } else {
                "Failed"
            }
            .into();
            self.error = Some(e);
        }
        if let Err(e) = self.save() {
            self.stage = "Failed".into();
            self.error = Some(e);
        }
        self
    }
}
pub fn recent() -> Vec<Job> {
    let Ok(entries) = fs::read_dir(root()) else {
        return vec![];
    };
    let mut files = entries
        .flatten()
        .filter_map(|e| {
            Some((
                e.path().join("job.json").metadata().ok()?.modified().ok()?,
                e.file_name().into_string().ok()?,
            ))
        })
        .collect::<Vec<_>>();
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .take(20)
        .filter_map(|(_, id)| Job::load(&id).ok())
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_external_ids() {
        for id in ["", "../../example", "00000000000000000000000/"] {
            assert!(Job::load(id).is_err());
        }
    }
}

#[cfg(test)]
mod integration {
    use super::*;
    #[test]
    #[ignore = "Requires the generated synthetic fixture and explicit ChatGPT usage"]
    fn chatgpt_image_to_scene() {
        let dir = PathBuf::from(
            std::env::var_os("SKYFOLD_SYNTHETIC_FIXTURE")
                .expect("Generate the synthetic test first"),
        );
        let job = Job::new(
            &dir.join("scene.png"),
            Provider::Chatgpt,
            vision::Backend::Analytic,
        )
        .unwrap()
        .execute(Default::default());
        assert!(job.ready(), "{:?}", job.error);
        assert!(!job.brief.as_ref().unwrap().regions.is_empty());
        println!("ChatGPT job {} in {} ms", job.id, job.elapsed_ms);
    }
}
