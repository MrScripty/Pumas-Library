# Parallel requests

Agent clients such as OpenCode send several requests at once: the conversation, a title, a summary and sub-agents. A runtime serves a fixed number of them at once from its *slots*; the rest wait in the runtime's queue. Pumas sets that number when it launches a runtime, counts what the slots cost in memory, and reports how many a served model has.

The setting is called **Requests at once** in the run panel and in a preset's settings. It appears only where the backend offers it, and its text comes from the backend.

## By runtime

| Runtime | Where it is set | Default | Context per request |
| --- | --- | --- | --- |
| llama.cpp, one process per model | Each run, or the preset | Up to 4, as many as fit (see below) | The run's context length, or shared: llama.cpp's own context when none is set |
| llama.cpp router | The preset | 4 | Shared: the model's context |
| Ollama (managed) | The preset (`OLLAMA_NUM_PARALLEL`) | Pumas' own `OLLAMA_NUM_PARALLEL`, else 1 | Ollama's own context, reserved per request |
| Basalt | The preset (`--max-running`, or `--parallel` before 0.7), up to what the release declares | 1 | The whole context |
| Torch | Not settable | 1 per device | Not applicable |
| ONNX, trellis.cpp, external runtimes | Not settable | Not reported | Not applicable |

### llama.cpp

`llama-server` serves `--parallel N` slots. When no count is given, recent builds (verified on b10883 and b12977) choose 4 slots sharing one KV cache (`--kv-unified`). `--ctx-size` sizes the KV cache of all slots together. On a 2B model at 32,768 tokens, the process used the same memory with 1 slot, with 4 split slots and with 4 shared slots.

How the slots divide the context therefore decides what a request can hold:

- **A shared cache** (`--kv-unified`) lets one request grow to the whole context. When the requests in flight together outgrow it, llama.cpp fails every one of them with "Context size has been exceeded" (HTTP 500). Four concurrent requests on a 1,024-token shared cache all failed this way.
- **Split caches** (`--no-kv-unified`) give each slot `ctx-size / N` tokens. No request can push another out.

Pumas chooses as follows:

- **When the run sets a context length**, it is each request's own. Pumas launches `--parallel N --ctx-size (context × N) --no-kv-unified`. The KV cache holds the context N times, and the memory estimate counts all of it.
- **When the run leaves the context to the engine**, the slots share llama.cpp's own cache (`--parallel N --kv-unified`). More slots cost no extra memory, and the panel says that requests share the context.
- **The default count** is the largest of 1 to 4 whose contexts fit beside the model in the free memory sampled now. Four matches llama.cpp's own automatic choice, and it covers an agent client's usual burst. The memory checked is:
  - GPU memory for a GPU run, and for an automatic run on a machine with a GPU, so more slots never push a model off the GPU;
  - system memory for a CPU run, or an automatic run without a GPU;
  - both together for a hybrid run, or for a model that does not fit the GPU even with one request, since llama.cpp splits that model between the two anyway.

  Like the memory estimate, the check leaves out llama.cpp's compute buffers, which do not grow with the slots. When not even one request fits, the count is 1 and the description says so. Without a context, or without the facts to check, it is 4. A model whose GGUF declares a sliding attention window (Gemma 3, gpt-oss and others) keeps only the window in some layers, so counting every layer at the whole context overstates its cache. Pumas still uses that upper bound for the default, but only to lower the count. Whether such a model is split across GPU and system memory is decided by its weights alone, so the bound never moves a model that fits the GPU into system memory. The description then says more may fit. It refuses nothing on it and shows no context memory for it in the fit.
- **A count the run or its preset sets** that outgrows free memory, when one request with that context would still fit, is refused before launch. The refusal (`insufficient_memory`) gives the memory needed and how many requests fit.
- **llama.cpp's own limits** are refused before launch with the reason (`unsupported_placement`): more than 256 slots (`LLAMA_MAX_SEQ`; b10883 refuses `--parallel 257` with "n_seq_max must be <= 256"), or a cache of context × slots beyond the `int` llama.cpp reads `--ctx-size` into.
- **Old builds**: the slot flags (`--parallel`, `--kv-unified`, `--no-kv-unified`) are in every llama.cpp release Pumas installs (b10883 and later).

