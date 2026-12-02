# S2 live evidence: video understanding on llama.cpp

Date: 2026-12-01. Host: RTX 5090 Laptop GPU (24 GB), Linux, FFmpeg 6.1.1 in
`/usr/bin`. Runtime: llama.cpp b12099 (CUDA 12). Model:
`Qwen/Qwen3-VL-2B-Instruct-GGUF` Q8_0 with its Q8_0 projector, acquired
through Pumas RPC into the library.

## Direct runtime observation (design check)

`llama-server` with the model and projector, without Pumas:

- `/props` `modalities` is `{"vision": true, "video": true, "audio": false}`;
  `/v1/models` `architecture.input_modalities` is `["text","image","video"]`.
- A chat request with the part
  `{"type":"input_video","input_video":{"data":"<base64 mp4>"}}` answered
  "The moving square is red and it moves from left to right."
- With `ffmpeg` and `ffprobe` absent from the server's `PATH`, `/props` and
  `/v1/models` still report video, and the same request fails with HTTP 400
  "Failed to load image or audio file" (the log names the missing ffprobe).
  The runtime does not report this, so Pumas does (S2).
- `/props` does not report the video sampling rate, so Pumas advertises no
  `video_fps` bound; llama.cpp samples at its `--video-fps` (default 4).

## Through Pumas

`scripts/acceptance/video_llama_cpp_acceptance.py`, under
`~/.cache/pumas-agents/gpu.sh`. It ran a debug `pumas-rpc` built from
`880fadfb` on an isolated launcher root. That root held hard links of the
library's GGUF files and a dedicated GPU llama.cpp profile.

```text
{"phase": "with-ffmpeg:discovery", "modalities": {"input": ["text", "image", "video"], "output": ["text"]}, "chat_input_modalities": ["text", "image", "video"], "chat_availability": {"state": "available"}}
{"phase": "with-ffmpeg:answer", "status": 200, "body": {"contract_version": 1, "request_id": "video-acceptance", "result": {"kind": "text", "text": "The moving square is red and it moves from left to right.", "finish_reason": "stop"}}}
{"phase": "with-ffmpeg:mismatched_container", "status": 400, "body": {..., "error": {"code": "invalid_request", "outcome": "not_admitted", "message": "input.messages[0].content[1] is not a webm clip: its bytes do not start with that container's signature"}}}
{"phase": "without-ffmpeg:discovery", "modalities": {"input": ["text", "image", "video"], "output": ["text"], "unavailable": [{"modality": "video", "reason": "video input needs ffmpeg and ffprobe on the PATH of the runtime; install FFmpeg on this host"}]}, "chat_input_modalities": ["text", "image"], "chat_availability": {"state": "available"}}
{"phase": "without-ffmpeg:answer", "status": 503, "body": {..., "error": {"code": "capability_unavailable", "outcome": "not_admitted", "message": "model \"video-vl\" cannot take video input now: video input needs ffmpeg and ffprobe on the PATH of the runtime; install FFmpeg on this host"}}}
{"phase": "accepted"}
```

The test clip is 3 s, 320x240, 12 fps: a 60 px red square on white, moving from
x=10 to x=250. A frame check confirmed the motion (red columns 22–81 at 0.1 s,
130–189 at 1.5 s, 236–295 at 2.8 s).
