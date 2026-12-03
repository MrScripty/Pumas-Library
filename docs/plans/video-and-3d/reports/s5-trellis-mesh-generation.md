# S5 report: image-to-3D through a managed trellis.cpp runtime

Date: 2026-12-01. Branch `feat/mesh-generation`. Decision:
[ADR 0010, 3D through trellis.cpp](../../../adr/0010-video-and-3d-modalities.md#3d-through-trelliscpp).

## Claim

A7: an image-to-3D model generates a GLB from an image through
`POST /v1/model-operations`. The artifact parses as glTF 2.0 with at least
one mesh and nonzero faces, and the result's `vertices` and `faces` match it.
Also observed: streamed progress, cancel by restart, the memory restart
policy, retention by size.

| Property | Value |
| --- | --- |
| Evidence kind | `system` |
| Environment | `required-real`: RTX 5090 Laptop GPU (24 GB, compute capability 12.0), NVIDIA driver 595.84, Linux |
| Mode | `automated`: `scripts/acceptance/mesh_generation_acceptance.py` |
| Status | `satisfied` |

## Setup

- Scratch root `/media/jeremy/OrangeCream/pumas-agent-targets/trellis-s5`,
  isolated with `XDG_CONFIG_HOME`, `PUMAS_REGISTRY_DB_PATH` and `APPDATA`. A
  debug `pumas-rpc` from this branch ran on it.
- Library: the model
  `diffusion/trellis2-slat-flow/ilintar--trellis2-gguf__files_82765ce8a3cf__…`
  (TRELLIS.2 Q8 GGUFs, 9.4 GB, recorded task `image-to-3d`). The script's
  `link` phase hard-linked its ten GGUF files into the scratch library and
  copied `metadata.json` and `README.md`. Real library files were only read.
- Runtime, installed through Pumas (`install` phase): `get_available_versions`
  listed `v0.8.1+cuda` first as "CUDA 13, recommended for this GPU", then
  `+cuda12`, `+vulkan` and `+rocm`, then v0.8.0. `install_version` downloaded
  the publisher-verified `trellis-cuda-linux-x64.tar.gz` (715 MB, GitHub
  SHA-256 digest) and extracted it in 330 s. `switch_version` made it active.
  The proof's extracted binary was not used.
- Input: the proof's `input/goblin.png` (262,708 bytes).
- The run was one `~/.cache/pumas-agents/gpu.sh` session, with
  `PUMAS_TRELLIS_MAX_RSS_BYTES=3000000000` set low enough to exercise the
  memory restart.

## Results

| Check | Observed |
| --- | --- |
| Serve | `serve_model` on a `trellis_cpp`/`trellis_serve` profile loaded in 0.4 s. The process listened, printed its ready line, `/health` answered `ok`, and all ten weight files were present in `q8/`. |
| Discovery | `modalities` `{"input":["image"],"output":["mesh"]}`. `mesh_generation` was available with semantic task `image_to_3d`, PNG/JPEG input, `streaming: true`, and bounds `resolution` 512–1536 in multiples of 512, `seed`, and the image bounds. `license`: `{"declared":"other","model_card_file":"README.md"}`. |
| A7, streamed, seed 42, default resolution (1024) | `completed` after 292.4 s with 76 `progress` events. The stages, in order, were `preprocess` 1/6, `DINOv3 conditioning` 2/6, `sparse-structure flow + decode` 3/6, `shape SLAT flow` 4/7, `FlexiDualGrid shape decode` 5/7, `texture SLAT flow + PBR decode` 6/7, `write` 7/7. Sampler steps were reported as `<stage> sampling` k/12. |
| A7 artifact | `model/gltf-binary`, 12,843,512 bytes. `GET /v1/artifacts/{id}` bytes matched the SHA-256. Result: vertices 264,848, faces 299,452, seed 42. |
| A7 GLB check (script, stdlib) | glTF 2.0; 1 mesh; vertices and faces equal to the result; 137,511 position-welded vertices; **1 connected component**; 0 edges used once; PBR base-color and metallic-roughness textures; WebP images (`EXT_texture_webp`). |
| Memory restart | After the generation the server's resident memory was 3,399,168,000 bytes. That is above the 3,000,000,000 limit, so Pumas restarted it (PID 2312595 → 2324549). The model was available again before the next check. |
| Cancel | A streamed request was dropped after its first `shape SLAT flow` progress event (18 events in). A request sent at once was refused with 503 `capability_unavailable` (the runtime was restarting). The runtime was available again **1.0 s** after the drop, with a new PID (2324549 → 2324919). The artifact count was unchanged (3 → 3): nothing was published. |
| Next request | A finite request at resolution 1024 with no seed succeeded in 242.8 s. Pumas picked seed 1,898,856,942 and reported it. The GLB had 215,059 vertices and 296,792 faces, 1 component, and PBR WebP textures. |
| Retention | A second `pumas-rpc` with `PUMAS_GENERATED_ARTIFACTS_MAX_BYTES=20000000` evicted three earlier meshes at startup with `reason: "size"`. Their ids, bytes and times were listed in `recent_evictions`, and `total_bytes` fell to 11,131,012. |
| GPU | Peak 5,916 MiB in use, with an 856 MiB baseline. Afterwards 856 MiB, with no `trellis-server` left. |
| Disk | 162 GB free after the session (at least 60 GB required). |

Cross-check with the proof's scripts on the surviving artifact:

- `comp_tol.py` (welding by position at tolerances 0, 1e-6 and 1e-5): 1
  component, share 1.0.
- trimesh's `validate_glb.py` counts 693 face-adjacency groups (largest share
  0.994) and reports the mesh as not watertight.