The router runs every model of a preset in one process. Its slots are set on the preset: `--parallel N --kv-unified`, 4 by default. Each model's context comes from its preset entry and the slots share it. A change applies when the preset's router next starts.

### Ollama

Ollama reads `OLLAMA_NUM_PARALLEL` once, when `ollama serve` starts. It applies to every model that process loads. Each parallel request reserves its own context, so a model's context memory grows N times. Ollama 0.23.1 reports a default of 1 and queues up to `OLLAMA_MAX_QUEUE` (512) requests.

Pumas sets `OLLAMA_NUM_PARALLEL` for a managed Ollama preset that sets a count. Otherwise it writes nothing. Ollama then inherits the `OLLAMA_NUM_PARALLEL` Pumas itself was started with, or keeps its own default of 1, and status reports that count. The default stays at Ollama's own because the preset starts before any model is chosen, so the memory of more contexts cannot be checked. A change applies when the preset's Ollama next starts. Pumas does not change an external Ollama; its capacity is reported as unknown.

### Basalt

Each Basalt release declares its own setting and range in its server's `--help`. Up to 0.6 it is `--parallel N` (1 to 8 in 0.5, 1 to 64 in 0.6); in 0.5 `--max-context` is divided among the slots unless `--slot-full-context` gives each slot all of it. From 0.6 the slots share one KV pool that reaches the whole context, and 0.7 renamed the setting `--max-running N` (1 to 64). Other requests wait in Basalt's queue.

Pumas reads the installed release's help when a preset sets more than one, and passes the flag it declares, with `--slot-full-context` where the release has it. A count above the release's stated range, or a release that declares no such setting, is refused at launch with the reason. When the preset sets none, Pumas passes nothing. A change applies when the preset's Basalt next starts.

### Torch and ONNX

The Torch sidecar holds one lock per device for each generation, so it serves one request at a time per device; status reports 1. The ONNX host has no slot setting. Pumas limits concurrent ONNX operations at its own gateway, which is not a runtime setting.

## Status

`get_serving_status` returns `request_capacity`: one entry per served model with `slots`, `busy` and `context_per_request` when known, and the `source`:

- `runtime`: read just now from the runtime's `GET /slots`, all served runtimes at once. llama.cpp processes and Basalt report one row per slot with its context and whether it is busy. Shared llama.cpp slots each list the whole cache as their context, which no single request is promised, so their `context_per_request` is the run's context length, or absent when they share one.
- `launch`: what Pumas launched the runtime with. This is used for the router, Ollama, and any runtime that did not answer within 500 ms; llama-server answers between decode batches, so a long prompt batch can delay it. A silent runtime is never marked unavailable here.
- `runtime_design`: Torch, 1.
- `unknown`: external runtimes and runtimes without slots.

Update events and the gateway's snapshot do not carry it. A client that needs the live count calls `get_serving_status`, or `PumasApi::served_request_capacity` from Rust.

## API

- `ModelServingConfig.parallel_requests` (optional) sets the count per run where the provider mode lists the `parallel_requests` request control: the dedicated llama.cpp mode. Elsewhere a set value is refused as `unsupported_placement`, with the place to set it instead.
- `RuntimeSchedulerSettings.parallel_requests` (optional) sets it on a managed preset. Saving refuses 0, values above the runtime's maximum (256 for llama.cpp; Basalt's range is the installed release's, checked at launch), and runtimes that take no setting.
- `get_model_run_options` accepts an optional draft: `profile_id`, `device_mode`, `context_size` and `parallel_requests` (a 0 is refused). For the draft's provider, the answer's `parallel_requests` plan gives:
  - the slot count and its source;
  - the default and the maximum;
  - whether the context is per request or shared;
  - the tokens each request may hold;
  - the backend's description.

  Each placement's `context_bytes` is the KV cache included in its memory estimate.
- `get_runtime_providers` lists, per provider mode, `preset_parallel_requests`: what a preset may set, its default, its maximum and the description.

All fields are additive. A client that sends none gets the slot counts the runtimes chose before, now explicit, with one change. A dedicated llama.cpp run with a context length used to share that context among llama.cpp's 4 automatic slots, so concurrent requests could fail one another. Each request now has the whole context, and the run takes as many slots as fit, up to 4.
