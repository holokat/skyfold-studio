"""Compare a reconstruction job with the synthetic fixture's analytic truth.

Use --screenshot with a matching Skyfold camera view. RGB metrics compare the
whole screenshot resized to the selected keyframe, without alignment or masking.
Thickness is inferred, so it has no ground-truth error metric.
"""
import argparse
import json
import math
from pathlib import Path
from statistics import mean
import subprocess


def project(item, camera, truth):
    w, h = truth["width"], truth["height"]
    scale = w / (2 * math.tan(math.radians(truth["horizontal_fov"] / 2)) * item["depth"])
    x = w / 2 + (item["x"] - camera) * scale
    bottom = h / 2 + truth["camera_height"] * scale
    half = item["size"][0] * scale / 2
    return (x - half, bottom - item["size"][1] * scale, x + half, bottom)


def iou(a, b):
    area = lambda r: (r[2] - r[0]) * (r[3] - r[1])
    intersection = math.prod(max(0.0, min(a[d+2], b[d+2]) - max(a[d], b[d])) for d in (0, 1))
    return intersection / (area(a) + area(b) - intersection)


def geometry(items, camera, refs, truth):
    # Match by first-view box overlap, independent of kind. Count missed and
    # extra objects separately from geometry errors on matched objects.
    predicted = [project(item, camera[0], truth) for item in items]
    candidates = sorted(
        ((iou(rect, box), i, j) for i, rect in enumerate(predicted)
         for j, box in enumerate(refs[0]["xyxy"])), reverse=True)
    seen, found = set(), set()
    matches, all_iou = [], []
    for overlap, i, j in candidates:
        if overlap < 0.5 or i in seen or j in found:
            continue
        seen.add(i)
        found.add(j)
        item, ref = items[i], truth["items"][j]
        projected = [iou(project(item, pose, truth), frame["xyxy"][j])
                     for pose, frame in zip(camera, refs)]
        all_iou.extend(projected)
        matches.append({
            "reference": ref["kind"], "predicted": item["kind"],
            "x_error_m": abs(item["x"] - ref["x"]),
            "depth_error_m": abs(item["depth"] - ref["depth"]),
            "width_error_m": abs(item["size"][0] - ref["width"]),
            "height_error_m": abs(item["size"][1] - ref["height"]),
            "mean_box_iou": mean(projected),
        })
    count = len(truth["items"])
    return {
        "matches": matches, "missed": count - len(found), "extra": len(items) - len(seen),
        "precision_at_0.5": len(matches) / max(1, len(items)), "recall_at_0.5": len(matches) / count,
        "correct_kind_per_reference": sum(m["reference"] == m["predicted"] for m in matches) / count,
        "matched_mean_box_iou": mean(all_iou) if matches else None,
        **{f"matched_{axis}_mae_m": mean(m[f"{axis}_error_m"] for m in matches) if matches else None
           for axis in ("x", "depth", "width", "height")},
    }


def rgb(path, width, height):
    codec = {".png": "png", ".jpg": "mjpeg", ".jpeg": "mjpeg", ".webp": "webp"}[path.suffix.lower()]
    data = subprocess.check_output([
        "ffmpeg", "-nostdin", "-v", "error", "-protocol_whitelist", "file", "-f", "image2pipe",
        "-c:v", codec, "-max_pixels", "33554432", "-i", str(path.resolve()), "-frames:v", "1",
        "-vf", f"scale={width}:{height}:flags=lanczos", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1",
    ], timeout=30)
    if len(data) != 3 * width * height:
        raise ValueError(f"Could not decode {path}")
    return data


def appearance(source, screenshot, w, h):
    if not (0 < w <= 960 and 0 < h <= 960):
        raise ValueError("Expected a keyframe of at most 960 pixels on each side")
    a, b = rgb(source, w, h), rgb(screenshot, w, h)
    mae = sum(abs(x-y) for x, y in zip(a, b)) / len(a)
    mse = sum((x-y)**2 for x, y in zip(a, b)) / len(a)
    return {"width": w, "height": h, "rgb_mae_0_255": mae,
            "psnr_db": 10 * math.log10(255**2 / mse) if mse else "infinite"}


def score(job, truth):
    if not truth.get("synthetic"):
        raise ValueError("Expected analytic truth from sceneanything_fixture.py")
    obs = job["observation"]
    camera, frames = obs["camera_x"], job["frames"]
    if not camera or len(camera) != len(frames):
        raise ValueError("Need one camera estimate per input frame")
    refs = [min(truth["frames"], key=lambda t: abs(t["time"] - f["time"])) for f in frames]
    if any(abs(r["time"] - f["time"]) > 0.5 / truth["fps"] + 1e-5 for r, f in zip(refs, frames)):
        raise ValueError("Input timestamps fall outside the fixture")
    errors = [abs(x - r["camera_x"]) for x, r in zip(camera, refs)]
    result = {"frames": len(frames), "camera_x_mae_m": mean(errors), "camera_x_max_error_m": max(errors),
              "observation": geometry(obs["items"], camera, refs, truth)}
    if job.get("plan"):
        result["plan"] = geometry(job["plan"]["items"], camera, refs, truth)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("job", type=Path, help="Job directory or job.json")
    parser.add_argument("truth", type=Path, help="Fixture truth.json")
    parser.add_argument("--screenshot", type=Path, help="Matching Skyfold screenshot")
    parser.add_argument("--frame", type=int, default=0, help="Zero-based screenshot keyframe")
    args = parser.parse_args()
    path = args.job / "job.json" if args.job.is_dir() else args.job
    job = json.loads(path.read_text())
    report = score(job, json.loads(args.truth.read_text()))
    if args.screenshot:
        if not 0 <= args.frame < len(job["frames"]):
            parser.error("Selected frame is outside the job")
        obs = job["observation"]
        source = (path.parent / job["frames"][args.frame]["file"]).resolve()
        if not source.is_relative_to(path.parent.resolve()):
            parser.error("Input frame must be in the job directory")
        report["screenshot"] = {"frame": args.frame, **appearance(
            source, args.screenshot, obs["width"], obs["height"])}
    print(json.dumps(report, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
