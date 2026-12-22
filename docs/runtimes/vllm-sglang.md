# Managed vLLM and SGLang

Pumas installs [vLLM](https://github.com/vllm-project/vllm) and
[SGLang](https://github.com/sgl-project/sglang) from their official releases
and serves one server per model. Both are Tier 1 plugins
([ADR 0014](../adr/0014-inference-backend-plugin-system.md), section 4): each upstream server
already speaks the OpenAI API, so Pumas adds no adapter code for either. The
manifests are [`vllm.json`](../../launcher-data/plugins/vllm.json) and
[`sglang.json`](../../launcher-data/plugins/sglang.json).

## One mechanism, two manifests

Everything that runs a Tier 1 server is shared, and neither plugin is named in
it.

- **Install.** The managed Python environment code that installs Torch
  ([`installer/torch.rs`](../../rust/crates/pumas-app-manager/src/version_manager/installer/torch.rs))
  now serves all three. The staging, cancellation, crash recovery and
  publication skeleton is shared. Torch's behaviour, messages and tests are
  unchanged. A Tier 1 server stages its environment in
  [`installer/python_server.rs`](../../rust/crates/pumas-app-manager/src/version_manager/installer/python_server.rs).
- **Launch.** The manifest's `worker.launch` names the Python module, its
  arguments, the telemetry-off environment, the readiness paths and the GPU
  memory fraction argument. Pumas renders them in
  [`providers/openai_server.rs`](../../rust/crates/pumas-core/src/providers/openai_server.rs).
- **Readiness and serving.** A model is ready when its server answers
  `/health` and its `/v1/models` lists the model's library id
  ([`serving_openai_server.rs`](../../rust/crates/pumas-rpc/src/handlers/serving_openai_server.rs)).
  Pumas waits as long as the owned process runs, with no fixed deadline.
  Launching, the launch refusals, the readiness wait, stopping a server that
  never became ready and recording the served model are the serve flow
  Strata and Basalt use too
  ([`serving_owned_server.rs`](../../rust/crates/pumas-rpc/src/handlers/serving_owned_server.rs)). Chat
  and completions pass through the gateway to the server's own endpoints.
- **Profiles and placement.** One refusal set checks every Tier 1 profile
  (managed, in a declared mode, on a declared device mode). GPU, CPU and
  device selection use `placement.deviceModes`. The CPU build hides every GPU
  with the shared `CPU_HIDDEN_DEVICE_VARIABLES`.

Each manifest holds only what differs between the two: the module, flags,
builds, sources, environment and device modes.

## Torch without pins

Pumas writes no version of Torch or of anything else for either server. Each
installed version is its own virtual environment. Pumas asks pip to resolve
only the chosen release (`vllm==0.x.y`, `sglang==0.x.y`), and the release's
own metadata decides which Torch, CUDA libraries and kernels come with it.
That resolution is checked and written as a hash lock: binary wheels only,
each with a SHA-256, each from an origin the manifest declares (same host,
inside the origin's path). Pumas downloads the locked wheels through the same
shared, resumable download that Torch's wheels use: a lost connection resumes
from the bytes it has, and each wheel is verified against its SHA-256. The
environment is then installed from those files alone (`--no-deps --no-index
--require-hashes`), and pip's install report must match the lock. Torch's
installs check theirs with the same check. A newer
release brings the Torch that release needs, in its own environment.
Installing it changes neither the Torch plugin nor any other installed
version.

## Builds, platforms and placements

| Plugin | Build | Device modes | Source |
| --- | --- | --- | --- |
| vLLM | `cuda` | GPU, specific device | `vllm` on PyPI |
| vLLM | `cpu` (x86-64) | CPU | the release's `vllm-*+cpu-*_x86_64.whl`, with the PyTorch CPU index |
| SGLang | `cuda` | GPU, specific device | `sglang` on PyPI (prerelease dependencies allowed, as upstream installs it) |

The versions list shows each release once per build, for example
`v0.35.0 (cuda)` and `v0.35.0 (cpu)`. A release without a CPU wheel for this
machine says so. A CPU build's wheel is verified against GitHub's published
SHA-256 before pip may use it. It is downloaded first, through the same
shared, resumable download, and pip resolves from that copy, so it is fetched
once. The CPU build preloads the `libiomp5.so` that
its environment installs, as upstream requires.

- **vLLM** runs on Linux, including WSL2, which is never refused. Upstream
  builds macOS only from source, CPU only, so Pumas does not offer it there.
  Windows is not offered either.
- **SGLang** runs on Linux with an NVIDIA GPU, as upstream supports it. Its
  CPU backend is built from source or shipped in Docker, so Pumas does not
  offer it.

The GPU driver belongs to the operating system. Pumas does not install it.

The GPU memory fraction is computed from the GPU's free memory at launch,
less the manifest's headroom: a share of the GPU or a fixed size, whichever
is larger. A GPU with no room is refused with its reading. vLLM's CPU build
sizes its own memory.

## Telemetry

Every owned runtime already starts with Hugging Face telemetry and Hub access
off (`HF_HUB_DISABLE_TELEMETRY`, `HF_HUB_OFFLINE`, `DO_NOT_TRACK`).
vLLM's manifest adds `VLLM_NO_USAGE_STATS=1` and `VLLM_DO_NOT_TRACK=1`.
Both add `TRANSFORMERS_OFFLINE=1`. SGLang has no usage reporting to turn
off.

## Tool calls and reasoning

Neither server turns a model's tool-call markup into OpenAI `tool_calls`
unless it is started with a parser for that model's format. vLLM refuses a
request with `tools` outright without one, and SGLang returns the markup as
plain `content`. A server also returns the model's thinking apart from its
answer only with a reasoning parser.

Each manifest declares its parsers as data, under `worker.launch.toolCalls`
and `worker.launch.reasoning`: the `args` that pass a parser (`{value}`), and
ordered `rules`. A rule names a `parser` and the facts it needs: the
`modelTypes` or `architectures` in the model's `config.json`, or text its
chat template contains (`chatTemplateContains`). Every fact a rule names
must hold, and the first rule that matches wins. At every launch Pumas reads
the model's own `config.json` and chat template and passes the parser of the
first rule that matches. The template is the first source that holds one:
`chat_template.jinja` with the named templates (such as `tool_use.jinja`) in
`additional_chat_templates/`, then the `chat_template` in
`chat_template.json`, then in `tokenizer_config.json`.

| Format | vLLM | SGLang |
| --- | --- | --- |
| gpt-oss (`model_type` `gpt_oss`) | `openai` | `gpt-oss` |
| XML calls (`<function=`, `<parameter=`), as in Qwen3-Coder and Qwen3.6 | `qwen3_coder` | `qwen3_coder` |
| Hermes JSON in `<tool_call>`, as in Qwen2.5, Qwen3 and Hermes | `hermes` | `qwen` for Qwen models, `hermes` otherwise |
| Mistral (`[TOOL_CALLS]`) | `mistral` | `mistral` |
| Llama 3.x JSON calls | `llama3_json` | `llama3` |
| gpt-oss reasoning (`model_type` `gpt_oss`) | `openai_gptoss` | `gpt-oss` |
| Thinking in `<think>` with an `enable_thinking` switch, as in Qwen3 | `qwen3` | `qwen3` |
| `<think>` with a `thinking` switch on DeepSeek V3 weights (`model_type` `deepseek_v3`), as in DeepSeek-V3.1 | `deepseek_v3` | `deepseek-v3` |
| `<think>` with no switch on DeepSeek V3, Qwen2 or Llama weights, as in DeepSeek-R1, its distills and QwQ | `deepseek_r1` | `deepseek-r1` |

No rule takes `<think>` alone as a thinking format. A template can mention it
only to strip past thinking, and the R1 parsers treat everything before
`</think>` as thinking, so a model with thinking off would answer only in the
reasoning field.

The parsers follow each server's own recipes and parser lists, at the
releases Pumas resolves (vLLM
[v0.35.0](https://github.com/vllm-project/vllm/blob/v0.35.0/docs/features/tool_calling.md),
SGLang
[v1.0.1](https://github.com/sgl-project/sglang/blob/v1.0.1/docs/docs/advanced_features/tool_parser.mdx)).
vLLM has no automatic choice: it takes a parser by name only
([`parser_manager.py`](https://github.com/vllm-project/vllm/blob/v0.35.0/vllm/parser/parser_manager.py)).
SGLang has `--tool-call-parser auto`, but Pumas chooses the parser itself on
both servers, so the serving can report which one runs.

A model that matches no rule is served without that parser, never refused.
Its serving says so with the reason, naming the files that were read.

Each kind also becomes a preset option, **Tool-call parser** and
**Reasoning parser**, with the choices Automatic (the default: the rules
above), Off, and each parser the manifest names. A preset can pick a parser
for a model no rule matches, or turn one off.

## Saved settings

A Transformers (safetensors) text or vision-language model has a settings
surface that both servers apply: Thinking Level, temperature, Top P, Top K,
Min P, repetition, presence and frequency penalties, seed and maximum output
tokens. As on every runtime, a value the request states itself wins, and a
blank leaves the model's own default.

Thinking Level is offered only when the model's own chat template has
thinking controls. Pumas reads the template from the model's files as a
launch does for its parsers. A template that reads `enable_thinking` offers
Off and On; one that reads `reasoning_effort` offers Low, Medium and High.
Pumas sends the level on chat requests in `chat_template_kwargs`, which both
servers pass to the model's template: `enable_thinking`, and
`reasoning_effort` for a level. See vLLM's
[reasoning outputs](https://github.com/vllm-project/vllm/blob/v0.35.0/docs/features/reasoning_outputs.md)
and the `chat_template_kwargs` field of its
[chat request](https://github.com/vllm-project/vllm/blob/v0.35.0/vllm/entrypoints/openai/chat_completion/protocol.py),
and SGLang's
[OpenAI API guide](https://github.com/sgl-project/sglang/blob/v1.0.1/docs/docs/basic_usage/openai_api_completions.mdx)
and its
[chat request](https://github.com/sgl-project/sglang/blob/v1.0.1/python/sglang/srt/entrypoints/openai/protocol.py).
Completions take no chat template, so they get no thinking level.

A Top K of 0 is sent to SGLang as -1: SGLang takes -1, not 0, for every
token
([`sampling_params.py`](https://github.com/sgl-project/sglang/blob/v1.0.1/python/sglang/srt/sampling/sampling_params.py)).

## What a served model reports

`/v1/models` names the engine (`vLLM` or `SGLang`) and its installed version,
for example `v0.35.0+cuda`. It also names the device of the build serving the
model (`cuda` or `cpu`).

`/v1/models`, `/v1/served-models` and `/v1/capabilities` report, per
serving, `tool_calls` and `reasoning`, tagged by `state` as capability
availability is. `available` holds the `parser` and `chosen_by` (`model`
when the rules chose it, `preset` when the preset did). `unavailable` holds
a `reason` code (`no_matching_rule`, `preset_off` or `not_declared`) and the
`detail` in words. For example:

```json
"tool_calls": {"state": "available", "parser": "hermes", "chosen_by": "model"},
"reasoning": {"state": "unavailable", "reason": "preset_off", "detail": "the serving preset turns the reasoning parser off (Reasoning parser option)"}
```

Runtimes for which Pumas chooses no parser, such as llama.cpp, do not report
these fields.

## Known limits

- A parser name that the installed server version does not have makes the
  server fail at startup. The serving then fails with the server's own
  error in the runtime log. The manifests name only parsers the resolved
  releases have.
- Pumas does not refuse a request with `tools` for a serving that runs
  without a tool-call parser. The serving's `tool_calls` entry says why
  there is none.

- SGLang compiles some CUDA kernels when a model first runs, so it needs the
  CUDA toolkit's compiler (`nvcc`) on the host. The manifest declares it
  (`hostPrograms`), and Pumas looks for it where SGLang's libraries do, in
  the environment the server runs with: in `$CUDA_HOME/bin`, or
  `$CUDA_PATH/bin`, when that is set, and otherwise on `PATH` and in
  `/usr/local/cuda/bin`. An install without it is refused before anything is
  downloaded, and so is a launch, with the reason naming `nvcc` and the CUDA
  toolkit. Pumas does not install the toolkit; like the driver, it is the
  host's.
- A dependency that pip reports without a SHA-256, such as a direct-URL
  wheel, refuses the install and names the artifact.
