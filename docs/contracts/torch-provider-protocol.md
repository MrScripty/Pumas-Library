# Torch provider protocol

Private protocol between the Pumas gateway and the Torch provider process.
Not a public API: external clients must use the public
[image contract](image-generation.md). This document is the only definition
of the provider side of the seam.

## Purpose

Carry one bounded image request from the gateway to a ready Torch slot and
return one PNG result, without duplicating the public contract inside the
provider process.

## Producers and consumers

- Request producer: Rust `TorchClient` in `pumas-app-manager`; request consumer:
  the Torch sidecar (`torch-server/`).
- Handshake, private result, and provider-failure producer: the Torch sidecar;
  consumer: `TorchClient` and the Pumas `/v1` gateway.
- Public response/error producer: the Pumas gateway; consumer: the external
  application. The gateway owns public validation, adaptation, safe error
  projection, generation transport policy, and disconnect propagation.

## Protocol version

Current protocol: `3`.

## Handshake

`GET /health` returns:

```json
{"status": "ok", "protocol": 3, "capabilities": ["image_generation", "audio_transcription", "speech_generation", "video_generation"]}
```

- `status`: `"ok"` when the process is alive.
- `protocol`: exact-match integer. The gateway refuses a sidecar whose
  protocol differs from the qualified recipe.
- `capabilities`: additive list of provider abilities. Unknown entries are
  ignored by the gateway; absence of an entry only withholds that ability.

## Authentication

Every route except `GET /health` requires the header
`x-pumas-torch-token: <token>` (a bearer `Authorization` header is also
accepted). The Pumas launcher generates the token once per backend process,
never persists it, and passes it to the sidecar only through
`PUMAS_TORCH_API_TOKEN` in the environment, never argv. Every sidecar launched
by that backend process shares it, so a sidecar left running by an earlier
backend refuses the new one. A missing or wrong token is refused with
`401` and `detail: {"code": "unauthorized", "message": ...}`.
`TorchClient::for_owned_sidecar` sends the token on every request and is used
only for an endpoint proven to be a running sidecar this backend launched
(a current owned-process observation of a running Torch profile at that
endpoint whose child owns the listener).
`TorchClient::new`, used for any other server, including a caller-named
`connection_url`, never sends it. Neither client follows redirects, and both
bypass proxies for loopback servers.

The launcher also sets `PUMAS_TORCH_MODEL_ROOTS` (the library root plus the
directory of each external-reference model known at launch; load paths
outside them are refused, and a model imported by external reference after
launch needs a Torch restart), `PUMAS_TORCH_PARENT_PID` (the sidecar exits
once that process is gone) and `PUMAS_TORCH_OUTPUT_ROOT` (the directory under
which Pumas creates staging directories for generated files; video generation
is refused with `output_unavailable` while it is unset).

## Capability semantics

- `image_generation` advertises that the provider process can execute image
  work. The gateway publishes the public `image_generation` model capability
  only when a Torch slot for that model is ready; the provider advertisement
  alone never makes a model selectable.
- `audio_transcription` and `speech_generation` advertise the private speech
  endpoints below. The gateway offers the public `audio_transcription`
  capability only for a ready `speech-recognition` slot and
  `speech_generation` only for a ready `speech-synthesis` slot.
- `video_generation` advertises the private video endpoint below. The sidecar
  reports it when the `diffusers` package is installed in its runtime. Encoding
  also needs the host `ffmpeg`, which is checked per request
  (`encoder_unavailable`), not at the handshake.
