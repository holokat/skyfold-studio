# Scene reconstruction in Skyfold Studio

Use **Objects › Scenes › Scene reconstruction** to turn an image or a short, continuous side-moving clip into an editable patch of land. This first implementation works best with a level camera, a plain background and a few separated objects whose bases are visible.

| Synthetic source | Skyfold render on Metal |
| --- | --- |
| ![Synthetic reference with a box, a tree, a building and a rock](scene-reconstruction/source.png) | ![Four native models on a sand patch in the editor](scene-reconstruction/metal.png) |

The engine estimated the layout from RGB frames. The fixture generator wrote the answer key separately. Only the scoring script reads that key. The render uses the normal Skyfold camera, materials, terrain and sky. You can walk behind the objects, change their transforms and relight the scene.

## Try it

1. Open an editable world. Choose **Scene reconstruction**, then **Choose footage**. The local path needs no account. Optional Apple Vision masks require the helper below.
2. Choose **Reconstruct**. The worker saves progress in the local reconstruction directory. Cancel or restart the editor and choose **Resume** to continue. Keep the original footage available until decoding finishes.
3. Expand **Review geometry**. Check the dimensions, labels and overlap warnings. Set the camera origin in world metres or choose **Use focus**. The scene extends toward negative Z.
4. Choose **Apply scene** once. This levels and paints the patch, places the objects and changes global sunlight and cloud settings. Undo reverses the edit as a group. Applying again adds another set of instances.
5. Choose **Compare render** at the same origin. Skyfold renders the first frame at three exposure offsets, saves the lowest-error image, reports the score and restores the viewing settings. Apply a preferred adjustment separately with the lighting controls. Save the world as usual.

Keep the generated GLBs with the world. The world references the local asset library. Copying the world folder alone to another machine can leave missing models.

## What the reconstruction measures