The proof's own server outputs give the same split: `comp_tol` finds 1
component while trimesh finds 3,822 groups. The face-adjacency metric splits
at edges shared by more than two faces, so "one component, no open
boundary" holds by position welding, not as a watertight manifold.

## Unit and contract evidence

- `pumas-library`: 2210 passed. This includes the distribution tests (asset
  listing and order, the macOS and arm refusal, the recommended build per GPU,
  the CUDA major version from the files, the driver refusal, the weight
  directory search) and the provider registry tests.
- `pumas-app-manager`: 382 passed, including the extraction of a trellis.cpp
  archive with library links and asset selection by tag.
- `pumas-rpc`: 534 passed (bin) and 30 passed (integration). These cover the
  GLB inspection on synthetic GLBs, the stage-line parser, the multipart
  form, the adapter's option mapping and refusals, the stub-runtime answers
  (OK, 500 with reason, 400, wrong media type, size limit), the log tail, the
  restart policy and the one-generation admission.
- `cargo clippy -p pumas-library -p pumas-app-manager -p pumas-rpc --tests
  -- -D warnings`, `cargo fmt --check` and `cargo check --workspace --tests`
  are clean.
- Desktop contract regenerated with `pnpm --dir electron
  generate:desktop-contract`. The change is additive: `RuntimeProviderId`
  gains `trellis_cpp` and `RuntimeProviderMode` gains `trellis_serve`.

## Findings

- **Library owner (report, not fixed here).** After the trellis download
  completed, reclassification moved the model from `diffusion/trellis/` to
  `diffusion/trellis2-slat-flow/` and left the empty `diffusion/trellis/`
  directory behind. The completed download record also shows
  `libraryModelId: null`. The adapter therefore resolves the weights from the
  model id at every launch.
- **Acceptance harness.** Running `generate:desktop-contract` rebuilds
  `rust/target/debug/pumas-rpc` without the inference features (`cargo run
  --no-default-features --features export-contract`). Rebuild with `cargo
  build -p pumas-rpc` before a live run.
- **Platforms.** The process owner qualifies binary runtime profiles other
  than Torch and ONNX on Linux only, so trellis.cpp serving is Linux-only for
  now. Windows builds install, but launching them is refused with that
  reason. Only Linux was observed. Superseded on 2026-12-02 by
  [S5b](s5b-trellis-windows.md): trellis.cpp is qualified on Windows.
