//! Decode bounded, oriented keyframes. Video tools run outside the render loop.
use super::{Frame, check};
use image::{DynamicImage, ImageDecoder, ImageReader};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const MAX_SIDE: u32 = 960;
const MAX_FRAMES: usize = 9;

pub fn ingest(path: &Path, dir: &Path, cancel: &AtomicBool) -> Result<Vec<Frame>, String> {
    check(cancel)?;
    if !path.is_file() {
        return Err("Choose a local image or video file".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        extension.as_str(),
        "mov" | "mp4" | "m4v" | "webm" | "mkv" | "avi"
    ) {
        return video(path, dir, cancel);
    }
    let reader = ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| e.to_string())?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("Cannot decode image: {e}"))?;
    let (w, h) = decoder.dimensions();
    if w.min(h) < 32 || w.max(h) > 16384 || w as u64 * h as u64 > 48_000_000 {
        return Err("Choose an image at least 32 pixels across and up to 48 megapixels".into());
    }
    let orientation = decoder.orientation().map_err(|e| e.to_string())?;
    let mut rgb = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    check(cancel)?;
    rgb.apply_orientation(orientation);
    if w.max(h) > MAX_SIDE {
        rgb = rgb.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    let file = "frame-000.png".to_owned();
    let output = std::fs::File::create_new(dir.join(&file)).map_err(|e| e.to_string())?;
    let mut output = std::io::BufWriter::new(output);
    rgb.into_rgb8()
        .write_to(&mut output, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    output.flush().map_err(|e| e.to_string())?;
    Ok(vec![Frame { time: 0.0, file }])
}

fn tool(name: &str) -> PathBuf {
    for root in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        let bin = Path::new(root).join(name);
        if bin.is_file() {
            return bin;
        }
    }
    PathBuf::from(name)
}

// stdout is limited to a few timing fields or MAX_FRAMES timestamps. Never
// inherit stdin, and reap the decoder even if cancellation interrupts a seek.
fn run(command: &mut Command, cancel: &AtomicBool) -> Result<String, String> {
    check(cancel)?;
    let mut process = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Video requires FFmpeg and ffprobe: {e}"))?;
    let start = Instant::now();
    loop {
        let interrupted = check(cancel);
        if interrupted.is_err() || start.elapsed().as_secs() >= 90 {
            let _ = process.kill();
            let _ = process.wait();
            interrupted?;
            return Err("Video decoding timed out. Try a shorter clip".into());
        }
        match process.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                let _ = process.kill();
                let _ = process.wait();
                return Err(e.to_string());
            }
        }
    }
    let out = process.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(
            "Cannot decode video. Choose a readable local MP4, MOV, WebM, MKV or AVI clip".into(),
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn video(path: &Path, dir: &Path, cancel: &AtomicBool) -> Result<Vec<Frame>, String> {
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    let input = [
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        "mov,matroska,webm,avi",
    ];
    let info = run(
        Command::new(tool("ffprobe"))
            .args(input)
            .args([
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=duration,avg_frame_rate:format=duration",
                "-of",
                "json",
                "-i",
            ])
            .arg(&path),
        cancel,
    )?;
    let probe: serde_json::Value = serde_json::from_str(&info).map_err(|e| e.to_string())?;
    let stream = &probe["streams"][0];
    let seconds = [&stream["duration"], &probe["format"]["duration"]]
        .into_iter()
        .filter_map(|v| v.as_str()?.parse::<f64>().ok())
        .find(|s| s.is_finite() && *s > 0.0)
        .ok_or("Cannot determine video duration")?;
    let period = stream["avg_frame_rate"]
        .as_str()
        .and_then(|rate| {
            let (n, d) = rate.split_once('/')?;
            Some(d.parse::<f64>().ok()? / n.parse::<f64>().ok()?)
        })
        .filter(|p| p.is_finite() && *p > 0.0 && *p < seconds)
        .unwrap_or(0.0);
    let step = ((seconds - period) / (MAX_FRAMES - 1) as f64).max(0.001);
    // Select actual input frames, including frame zero. Store their decoded PTS,
    // since evenly spaced targets can differ from timestamps in a VFR stream.
    let filter = format!(
        "setpts=PTS-STARTPTS,select='gte(t,selected_n*{step}-0.00001)',\
         scale='min({MAX_SIDE},iw)':'min({MAX_SIDE},ih)':force_original_aspect_ratio=decrease,\
         metadata=mode=add:key=sample:value=1,metadata=mode=print:key=sample:file=-"
    );
    let times = run(
        Command::new(tool("ffmpeg"))
            .current_dir(dir)
            .args(["-nostdin", "-n"])
            .args(input)
            .arg("-i")
            .arg(path)
            .args([
                "-map",
                "0:v:0",
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &filter,
                "-frames:v",
                &MAX_FRAMES.to_string(),
                "-fps_mode",
                "passthrough",
                "-start_number",
                "0",
                "frame-%03d.png",
            ]),
        cancel,
    )?;
    let frames: Vec<_> = times
        .split_whitespace()
        .filter_map(|s| s.strip_prefix("pts_time:")?.parse::<f32>().ok())
        .take(MAX_FRAMES)
        .enumerate()
        .map(|(i, time)| Frame {
            time,
            file: format!("frame-{i:03}.png"),
        })
        .collect();
    if frames.len() < 2
        || frames
            .iter()
            .any(|f| !f.time.is_finite() || !dir.join(&f.file).is_file())
        || frames.windows(2).any(|p| p[0].time >= p[1].time)
    {
        return Err("Choose a clip with at least two distinct video timestamps".into());
    }
    Ok(frames)
}