The [NVIDIA project](https://research.nvidia.com/labs/rtr/project/sceneanything/), [one-run results](https://research.nvidia.com/labs/rtr/project/sceneanything/all_results/#one-run), [paper](https://arxiv.org/html/2611.25340v1) and [supplement](https://research.nvidia.com/labs/rtr/project/sceneanything/supplementary.pdf) describe a shared observation stage, scale and gravity checks, scene ownership, specialist authoring, evidence-based detail selection and repeated evaluation. The published system uses Lyra 2, dense depth, learned masks, agent programs and Blender. Skyfold implements a narrower workflow.

- **Capture.** Decode an oriented image or select up to nine video frames using actual presentation timestamps. FFmpeg and ffprobe are needed for video. Frames are capped at 960 pixels on the long side. Stills are limited to 48 megapixels. One worker processes one frame at a time. The optional Vision helper exits after each pass.
- **Camera and depth.** Assume a 60° horizontal field of view, a camera 1.6 m above flat ground, zero roll and pitch, and lateral translation. With focal length `f` in pixels and a visible base `v` below the image center, optical depth is `1.6 f / v`. Color and shape matches vote on camera displacement. Inconsistent matches are rejected. Estimates use the median across views. Changing camera height scales the entire reconstruction. Ground slope, rotation, zoom and occlusion can invalidate it.
- **Segmentation.** The analytic path separates connected regions from sky and ground, tracks instance IDs and assigns one of four categories. Apple Vision adds distinct foreground instances. Optional Astra regions carry labels and normalized bounds. A box supplied without pixel support contributes no fabricated mask. ID zero in a saved mask means unknown or background.
- **Authoring.** Six typed Rust stages handle geometry, architecture, vegetation, materials, lighting and physics. They share observations and build one bounded plan. One optional model call provides semantic hints and lighting or roughness estimates. The stages are deterministic routines, not six independent language model agents. They infer solid thickness, distinguish tapered crowns, detect dark floor-connected panels, and use procedural Skyfold trees, boulders and extruded profiles. Panels are solid. Roofs, hidden surfaces and the sun direction are estimates.
- **Native output.** The editor reuses its GLB writer, PBR materials, content-addressed model library, placed-object store, terrain brush grids, history, collision and async LOD simplifier. Repeated geometry with the same finish shares a model. Rectangular solids place their front face at the observed depth. Trunks use a separate collision mesh. A triangulated local free-space map excludes obstacle footprints with 30 cm clearance. The map is a job artifact. Runtime pathfinding does not consume it yet.
- **Validation.** Four fitting passes compare projected front envelopes to tracked mask bounds. The full render comparison uses the estimated pose and lens, crops to the input aspect, tests the current exposure and offsets of ±0.5 EV, and measures mean absolute RGB error. It does not autonomously remodel geometry from render residuals. The comparison uses a training view. It cannot establish novel-view quality.

## ChatGPT and data handling

**ChatGPT** sends the first downsampled keyframe to `gpt-6.3-astra` with high reasoning through the official Codex CLI. Use [Sign in with ChatGPT](https://developers.openai.com/codex/auth/) in the workspace. The CLI runs the browser login and manages the credentials. New logins request keyring storage. Existing CLI-managed ChatGPT sessions can be reused. Skyfold does not parse auth files, store tokens or call private auth endpoints.

Login status and actual inference eligibility are distinct. If the CLI, sign-in, model or allowance is unavailable, the request fails. There is no API key path or model substitution. The request uses read-only, ephemeral execution, a fixed output schema and disabled shell, app, browsing and plugin tools. Model output can only describe regions, roughness and sun elevation. Skyfold rejects unknown properties, unsupported classes and out-of-range parameters. No generated source is executed. This design does not support arbitrary procedural scripts.

Jobs live under `reconstructions/<id>/` in the editor data directory. Inputs, derived frames, masks, author responses, checkpoints, navigation and comparison renders can contain sensitive scene data. The original input path is stored locally. Cancelled attempts may leave partial decode directories. Clearing a job removes the evidence needed for recovery. Generated assets in `assets/reconstruction/` can be shared by several worlds.

## MCP

| Tool | Operation |
| --- | --- |
| `reconstruction_start` | Supply an absolute local `path` and optionally `apple_vision: true`. Returns a job ID. |
| `reconstruction_status` | Omit arguments for recent jobs and supported operations. Pass `job` for stage, progress, evidence, camera track, plan, audit and world revision. |
| `reconstruction_cancel` | Stop the specified running `job` at a checkpoint. |
| `reconstruction_resume` | Resume an interrupted local `job`. ChatGPT jobs require the editor. |
| `reconstruction_apply` | Pass `job`, current `revision` and `origin` as [x, z]. A stale revision, masked edit or invalid footprint is rejected. |
| `reconstruction_compare` | Pass `job`, the same `origin` and optional zero-based `frame`. Returns the camera eye, errors, offsets and best render filename. |

The MCP path cannot opt a job into cloud inference. Use the existing object query, transform, lighting, undo and save tools to edit the result. The Player needs no reconstruction service.

## Reproduce the test

Follow [the build instructions](building.md) first. At public base `98032ce`, the workspace also required the omitted `crates/rigkit` member and build-time code generation. The tested checkout supplied these locally, along with the existing runtime assets and licensed icons. A clean public checkout remains blocked on those upstream inputs.

The following commands use the existing Rust workspace, Python 3.10 or newer and FFmpeg with libx264. The Apple Vision helper is optional and requires macOS 14 or newer and the Apple SDK.

```sh
cargo build --locked --bin world_builder
swiftc -O tools/sceneanything_vision.swift -o target/debug/skyfold-vision
cargo test --locked --bin world_builder -- reconstruction:: mcp::checks::
python3 tools/sceneanything_fixture.py work/reference
python3 tools/sceneanything_smoke.py target/debug/world_builder work/reference work/validation
job=$(python3 -c 'import json; print(json.load(open("work/validation/result.json"))["job"])')
python3 tools/sceneanything_score.py "reconstructions/$job" work/reference/truth.json \
    --screenshot "reconstructions/$job/comparison-000.png"
```

Use fresh output directories. The smoke test starts a separate editor on a temporary loopback port, uses the native stdio bridge, and stops only that process. It checks tool discovery, bad input, cancellation, resume, stale revisions, application, undo, redo, comparison and save/reload. An opt-in test uses ChatGPT allowance and sends the synthetic still. Run it only with the generated fixture.

```sh
SKYFOLD_SYNTHETIC_FIXTURE="$PWD/work/reference" cargo test --locked --bin world_builder \
    chatgpt_image_to_scene -- --ignored --nocapture
```

## Measurements

These results describe a controlled vertical slice on a Mac Studio with an Apple M2 Max and 64 GB unified memory. They do not predict performance on arbitrary footage. The editor ran on Metal at 1280 × 720 with the development profile, application optimization level 1 and debug assertions disabled. Other work, including compilation, ran on the machine.

The source was an 800 × 450 synthetic 25-frame H.264 clip at 12 fps with a 0.84 m lateral camera move and four planar silhouettes. The first-frame render and [per-object scores](scene-reconstruction/score.json) above came from the same local video job. No inference output or editor response was mocked.

| Measurement | Result |
| --- | --- |
| Objects matched at projected box IoU ≥ 0.5 | 4 of 4, correct classes, zero extras |
| Mean projected box IoU over 9 sampled frames | 0.9932 |
| Mean absolute lateral camera error | 0.0020 m |
| Mean absolute object depth error | 0.0185 m |
| Mean absolute object width / height error | 0.0041 / 0.0039 m |
| First frame, normalized RGB error on the comparison thumbnail | 0.1411 at original exposure, 0.1089 at −0.5 EV |
| Best render resampled to input size | 27.98 / 255 RGB error, 16.84 dB PSNR |
| Local image plan / image with Apple Vision | 50 ms / 495 ms |
| Local video plan including the cancelled attempt and resume | 416 ms |
| Separate live ChatGPT still plan | 10.83 s |
| Peak resident size reported for the largest child process | 2.24 GiB |
| Four GLBs / saved world folder contents | 80,084 / 4,750,898 bytes |
| Tree and rock LODs | 880 → 456 and 320 → 192 triangles |
| Navigation patch | 92 triangles, zero overlapping footprints |
| Static editor view, seven roughly 2 s windows after saving | Median 51.6 FPS, range 17.3 to 59.7 |

Timing covers the worker through plan creation. Applying, rendering and saving run separately. RSS is not total unified GPU allocation. The frame-rate sample includes stalls and is not a Player benchmark. All four projected fitting sweeps had the same mean mask-envelope score on this clip. The observed visual improvement came from camera calibration, shape selection and exposure. The source provides no truth for thickness, hidden geometry or surface reflectance.

## Limits observed outside the fixture

On the repository's [wooded walk screenshot](screenshots/05_walk_mode.jpg), the local Apple Vision pipeline produced two rock candidates and missed the trees. In a separate live Astra study with Apple Vision, the plan contained eight trees and three rocks, with six overlapping footprint pairs and only 0.18 mean envelope support. Region hints can suggest plausible objects without establishing a reliable geometric match. Review every proposed edit. A completed job means a plan was produced, not that the scene is accurate.

Open work includes calibrated six-degree-of-freedom tracking, learned dense metric depth, general segmentation, partial occlusions, sloped terrain, complex architecture, articulated objects, broader material recovery, gameplay navigation integration, cross-machine asset packaging and testing on held-out camera paths. Do not use the synthetic accuracy to claim general scene reconstruction or parity with the research system.

## Final verification

The focused Rust run passed 46 tests across reconstruction, model rendering, history and MCP. The opt-in live ChatGPT test passed separately. On a final run without a concurrent compiler, a fresh local video job took 354 ms. The first and last estimated views each scored 0.109 normalized RGB error at −0.5 EV. The last camera moved 0.841 m against 0.84 m ground truth. A separate Apple Vision video job cancelled and resumed successfully. After reloading the saved world the editor reported four objects.

During the final 14-second static interval, the six engine FPS reports were 51.8, 56.0, 58.4, 19.1, 60.0 and 53.7. The median was 54.85 FPS and peak child RSS was 2.23 GiB. The dips rule out a sustained 60 FPS claim. Results apply to this fixture and machine.

The shared Cargo target contains rebuildable dependency artifacts and editor binaries. Keep it separate from source control. The fixture directory, smoke-test captures and saved test worlds are independent of the editor build. Retain any generated models needed by saved worlds.