- `text_generation` advertises text generation with chat templates, streaming
  and the checked parameters of the
  [text routes](../../torch-server/README.md#text-generation). The sidecar
  reports it when `transformers` and `jinja2` are installed in its runtime. A
  ready text slot carries additive `text_generation` facts read from the model:
  `chat`, `template_variables` and `context_length` (null when the model's
  config names none).
- Capabilities are additive: adding a new capability must not change the
  meaning of existing fields, and clients must not treat an unrecognized
  capability as an error.

## Private generation endpoint

`POST /api/images/generate` accepts:

```json
{
  "model_id": "<provider slot identity>",
  "prompt": "A watercolor kingfisher beside a quiet stream",
  "width": 1024,
  "height": 1024,
  "seed": 12345,
  "image": {"encoding": "png", "data_base64": "..."},
  "mask": {"encoding": "png", "data_base64": "..."},
  "strength": 0.8
}
```

`model_id`, a nonblank `prompt`, `width`, and `height` are required;
`width` and `height` are positive integers with no defaults. `seed` is an
optional integer from 0 through 4,294,967,295; when omitted, the provider
selects a random 32-bit seed and reports it. `image`, `mask` and `strength`
are optional and described under [Image edits](#image-edits); a request without
them runs the same pipeline call as before they existed. Unknown fields are
rejected.
The provider performs no public-shape adaptation: no `n`,
`response_format`, or `size` handling exists here.

A successful result is:

```json
{
  "png_base64": "<base64-encoded PNG>",
  "seed": 12345,
  "steps": 50,
  "guidance": 7.5,
  "memory_policy": "model_cpu_offload",
  "duration_seconds": 12.3
}
```

The model is any Diffusers package loaded with `model_type`
`diffusers-image`: the adapter is generic and reads the package's own
declarations (its pipeline and component classes in `model_index.json`, and
each component's `quantization_config`), as the video adapter does. A
package whose pipeline needs an input image generates from text through the
text-to-image pipeline diffusers maps it to, when there is one. A package of single-file
transformers loads over the base pipeline passed as `pipeline_path`, from
what each file's safetensors header declares (`quantization_config.method`,
`model_class`, `config._class_name`). The backend decides which precision the
device runs and which each checkpoint holds (`nunchaku.utils`); a device with
no matching checkpoint refuses naming both, and a non-NVIDIA device refuses
because SVDQ kernels run only on NVIDIA CUDA GPUs. Weights load in bfloat16
where the device computes it natively, else float16. `steps` and `guidance` are the pipeline call's own
defaults (`guidance` is 0.0 for a pipeline that takes no guidance scale).
`memory_policy` is `model_cpu_offload` on a GPU and `cpu` on the CPU.

Dimensions are rounded up to the pipeline's declared multiple for
generation and the result is center-cropped to the request. An adapter that
declares a supported maximum refuses a larger request with
`dimensions_exceed_limit`, whose detail also carries `max_pixels`, and one
that declares a per-pixel memory estimate refuses a request beyond the
budget derived from free GPU memory with `out_of_memory`; the generic
adapter declares neither.

The PNG must match the requested dimensions. Its size is bounded by what a
picture of those dimensions can need: four bytes a pixel, 1/64 of that for the
container, and 64 KiB for metadata. The sidecar and the gateway derive the same
bound, so neither refuses a picture of the requested size for its bytes. A typed
operation's answer has a bound of its own, the `max_response_bytes` that the
model's descriptor states.
`steps`, `guidance`, and `memory_policy` are adapter-reported values the
gateway relays into public metadata unchanged. These six canonical fields are
required. Unknown additive private result fields are accepted within the
whole-response bound (the PNG bound as base64, and 64 KiB), but the gateway
never projects them publicly.

### Image edits

`image` is the picture to change (`png` or `jpeg`), `mask` an image of the same
size that says where it may change (white changes, black is kept), and
`strength` how far (0 to 1; omitted, the pipeline's own default applies).
`mask` and `strength` need an `image`.

At load the sidecar works out which pipeline runs each kind of request. It uses
no model list, only the pipelines' own call parameters and the counterparts
that Diffusers' `AutoPipelineForText2Image`, `AutoPipelineForImage2Image` and
`AutoPipelineForInpainting` mappings give the declared class:

| Request | Pipeline |
| --- | --- |
| Text | The declared one. If it needs an image (its call takes `strength`, gives `image` no default, or is its own image-to-image counterpart without being its own text-to-image one), its text-to-image counterpart |
| Image | Its image-to-image counterpart, else the declared one when its call takes `image` |
| Image and mask | Its inpainting counterpart, or the declared one when its call takes `mask_image` |

- A package that declares an inpainting pipeline serves masked edits only: its
  weights may be made for inpainting.
- A pipeline whose call takes `layers` is refused at load: it returns several
  pictures, not one.
- A pipeline with a `controlnet`, or a `control_image` parameter, gets no edits:
  its image steers the layout and is not one to change.
- A counterpart is built from the loaded components and holds the same objects,
  so it copies no weights. If its constructor changes the scheduler's
  configuration, it gets a scheduler of its own and the loaded one is restored,
  so text generation is unaffected. One that would hold other objects, needs further
  parameters or cannot use model CPU offload is left out, with a warning in the
  runtime log. The pipeline about to run installs its offload hooks when another
  one ran last.

A ready image slot reports the outcome as an additive `image_generation`
object. The gateway builds the public descriptor from it, and treats a slot
without it (an older sidecar) as text only:

```json
"image_generation": {
  "accepts_text": true,
  "image": {"accepts_strength": true, "default_strength": 0.6},
  "mask": {"accepts_strength": true, "default_strength": 1.0}
}
```

`image` and `mask` are absent for edits the package does not serve.

The sidecar fits an edit's images itself, because Diffusers' pipelines differ:
some stretch the source and some ignore the requested size. Source and mask are
cropped alike around the centre to the output's shape and scaled to it; the
source is resampled smoothly, and the mask takes the pixel nearest to each
output pixel's middle, cut at 50% brightness (128 of 255). That is the same
reading the gateway checks before admission. Diffusers' own mask processors cut
at the same level, so nothing is lost by cutting earlier. When the pipeline
generates at a rounded-up size, the edges of both are repeated into the margin
that is cropped off the result. A pipeline that takes the image as a reference
(neither `strength` nor `mask_image` in its call) gets it whole. An edit's
output has at most as many pixels as Pillow decodes
(`Image.MAX_IMAGE_PIXELS`).

## Speech slots

`/api/load` with `model_type` `speech-recognition` or `speech-synthesis` loads
a speech package for that task; `speech` lets the sidecar take the one task
the package's architecture implements. The package's `config.json`
`model_type` must be in the installed Transformers' speech-to-text or CTC
mapping (recognition) or its text-to-waveform mapping (synthesis); otherwise,
or when the runtime lacks a package the architecture needs, the load is
refused (`model_rejected`) with the reason. The slot's `model_type` reports
the task it was loaded for.

Every install brings librosa, torchaudio and mistral-common for those
architectures. torchaudio comes from the same official index as Torch and is
never newer than it. Where one of the last two has no wheel, or cannot be
installed with the rest, only that package is left out and the installation
records why; the probe reports them as `torchaudio_backend` and
`mistral_backend`. The refusal for a missing package repeats that reason,
and advises a reinstall only for a package Pumas asks for that the installation
does not record as left out.

mistral-common changes no text model: the text loaders have Transformers read
the tokenizer itself, although it would hand a package with a `tekken.json` to
mistral-common once that is installed.

How a recognition model takes a recording is read from its processor's own
signature, never from a list of models. A processor with Transformers'
`apply_transcription_request` is called through it, since it writes the
model's prompt. Any other is called directly, with the recording under the
name the call declares; when that call requires text, the text is the model's
own chat template around the recording and an instruction to transcribe. A
processor that requires anything else, takes no recording, or works at another
rate than 16 kHz is refused at load, before its weights are read, and the
reason names what is missing. So is a model whose `generate` takes the language
under a name Pumas has no value for, such as `tgt_lang`. Weights must be safetensors; models load from
local files only with `trust_remote_code=False`.

## Private transcription endpoint

`POST /api/audio/transcriptions` accepts:

```json
{
  "model_id": "<provider slot identity>",
  "audio": {
    "encoding": "pcm_s16le",
    "sample_rate_hz": 16000,
    "channels": 1,
    "sample_count": 16000,
    "data_base64": "<little-endian PCM>"
  },
  "language": "en"
}
```

`audio` is the model-operations audio input without `kind`: PCM16LE or
finite float32 PCM in [-1, 1], 8–192 kHz, one or two channels and at most 30
seconds. The sidecar downmixes and resamples it to 16 kHz mono. `language` is
one of `en de fr it es pt el nl pl vi zh ar ja ko` and defaults to `en`; it
reaches the model's processor when it declares `language` or
`source_language`, else `generate` when that declares `language`. A model whose
`generation_config` says it is not multilingual is told no language and refuses
any but `en` with `invalid_request`. Unknown fields are rejected. The slot must be a
`speech-recognition` slot.

A successful result is `{"text": "...", "finish_reason": "stop" | "length"}`.
`length` means generation reached the adapter's bound: 512 tokens, or fewer
when the model's decoder declares fewer positions (less 32 for its prompt).
CTC models decode in one pass and report `stop`. Refusals use the codes
below; `invalid_request` carries a reason naming the field, or the language
when the model refuses the recording with it. `package_unavailable` (503) means
the processor did not take the recording, so no inference ran, or that the
runtime lacks a package; `model_failure` (502) means the model failed on it
afterwards. Both messages name the class and
the kind of error, and the library's own text stays in the runtime log.

## Private speech endpoint

`POST /api/audio/speech` accepts `{"model_id": "...", "text": "...",
"speaker_id": null}`. The slot must be a `speech-synthesis` slot.
`speaker_id` is a speaker the package declares in a speaker map; Pumas
resolves the caller's voice name to it, and the sidecar passes it to a model
whose forward pass takes `speaker_id` (a model without one refuses it with
`invalid_request`). A `voice` name is refused: voices reach Torch only as
declared speaker ids. A model that fails on the text is answered as for a
transcription: `invalid_request` when it refuses the value sent with a
`speaker_id`, `package_unavailable` (503) when a package is missing, else
`model_failure` (502), without the library's own text. The
result is the audio primitive as float PCM at the model's own rate:
`{"encoding": "pcm_f32le", "sample_rate_hz", "channels", "sample_count",
"data_base64"}`, samples clipped to [-1, 1], at most 24 MiB of samples so the
typed response fits its 32 MiB bound.

## Private video generation endpoint

### Loading a video model

`POST /api/load` accepts `model_type: "diffusers-video"` with `model_path` set
to the Diffusers package directory (the one holding `model_index.json`).
`pipeline_path`, `vae_path` and `declarations` are refused with it. The
adapter is generic and reads the package's own declarations; nothing from the
model repository is executed:

- `_class_name` must name a class the installed `diffusers` exports that is a
  `DiffusionPipeline` subclass whose `__call__` takes `num_frames`.
- Every list-valued entry is a component `[library, class]` with `library`
  `diffusers` or `transformers` and a class that library exports, or
  `[null, null]` for an absent optional component. Other entries are pipeline
  configuration values and must be JSON scalars (for example Wan's
  `boundary_ratio` and `expand_timesteps`).
- Each component directory must exist and, when it carries weights, provide
  `.safetensors` weights. Loading passes `local_files_only=True`,
  `use_safetensors=True`, `trust_remote_code=False` and bfloat16, then enables
  model CPU offload on the slot's device and VAE tiling when the VAE has it.
  A CPU device is refused.
- **Declared quantization.** A component whose `config.json` carries a
  `quantization_config` names its `quant_method`. Before loading, the adapter
  imports that method's backend module from one table: `sdnq` → `sdnq`,
  `bitsandbytes` → `bitsandbytes`, `torchao` → `torchao`, `quanto` →
  `optimum.quanto`, `modelopt` → `modelopt`, `auto-round` → `auto_round`,
  `bfl` → `accelerate` (the methods diffusers implements). `gguf` (GGUF
  components are not supported) and `nunchaku_lite` (diffusers downloads and
  runs its kernels from the Hub) are not in the table. After the import, the
  library that loads the component (`diffusers` or `transformers`) must
  recognize the method in its quantizer registry (bitsandbytes by its
  `_4bit`/`_8bit` key); transformers otherwise skips an unknown
  `quantization_config` and loads the weights unquantized. Importing `sdnq`
  is what registers SDNQ with transformers, so diffusers'
  `DIFFUSERS_SDNQ_TRANSFORMERS` switch is not set. A method outside the table,
  a backend that is not installed or fails to import, a library that does not
  recognize the method, or a `quantization_config` without a `quant_method`
  refuses the load naming the method and module, for example "This package
  declares sdnq quantization; the Torch runtime lacks the sdnq package —
  reinstall or repair it".
- **Image-to-video sibling.** When the declared class's call takes no
  `image`, the adapter looks through the classes the installed `diffusers`
  exports for `DiffusionPipeline` subclasses whose `__init__` declares the
  same components with the same types and whose call takes `image` and
  `num_frames` (for `LTX2Pipeline`, `LTX2ImageToVideoPipeline`). Exactly one
  match is constructed from the loaded pipeline's `components`, sharing every
  module and reading nothing from disk, and arms model CPU offload once at
  load; a match that cannot be constructed, does not share a module, cannot
  be driven or cannot offload is dropped with a warning. `from_pipe` is not
  used: it ends with a dtype cast (float32 by default) that diffusers refuses
  for quantized models. No match, or several (ambiguous; logged, none
  chosen), leaves the slot without image input. Requests with an image run
  the sibling; text-only requests run the declared class. The pipeline about
  to run re-arms its own offload hooks when the other one ran last.

A refusal is `400 model_rejected` naming the failed declaration.

A ready video slot's entry in `/api/slots`, `/api/status` and the load result
carries an additive `generation` object; other slots are unchanged:

```json
"generation": {
  "dimension_multiple": 32,
  "frame_multiple": 4,
  "accepts_image": false,
  "default_fps": 24,
  "default_frames": 121,
  "default_width": 1280,
  "default_height": 704,
  "memory_policy": "model_cpu_offload"
}
```

- `dimension_multiple`: the pipeline's VAE spatial compression factor
  (`vae_scale_factor_spatial` or `vae_spatial_compression_ratio`) times the
  transformer `config.patch_size` (its height element for a `(t, h, w)` or
  `(h, w)` tuple). `width` and `height` must be multiples of it.
- `frame_multiple`: the VAE temporal compression factor
  (`vae_scale_factor_temporal` or `vae_temporal_compression_ratio`);
  `(frames - 1) % frame_multiple` must be `0`.
- `accepts_image`: the declared pipeline's call takes `image`, or its
  image-to-video sibling was built (see above).
- `default_fps`: the default of a `frame_rate` or `fps` call parameter, else
  `null`. A model without one requires `fps` in every request.
- `default_frames`, `default_width`, `default_height`: integer call defaults
  of `num_frames`, `width` and `height`, else `null`.

A fact that cannot be derived refuses the load; none is guessed. Steps and
guidance default to the pipeline's own call defaults; a request may set them
(below).

### Request

`POST /api/videos/generate` accepts a closed, strictly typed object:

```json
{
  "model_id": "<provider slot identity>",
  "prompt": "A red fox running through snow",
  "image": {"encoding": "png", "data_base64": "<canonical base64>"},
  "width": 1280,
  "height": 704,
  "frames": 121,
  "fps": 24,
  "seed": 12345,
  "steps": 8,
  "guidance": 1.0,
  "output_dir": "<absolute staging directory>"
}
```

`model_id`, a nonblank `prompt` of at most 4000 characters, positive integer
`width`, `height` and `frames`, and `output_dir` are required. `image` is
optional (`encoding` `png` or `jpeg`, canonical base64 of at most 32 MiB of
text, decoded as the declared format within Pillow's decompression-bomb pixel
bound) and only for a slot whose `accepts_image` is true. `fps` is an optional
positive integer; when omitted the model's `default_fps` is used. The frame
rate is passed to the pipeline's frame-rate parameter when it declares one.
`seed` is optional, 0 through 4,294,967,295; when omitted a random 32-bit seed
is chosen and reported. `steps` (integer, 1 through 4,294,967,295) and
`guidance` (finite number, at least 0) are optional and additive; omitted,
the pipeline's own call defaults apply. They are passed as
`num_inference_steps` and `guidance_scale`, and only to a pipeline whose call
takes that parameter; otherwise the request is `invalid_request` naming the
option. Progress `total_steps` is the pipeline's step count, which follows
the requested `steps`. Unknown fields are rejected.

`output_dir` must be an absolute path whose resolved location (symlinks
followed) is a directory strictly inside the resolved `PUMAS_TORCH_OUTPUT_ROOT`
(component-wise, not a string prefix), and it must exist and be empty.
Traversal, symlink escape, the root itself, and a missing or non-empty
directory are `invalid_request`.

### Refusals before generation

These are ordinary HTTP errors with `detail: {code, message}`, and no stream
starts:

| Code | Status | Meaning |
| --- | --- | --- |
| `invalid_request` | 400 | `output_dir`, `image`, dimensions not multiples of `dimension_multiple` (or odd), `frames` not `frame_multiple`k+1, an image for a model that takes none, no `fps` for a model that declares none, or `steps`/`guidance` for a pipeline whose call lacks that parameter; the message names the rule and value |
| `output_unavailable` | 503 | `PUMAS_TORCH_OUTPUT_ROOT` is unset or not a directory |
| `encoder_unavailable` | 503 | The host `ffmpeg` is not on `PATH`, does not list its encoders, or has neither `libx264` nor `libvpx-vp9`; the message names what is missing |
| `model_unavailable` | 503 | No ready slot for `model_id` |
| `unsupported_model` | 400 | The slot is not a `diffusers-video` slot |
| `runtime_busy` | 409 | The slot's device is running another operation |

### Streamed result

An admitted request answers `200` with `Content-Type: application/x-ndjson`,
one JSON object per line. Each denoising step sends:

```json
{"event":"progress","phase":"denoising","step":1,"total_steps":50}
```

`step` counts from 1; `total_steps` is the pipeline's step count. Exactly one
terminal line follows, either:

```json
{"event":"result","file":"video.mp4","media_type":"video/mp4","width":1280,"height":704,"frames":121,"fps":24,"seed":12345,"duration_seconds":312.4,"memory_policy":"model_cpu_offload"}
```

or `{"event":"error","code":...,"message":...}` with `code` one of
`cancelled`, `out_of_memory`, `invalid_backend_response` (the pipeline
returned frames of another shape) or `backend_failure`. The stream ends after
the terminal line.

`file` is the name written inside `output_dir`: `video.mp4` (H.264, yuv420p,
`+faststart`) when the host `ffmpeg` lists `libx264`, otherwise `video.webm`
(VP9, yuv420p). The sidecar pipes raw RGB frames to the host `ffmpeg`, which
writes a hidden temporary name in `output_dir`; it is renamed on success, so
`file` exists only when complete. The clip has no audio track. Pumas verifies
and publishes the file; the sidecar computes no digest.

### Video lifetime and cancellation

The rules of [generation lifetime](generation-lifetime.md) apply. A
disconnect, or the stream closing before its terminal line, requests
cancellation; the worker stops at its next denoising step (or between encoded
frames). The device lease is held by the operation, not by the response: it is
released only after the worker thread has finished, and before the terminal
line is sent, so a request sent on receiving `result` does not find the device
busy. A cancelled or failed operation leaves no file in `output_dir`
(a temporary or late file is removed).

## Provider error outcomes

The provider reports failures as `detail: {"code": ..., "message": ...}`,
with additive typed facts where noted, on the image route and on the `/api`
control and `/v1` text routes alike. The text routes add the same code and
message as OpenAI's `error` object. The codes are stable and the gateway maps
them to public errors; tracebacks, library error text and filesystem paths are
never forwarded:

| Provider outcome | Meaning |
| --- | --- |
| `model_unavailable` | No ready slot for `model_id`; load it in Pumas first |
| `unsupported_model` | Slot exists but does not support image generation |
| `runtime_busy` | One operation per device; excess work rejected. Text generation waits for its turn instead |
| `context_length_exceeded` | The prompt and `max_tokens` do not fit the text model's context; the message names the lengths |
| `dimensions_exceed_limit` | Above the adapter's maximum, refused at admission; `max_pixels` names the limit (public 400 with the same code) |
| `out_of_memory` | Insufficient GPU memory, at admission (budget from free memory) or during generation |
| `cancelled` | Gateway disconnect; work stopped at a checkpoint |
| `backend_failure` | Adapter or pipeline failure |
| `invalid_backend_response` | Adapter returned an unusable image or video frames. For an image, `made_width` and `made_height` tell the size it made instead, or `png_bytes` and `max_png_bytes` that it holds too many bytes |
| `invalid_request` | A request field breaks a rule the provider or model declares; the message names it |
| `unsupported_option` | The pipeline that would run takes no such option; `option` names it (`guidance`, `strength`) |
| `unsupported_input` | The loaded pipelines do not serve such a request; `input` names what they do not take (`text` alone, `image` or `mask`) |
| `unusable_image` | The source or its mask cannot be decoded, or their sizes differ |
| `mask_too_small` | The mask's white falls between the pixels the pipeline reads when it shrinks the mask to its latents (every `vae_scale_factor`-th), so nothing would change |
| `strength_too_low` | The strength, stated or the pipeline's default, leaves none of the inference steps to run; `steps` is their number |
| `output_unavailable` | Video staging root not configured (`PUMAS_TORCH_OUTPUT_ROOT`) |
| `encoder_unavailable` | The host `ffmpeg` or both video encoders are missing |
| `package_unavailable` | The runtime lacks a package the model needs during the call, or a speech model's processor does not take the recording; the message says which |
| `model_failure` | A speech model failed on a recording or a text it was given; the message is safe to pass on (public 502 `provider_failure`) |

## Lifetime and cancellation ownership

- Admitted generation has no total, response-read, idle, or elapsed-duration
  deadline. Connection establishment remains independently bounded. The shared
  rule is defined by [generation-lifetime.md](generation-lifetime.md).
- The provider owns execution and disconnect cancellation: it requests a stop
  at supported denoising checkpoints and retains worker/device custody through
  cleanup. Diagnostics distinguish cancellation requested, cleanup pending,
  cancellation completed, normal completion, and runtime failure.
- Dropping the gateway request or provider connection requests cancellation but
  does not prove compute stopped. A lost response is an unknown outcome and is
  never replayed automatically.

## Compatibility policy

- `protocol` requires an exact match between sidecar and qualified recipe;
  mismatch fails validation before any model loads.
- Capability entries are additive and optional.
- Protocol stays `3` across additive changes: the authentication header, the
  typed `{code, message}` detail, the `dimensions_exceed_limit` code, and the
  video additions (`video_generation` capability, `diffusers-video` load type,
  the slot `generation` facts, `POST /api/videos/generate`,
  `encoder_unavailable`, `output_unavailable` and `PUMAS_TORCH_OUTPUT_ROOT`),
  and the image edits (`image`, `mask` and `strength`, the slot
  `image_generation` facts, and the codes `unsupported_input`,
  `unusable_image`, `mask_too_small` and `strength_too_low`), and the
  transcription code `model_failure`, and text generation (`text_generation`
  capability and slot facts, streaming and OpenAI's `error` on `/v1`).
  An older client decodes an unknown code as `backend_failure`.
- Requests are closed and reject unknown fields. Results require the canonical
  fields but permit bounded additive fields; changing required semantics still
  requires a protocol bump.

## Runtime recipe relationship

The sidecar's `/health` reports protocol `3` and the `image_generation`,
`audio_transcription` and `speech_generation` capabilities. `TorchClient` in
`pumas-app-manager` admits only that protocol and requires the matching
capability before it routes image or speech requests. No runtime recipe
pins a dependency set by default: each install resolves current package
versions and records them, and `torch-server/runtime/verified-runtimes.json`
records verified combinations as evidence. An installed runtime matches a
record when every package its combination recorded is installed at exactly the
recorded version; a recorded package that is absent fails the match. This is a
version comparison only, not a hash or provenance claim (the per-install hash
lock separately binds the downloaded wheels). `get_torch_runtime_options`
reports a matched record as the installed runtime's optional `evidence`
(`tag`, `build`, `python`, `extras`, `verifiedOn`, `scope`), omitted when it
matches none. `preview_torch_runtime` accepts an optional
`verified_versions: true` for a selection that exactly matches a verified
combination; that install is then constrained to the record's versions, the
preview carries the record as `evidence`, and the desktop offers it as
"Install the verified package versions". The `qualification` field of both
is deprecated: it is always `qualified` (supported) and never `unverified`,
and does not imply a record (ADR 0014, section 12).

## Verification locations

- Sidecar request shape: `torch-server/tests/test_image_request_contract.py`
- Sidecar failure mapping: `torch-server/tests_native/test_image_failures.py`
- Video request, staging containment, load path, NDJSON stream and
  disconnect custody: `torch-server/tests/test_video_api.py`; package
  declarations, generation facts, request rules and host encoding:
  `torch-server/tests/test_video_generation.py`
- Image edits: which pipeline runs what, sharing and offload
  `torch-server/tests/test_image_generation.py`; decoding and fitting
  `torch-server/tests/test_image_input.py`; descriptor, refusals and the
  request the gateway sends
  `rust/crates/pumas-rpc/src/handlers/model_operations/torch_image_tests.rs`
- Gateway adaptation and error mapping:
  `rust/crates/pumas-rpc/src/handlers/openai_gateway.rs`,
  `openai_gateway_images.rs`, and `openai_gateway_tests.rs`
- Protocol agreement: `rust/crates/pumas-app-manager/src/torch_client.rs`
  handshake tests and `torch-server/tests/test_image_provider_boundary.py`
- Real GPU and browser evidence: the completed diffusion serving plan's
  reports (`nunchaku.md`, `flux2.md`, `tuldok.md`, `release-acceptance.md`),
  kept in Git history: `git show 78c52fcf:docs/plans/torch-diffusion-serving/reports/`
