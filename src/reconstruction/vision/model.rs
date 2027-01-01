//! Run each Apple Vision pass in a separate process. No model outlives a
//! keyframe, and the caller can cancel even during a framework call.
use super::{AtomicBool, Path, RgbImage, check};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Default, Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    #[default]
    Analytic,
    Apple,
}
pub trait VisionModel {
    fn instances(
        &self,
        frame: &Path,
        img: &RgbImage,
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<u8>>, String>;
}
pub fn helper() -> Option<std::path::PathBuf> {
    let path = std::env::current_exe()
        .ok()?
        .with_file_name("skyfold-vision");
    (cfg!(target_os = "macos") && path.is_file() && !path.is_symlink()).then_some(path)
}
impl VisionModel for Backend {
    fn instances(
        &self,
        frame: &Path,
        img: &RgbImage,
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<u8>>, String> {
        if *self == Self::Analytic {
            return Ok(None);
        }
        check(cancel)?;
        let out = frame.with_extension("instances");
        if out.is_symlink() {
            return Err("Linked mask refused".into());
        }
        let file = fs::File::create(&out).map_err(|e| e.to_string())?;
        let mut child =
            Command::new(helper().ok_or("Install skyfold-vision beside the editor first")?)
                .arg("segment")
                .arg(frame)
                .stdout(file)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| e.to_string())?;
        let start = Instant::now();
        loop {
            if check(cancel).is_err() || start.elapsed() > Duration::from_secs(45) {
                let _ = child.kill();
                let _ = child.wait();
                check(cancel)?;
                return Err("Apple Vision timed out".into());
            }
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                if !status.success() {
                    return Err("Apple Vision could not segment this frame".into());
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let expected = img.width() as u64 * img.height() as u64;
        let meta = out.symlink_metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() != expected {
            return Err("Invalid Apple Vision mask".into());
        }
        fs::read(out).map(Some).map_err(|e| e.to_string())
    }
}
