"""Run the synthetic test through a dedicated Skyfold process and its real MCP bridge."""
import argparse
import base64
import json
import os
from pathlib import Path
import select
import socket
import subprocess
import time


class Bridge:
    def __init__(self, proc):
        self.proc = proc
        self.seq = 0
        self.rpc("initialize", protocolVersion="2025-03-26", capabilities={},
                 clientInfo={"name": "sceneanything-smoke", "version": "1"})
        self.rpc("notifications/initialized")

    def rpc(self, method, **params):
        req = dict(jsonrpc="2.0", method=method, params=params)
        if not method.startswith("notifications/"):
            self.seq += 1
            req["id"] = self.seq
        self.proc.stdin.write(json.dumps(req) + "\n")
        self.proc.stdin.flush()
        if "id" not in req:
            return
        if not select.select([self.proc.stdout], [], [], 120)[0]:
            raise TimeoutError(method)
        response = json.loads(self.proc.stdout.readline())
        if "error" in response:
            raise RuntimeError(response["error"])
        assert response["id"] == req["id"]
        return response["result"]

    def call(self, name, **args):
        r = self.rpc("tools/call", name=name, arguments=args)
        if r.get("isError"):
            raise RuntimeError(name, r["content"][0]["text"])
        for item in r["content"]:
            if item["type"] == "image":
                return base64.b64decode(item["data"])
        if r["content"]:
            text = r["content"][0]["text"]
            try:
                return json.loads(text)
            except ValueError:
                return text

    def reject(self, name, **args):
        try:
            self.call(name, **args)
        except RuntimeError as e:
            print("Rejected", str(e)[:160], flush=True)
            return
        raise AssertionError(name + " should have failed")

    def wait(self, job):
        end = time.monotonic() + 60
        while time.monotonic() < end:
            s = self.call("reconstruction_status", job=job)
            if not s["running"]:
                print(job, s["stage"], s["elapsed_ms"], s["error"], flush=True)
                return s
            time.sleep(.1)
        raise TimeoutError(job)


def run(b, fixture, out):
    call = b.call
    tools = {t["name"] for t in b.rpc("tools/list")["tools"]}
    for op in ["start", "status", "resume", "cancel", "apply", "compare"]:
        assert "reconstruction_" + op in tools
    if "engine_capabilities" in tools:
        assert "reconstruction_start" in str(call("engine_capabilities", tool="reconstruction_start"))
    call("world_new", preset="plains", size="small", climate="none", seed=17)
    b.reject("reconstruction_start", path="relative.png")
    b.reject("reconstruction_status", job="..")
    b.reject("reconstruction_status", unexpected=True)
    still = b.wait(call("reconstruction_start", path=str(fixture / "scene.png"))["job"])
    assert still["stage"] == "Ready"
    has_vision = call("reconstruction_status")["apple_vision_available"]
    if has_vision:
        apple = b.wait(call("reconstruction_start", path=str(fixture / "scene.png"), apple_vision=True)["job"])
        assert apple["vision"] == "apple" and apple["stage"] == "Ready"
    # A short job can finish between RPCs while the GPU warms up. A completed
    # run is never counted as a successful cancellation. Retry on a fresh ID.
    clip = str(fixture / "pan.mp4")
    for attempt in range(3):
        candidate = call("reconstruction_start", path=clip, apple_vision=has_vision)["job"]
        try:
            call("reconstruction_cancel", job=candidate)
        except RuntimeError as error:
            if "Job is not running" not in str(error):
                raise
        stopped = b.wait(candidate)
        if stopped["stage"] == "Cancelled":
            call("reconstruction_resume", job=candidate)
            assert b.wait(candidate)["stage"] == "Ready"
            break
        assert stopped["stage"] == "Ready"
    else:
        raise AssertionError("Cancellation not exercised")
    job = call("reconstruction_start", path=clip)["job"]
    status = b.wait(job)
    assert status["stage"] == "Ready" and len(status["frames"]) > 1
    assert len(status["plan"]["items"]) == 4
    b.reject("reconstruction_apply", job=job, origin=[0, 0], revision="stale")
    assert call("objects_query")["total"] == 0
    placed = call("reconstruction_apply", job=job, origin=[0, 0], revision=status["revision"])
    print("Applied", placed, flush=True)
    assert call("objects_query")["total"] == len(placed["ids"]) == 4
    call("undo")
    assert call("objects_query")["total"] == 0
    call("redo")
    assert call("objects_query")["total"] == 4
    y = placed["ground_y"]
    call("camera_set", eye=[0, y + 1.6, 0], target=[0, y, -45])
    for name, hidden in [("workspace", False), ("render", True)]:
        data = call("screenshot", hide_ui=hidden, max_size=1280, settle_frames=60)
        (out / (name + ".png")).write_bytes(data)
    scores = call("reconstruction_compare", job=job, origin=[0, 0])
    assert len(scores["rgb_mae"]) == 3
    print("Compared", scores, flush=True)
    final_frame = len(status["frames"]) - 1
    last = call("reconstruction_compare", job=job, origin=[0, 0], frame=final_frame)
    assert abs(last["eye"][0] - status["camera_x"][-1]) < 1e-4
    assert last["eye"][0] > scores["eye"][0]
    print("Last camera", last, flush=True)
    path = str(out / "test.world")
    print(call("world_save", path=path), flush=True)
    print("Begin steady view", time.time(), flush=True)
    time.sleep(14)
    print("End steady view", time.time(), flush=True)
    call("world_load", path=path)
    time.sleep(2)
    assert call("objects_query")["total"] == 4
    (out / "result.json").write_text(json.dumps(dict(job=job, still=still["job"],
        placed=placed, scores=scores, last=last, elapsed_ms=status["elapsed_ms"]), indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("out", type=Path, help="A new directory")
    a = parser.parse_args()
    out = a.out.resolve()
    out.mkdir()
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    env = dict(os.environ, WB_MCP_PORT=str(port), WB_MCP="1", WB_FRESH="1",
               WB_SHOT=str(out / "timeout.png"), WB_SHOT_FRAMES="20000", WB_FRAMES="1",
               WB_OFFSCREEN="1280x720", WB_SCALE="1", WB_NOVSYNC="1", WB_FPS="1",
               WB_RECONSTRUCTION="1", WB_LODLOG="1", RUST_LOG="warn,world_builder=info")
    exe = str(a.executable.resolve())
    with (out / "editor.log").open("w") as log, subprocess.Popen(
            [exe], env=env, stdout=log, stderr=log) as app:
        try:
            for _ in range(360):
                if app.poll() is not None:
                    raise RuntimeError("Editor exited. Check editor.log")
                with socket.socket() as s:
                    if not s.connect_ex(("127.0.0.1", port)):
                        break
                time.sleep(.25)
            else:
                raise TimeoutError("Editor startup")
            with subprocess.Popen([exe, "--mcp-stdio", "--port", str(port), "--no-launch"],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as p:
                try:
                    run(Bridge(p), a.fixture.resolve(), out)
                finally:
                    p.stdin.close()
        finally:
            if app.poll() is None:
                app.terminate()
    import resource
    print("Peak child RSS (bytes on macOS)", resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)


if __name__ == "__main__":
    main()
