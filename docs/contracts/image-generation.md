# Pumas image generation

This is the public, Pumas-owned image contract. Pumas owns
`POST /v1/images/generations` and all validation, adaptation, error mapping,
transport policy, and cancellation behavior described here. Provider internals execute
behind the gateway and are not part of this contract; they are covered by the
private [Torch provider protocol](torch-provider-protocol.md).

External clients must target this gateway contract. Compatibility with any
provider-internal endpoint is established inside Pumas (gateway adaptation
plus provider handshake), never by clients addressing the provider directly.

This contract is implemented behind `inference-plugins`. Torch serves image
models through one generic Diffusers adapter described below; Pumas holds no
per-model image code.

Use the Pumas gateway address reported by the running RPC server. The llama.cpp
router and the internal Torch listener are different endpoints.

`GET /v1/models` lists each served model ID once, with its serving `profiles`.
Image models carry `"image_generation"` first in `capabilities` only when
their Torch slot is ready, followed by the OpenAI endpoint name `images`. Every
entry also lists the OpenAI endpoints it can be called through now, with the
engine serving it (see [model operations](model-operations-v1.md)). Clients
should offer only models whose `capabilities` contain `image_generation` or
`images` for image generation. Typed consumers can
instead discover models through `GET /v1/served-models` and request the
`image_generation` capability through the
[model operations contract](model-operations-v1.md).

`POST /v1/images/generations` accepts a JSON object:

```json
{
  "model": "<ID returned by /v1/models>",
  "prompt": "A watercolor kingfisher beside a quiet stream",
  "n": 1,
  "width": 1024,
  "height": 1024,
  "response_format": "b64_json",
  "seed": 12345
}
```

`model`, a nonblank `prompt`, `width`, and `height` are required (`model` 256
and `prompt` 4,000 characters maximum; dimensions required positive integers
with no defaults). OpenAI's `size`, such as `"512x768"` (width first), can state
the dimensions instead: it fills in `width` and `height` where they are missing,
and a `size` that contradicts one that was sent is refused. `"auto"` counts as
not sent. Other fields use the illustrated defaults, except omitted
`seed`, which is random. Seed accepts integers from 0 through 4,294,967,295.
Dimensions are passed to the backend unchanged; the backend rejects resolutions
it cannot produce with its normal backend error. There is no allowlist and no
universal resolution support. Unknown fields, batches, and URL responses are
rejected before backend admission. Request bodies are limited to 32 KiB.

The response contains one PNG:

```json
{
  "created": 1789340000,
  "data": [{"b64_json": "<base64-encoded PNG>"}],
  "metadata": {
    "seed": 12345,
    "steps": 50,
    "guidance": 7.5,
    "memory_policy": "model_cpu_offload",
    "duration_seconds": 12.3
  }
}
```

The example duration is illustrative, not a performance measurement. The PNG
and the gateway JSON response are bounded by what an uncompressed picture of the
requested size needs, so this route refuses no picture of that size for its bytes. Torch
serves any
Diffusers image package through one generic adapter: `steps` and `guidance` are
the pipeline call's own defaults (`guidance` is 0.0 for a pipeline that takes no
guidance scale), and `memory_policy` is `model_cpu_offload` on a GPU preset and
`cpu` on a CPU preset. Seed and settings aid reproducibility but do not promise
bitwise deterministic GPU output.

The runtime admits one image operation per device and rejects additional work
as busy. An unload by the owner waits for the generation or ends it; any other
is refused while that device is busy. Admitted generation follows the shared
[generation lifetime](generation-lifetime.md): it has no total, response-read,
idle, or elapsed deadline and may remain silent until its terminal result;
only connection establishment is bounded. A disconnected operation requests
cancellation at a denoising checkpoint and retains the device lease until its
worker and CUDA work stop. Transport loss before a terminal result is an
unknown outcome. Clients must not automatically retry after an uncertain
result. A controlled TCP integration test verifies gateway disconnect
propagation. TIPC-04 also passed real GPU cancellation and reuse acceptance:
the following request succeeded after cancellation cleanup completed.

Image errors use `error.code` and a safe `error.message`; known codes include
`invalid_request`, `runtime_busy`, `model_unavailable`, `unsupported_model`,
`out_of_memory`, `cancelled`, `backend_failure`, and
`invalid_backend_response`. A request naming a served model that does not
generate images is refused `400` `unsupported_model` with what that model
serves (its `/v1/models` endpoint names and operations), before its fields
are checked; an `invalid_request` for a field the contract does not take
names that field. `invalid_backend_response` says when the model made a picture
of another size, or one with more bytes than its size can take. When the Torch
runtime stopped by itself, the message says so, and that it ran out of GPU memory
if its own output did. There is no deadline outcome. A
connection-establishment failure surfaces as `backend_failure` without claiming
that admitted generation was cancelled or completed. Existing gateway
model-lookup errors retain their existing shape. Backend paths and tracebacks
are not forwarded. Private additive result fields are never projected publicly;
the public shape owns exactly `data[].b64_json` plus `metadata` with `seed`,
`steps`, `guidance`, `memory_policy`, and `duration_seconds`.

This endpoint takes no image. A model that only edits images is refused here with
`400` `unsupported_input`. To edit an image, with or without a mask, use the
[model operations contract](model-operations-v1.md#masks).

The adapter loads any library Diffusers package whose `model_index.json`
declares an image pipeline this runtime can drive, from the pipeline and component classes the index names
(each must be a class the installed `diffusers` or `transformers` exports;
repository code is never run). Quantization comes from each component's own
`quantization_config`. A package of single-file transformers (for example a
Nunchaku SVDQuant package) loads over the one base pipeline its record declares
as `base_model`, resolved from the library, from what each file's header
declares. The backend says which precision the device runs and which each
checkpoint holds; with no match the load is refused naming both ("… holds int4
weights; this GPU runs fp4 SVDQ kernels"), and a non-NVIDIA device is refused
because SVDQ kernels run only on NVIDIA CUDA GPUs. Placement
follows the preset: model CPU offload on a GPU, system memory on the CPU. No
flat memory floor is applied. Missing or ambiguous packages prevent loading.
Runtime loading runs offline; acquisition belongs to the Pumas library API. The
managed profile owns process readiness and the serving operation owns
publication of the loaded model. FLUX.2 Klein 9B KV FP8, a ComfyUI checkpoint
that declares no architecture or base pipeline, is not served by Torch.
