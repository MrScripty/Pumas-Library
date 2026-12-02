# S4 live evidence: video generation through Pumas

Date: 2026-12-01. Host: RTX 5090 Laptop GPU (24 GB), Linux, host FFmpeg 6.1.1
(libx264). Torch runtime v2.15.0 (torch 2.15.0+cu134, diffusers 0.43.0,
transformers 5.22.2), as installed by Pumas.

## What ran

`scripts/acceptance/video_generation_acceptance.py`, run under
`~/.cache/pumas-agents/gpu.sh`:

- A debug `pumas-rpc` built from `feat/video-generation`.
- An isolated launcher root holding hard links of the library package and a
  managed GPU Torch profile.
- Model: `pruna-test/wan-t2v-tiny-random`, acquired through Pumas. It is a
  `WanPipeline` package with random weights, about 340 MB.

This proves the system path: the generic adapter, NDJSON progress, ffmpeg
encoding, staging, publication, the artifact routes and cancellation. It says
nothing about clip quality.

The in-place import of the package filed it as `diffusion` (text-to-image),
because its directory import ignores the pipeline class. The script records
`video` through `set_model_category`, which is the person's-choice path. A
library download with the repository's `text-to-video` tag (Wan2.2) is filed
as `video` without that step. This is noted for the library owner.

```text
{"phase": "discovery", ..., "descriptor": {"capability": "video_generation", "semantic_task": "text_to_video", "input_modalities": ["text"], "streaming": true, "availability": {"state": "available"}, "option_bounds": [{"option": "width", "minimum": 16.0, "multiple_of": 16.0, ...}, {"option": "height", ..., "multiple_of": 16.0}, {"option": "frames", "minimum": 1.0, ..., "multiple_of": 4.0, "offset": 1.0}, {"option": "fps", ...}, {"option": "seed", ...}, {"option": "input_characters", "minimum": 1.0, "maximum": 4000.0}]}}
{"phase": "generated", "status": 200, "body": {..., "result": {"kind": "video", "artifact": {"id": "994376d8eed9432da4edb059b75a138e", "media_type": "video/mp4", "bytes": 142203, "sha256": "da2928…9e2e"}, "width": 256, "height": 256, "frames": 17, "fps": 8, "seed": 11}}, "seconds": 4.0}
{"phase": "ffprobe", "codec_name": "h264", "width": 256, "height": 256, "nb_read_frames": "17"}
{"phase": "streamed", "names": ["completed", "progress", "started"], "progress_events": 50, "terminal": ["completed", {"kind": "completed", ..., "result": {"kind": "video", ...}}]}
{"phase": "cancelled", "events": ["started", "progress"], "artifacts_before": 2, "artifacts_after": 2}
{"phase": "after_cancel", "status": 200}
{"phase": "accepted"}
```

The descriptor's bounds come from the loaded pipeline: VAE scale 8 × patch 2
gives the dimension multiple of 16, and the VAE temporal scale gives the frame
rule `1 + 4k`. The artifact bytes matched the digest the result reported.
`GET /v1/artifacts/{id}` returned them. `DELETE` returned 204, and the next
read returned 404.

## Pending

- The real Wan2.2-TI2V-5B (34 GB) download through Pumas is paused at
  0.9 GB. It ran at about 0.7 MB/s here, and it held the library lock. Run A4
  and A6 again on it when it can be acquired:

  ```bash
  video_generation_acceptance.py ROOT PACKAGE torch-versions v2.15.0 1280 704 121 24
  ```

- A5 needs a package that declares an image-to-video pipeline. Wan2.2-TI2V-5B
  declares `WanPipeline`, which takes no image.
