# S4b live evidence: LTX-2.3 video generation through Pumas

Date: 2026-12-01. Host: RTX 5090 Laptop GPU (24 GB), 62 GB RAM, host FFmpeg
6.1.1 (libx264).

**Model:** `OzzyGT/LTX-2.3-Distilled-1.1-sdnq-dynamic-int4` at revision
`9f49736`, acquired through Pumas (28 GB).
- Its repository tags it `text-to-audio`. The library filed it under `audio/`
  even though the download requested `video`; this is a library classification
  issue, reported to the library owner.
- The scratch root records it as `video` through `set_model_category`.

**Runtime:** Torch v2.15.0 (torch 2.15.0+cu134, diffusers 0.43.0). It was
installed through Pumas's own preview, install and probe RPCs on an isolated
root (`scripts/acceptance/torch_runtime_install.py`), with the resolver from
this branch, which adds `sdnq` 0.3.0 and `av` 19.0.2 to the image package set.

## What the generic adapter read from the package

- **Pipeline:** `model_index.json` declares `LTX2Pipeline`. Its components come
  from diffusers, transformers, and diffusers' own `ltx2` pipeline package
  (`connectors`, `vocoder`).
- **Quantization:** the `transformer` and `text_encoder` configs declare
  `quant_method: sdnq`. The adapter imported `sdnq` before loading, so both
  loaded quantized.
- **Image-to-video:** `LTX2ImageToVideoPipeline` is the one installed pipeline
  with the same component types whose call takes `image`. It is built from the
  loaded components, so the slot declares image input.
- **Bounds** (from the components): width and height in multiples of 32;
  frames `1 + 8k`.
- **Sampling:** the distilled model's sampling is not declared, so the
  request supplied `steps: 8`, `guidance: 1.0`.

## Results

`scripts/acceptance/video_generation_acceptance.py ROOT PKG torch-versions v2.15.0 768 512 121 24 8 1.0`
ran under `~/.cache/pumas-agents/gpu.sh`:

```text
discovery: video_generation available; input_modalities [text, image]; width/height multiple_of 32; frames multiple_of 8 offset 1; steps; guidance
generated: 768x512, 121 frames, 24 fps, video/mp4, 1,191,698 bytes, 172.1 s (first run 225.9 s including load)
ffprobe: h264 768x512, 121 frames
image_conditioned: 768x512, 121 frames, 143.9 s
ffprobe_i2v: h264 768x512, 121 frames
streamed: started, 8 progress events, completed with the artifact
cancelled: dropped after the first progress event; artifacts before 6, after 6
busy_after_cancel: the device stayed busy for under 10 s while the worker reached its next step
after_cancel: the next request succeeded
accepted
```

**Observed:**
- Seed 11 produced byte-identical clips on two runs (SHA-256 `16d0a051…`).
- A mid-clip frame of the text-to-video result shows a small bird on a river
  among branches, for the prompt "A kingfisher diving into a quiet river,
  cinematic".
- In the image-conditioned clip, frame 0 is the conditioning image (a red
  square on white). By 4 s the red shape has moved right, as the prompt "The
  red ball rolls slowly to the right" asks. The synthetic image is minimal,
  and the clip has visible artifacts.
- Peak use: VRAM about 18.8 GB during denoising with model CPU offload; host
  RAM about 37 GB in use.

**First-run findings, fixed in `fdcb6067`:**
- The adapter refused components from diffusers' own pipeline packages
  (`["ltx2", …]`). It now accepts them as installed diffusers code.
- `LTX2ImageToVideoPipeline` imports PyAV at call time. Before `av` was added
  to the runtime's package set, this failed with an opaque `backend_failure`;
  a missing call-time package is now reported as `package_unavailable` with
  its name.
- The first acceptance run retried only after a fixed 15 s wait and failed on
  `runtime_busy`. The busy refusal was correct: the cancelled worker still
  held the device. The script now retries until it is released.
