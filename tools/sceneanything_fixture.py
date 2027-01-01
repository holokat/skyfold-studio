"""Generate synthetic test media and analytic ground truth for reconstruction.

Run with a fresh output directory. Only the fixture generator reads the geometry.
The reconstruction input is the RGB still or the H.264 clip, never truth.json.
"""
import argparse
import json
import math
from pathlib import Path
import struct
import subprocess
import zlib

WIDTH, HEIGHT = 800, 450
FPS, FRAMES = 12, 25
F = WIDTH / (2 * math.tan(math.radians(30)))
EYE = 1.6
SKY, GROUND = (160, 202, 235), (203, 184, 140)
# Synthetic planar silhouettes. Thickness is deliberately unobservable.
# kind, world x, optical depth, width, height, RGB
OBJECTS = [
    ("box", -3.65, 10.3, 1.38, 1.7, (182, 60, 47)),
    ("tree", -1.30, 8.2, 1.47, 3.15, (44, 121, 63)),
    ("building", 1.2, 11.0, 3.10, 3.6, (48, 82, 151)),
    ("rock", 3.6, 8.4, 1.30, 0.94, (101, 103, 109)),
]


def camera_x(i):
    return 0.84 * i / (FRAMES - 1)


def project(obj, camera):
    _, x, z, w, h, _ = obj
    left = WIDTH / 2 + (x - camera - w / 2) * F / z
    bottom = HEIGHT / 2 + EYE * F / z
    return (left, bottom - h * F / z, left + w * F / z, bottom)


def draw(rows, rect, color, points):
    """Scan-convert normalized polygon vertices at pixel centers."""
    l, t, r, b = rect
    vertices = [(l + x * (r - l), t + y * (b - t)) for x, y in points]
    for y in range(math.floor(t), math.ceil(b)):
        line = y + 0.5
        crossings = sorted(
            x0 + (x1 - x0) * (line - y0) / (y1 - y0)
            for (x0, y0), (x1, y1) in zip(vertices, vertices[1:] + vertices[:1])
            if min(y0, y1) <= line < max(y0, y1)
        )
        for x0, x1 in zip(crossings[::2], crossings[1::2]):
            a, end = math.ceil(x0 - 0.5), math.ceil(x1 - 0.5)
            assert 0 <= a <= end <= WIDTH and 0 <= y < HEIGHT
            rows[y][3 * a:3 * end] = bytes(color) * (end - a)


def render(camera):
    rows = [bytearray(SKY if y < HEIGHT / 2 else GROUND) * WIDTH for y in range(HEIGHT)]
    for obj in OBJECTS:
        kind, *_, color = obj
        rect = project(obj, camera)
        if kind == "tree":
            draw(rows, rect, (95, 67, 41), [(0.42, 0.45), (0.58, 0.45), (0.58, 1), (0.42, 1)])
            draw(rows, rect, color, [(0.47, 0), (0.53, 0), (1, 0.65), (1, 0.72), (0, 0.72), (0, 0.65)])
        elif kind == "building":
            draw(rows, rect, color, [(0, 0.26), (0.48, 0), (0.52, 0), (1, 0.26), (1, 1), (0, 1)])
            draw(rows, rect, (27, 42, 70), [(0.38, 0.54), (0.62, 0.54), (0.62, 1), (0.38, 1)])
        elif kind == "rock":
            draw(rows, rect, color, [(0, 0.56), (0.25, 0.08), (0.68, 0), (1, 0.53), (0.93, 1), (0.14, 1)])
        else:
            draw(rows, rect, color, [(0, 0), (1, 0), (1, 1), (0, 1)])
    return rows


def png_chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    out = parser.parse_args().out
    out.mkdir(parents=True, exist_ok=True)
    header = struct.pack(">IIBBBBB", WIDTH, HEIGHT, 8, 2, 0, 0, 0)
    data = zlib.compress(b"".join(b"\0" + row for row in render(0)))
    with (out / "scene.png").open("xb") as png:
        png.write(b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", header) + png_chunk(b"IDAT", data) + png_chunk(b"IEND", b""))
    with subprocess.Popen([
        "ffmpeg", "-nostdin", "-v", "error", "-n", "-f", "rawvideo", "-pix_fmt", "rgb24",
        "-s", f"{WIDTH}x{HEIGHT}", "-r", str(FPS), "-i", "pipe:0", "-c:v", "libx264",
        "-threads", "1", "-pix_fmt", "yuv420p", "-crf", "16", str(out / "pan.mp4"),
    ], stdin=subprocess.PIPE) as video:
        for i in range(FRAMES):
            video.stdin.write(b"".join(render(camera_x(i))))
    if video.returncode:
        raise SystemExit("ffmpeg failed")
    truth = {
        "synthetic": True, "width": WIDTH, "height": HEIGHT, "horizontal_fov": 60,
        "camera_height": EYE, "fps": FPS, "ground": GROUND, "sky": SKY,
        "items": [dict(kind=k, x=x, depth=z, width=w, height=h, rgb=color)
                  for k, x, z, w, h, color in OBJECTS],
        "frames": [dict(time=i / FPS, camera_x=camera_x(i),
                        xyxy=[project(o, camera_x(i)) for o in OBJECTS])
                   for i in range(FRAMES)],
    }
    with (out / "truth.json").open("x") as output:
        json.dump(truth, output, indent=2)
        output.write("\n")


if __name__ == "__main__":
    main()
