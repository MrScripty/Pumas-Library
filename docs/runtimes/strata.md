# Managed Strata (looped adapters)

Pumas builds [Strata](https://github.com/alesha-pro/Strata/tree/feat/looped-qwen4exp)'s
looped-adapter fork on this computer and serves one Strata server per model.
Strata runs Qwen3.8-Flash-Next on one consumer GPU by keeping the busiest
experts in VRAM, the rest in RAM, and reading what does not fit from the model
files on the SSD. The fork adds recurrent-depth loop adapters such as
[Looped Qwen3.8-Flash-Next](https://huggingface.co/alesha-pro/Looped-Qwen3.8-Flash-Next).
The decisions are in [ADR 0012](../adr/0012-strata-source-build-runtime.md).

## Host requirements

- Linux x86-64 with NVIDIA GPUs of compute capability 7.5 or newer, and an
  NVIDIA driver that supports CUDA 13. The driver belongs to the operating
  system; Pumas does not install it.
- Build tools: git, CMake 3.24 or newer, a C++20 compiler (GCC 11 or Clang 14
  or newer) and Python 3.10 or newer with venv. On Ubuntu or Mint:
  `sudo apt install git cmake build-essential python3-venv`. The install is
  refused, naming the missing tool, before anything is downloaded.

## Build the runtime

1. Open **Strata** in the sidebar. The versions list shows the head of the
   fork's `feat/looped-qwen4exp` branch, for example
   `feat-looped-qwen4exp-aebf1cfa9b40+cuda13`.
2. Install it. Pumas downloads NVIDIA's CUDA 13 compiler and libraries from
   PyPI (about 545 MB, verified and resumable), fetches the source at that
   commit, compiles the engine for this computer's GPUs and installs the
   server's Python packages. Compilation takes minutes and about 2-3 GiB of
   memory per compile job; the number of jobs follows the free memory.
   `BUILD.json` in the installed version records every input.
3. Activate the version, or pin it in a profile.

## Declare the model and its adapter

Download the base model's GGUF files and the adapter
(`ckpt_final.safetensors` and `ckpt_final.json`) into the library. Then record
which file fills each Strata slot of the base model:

```json
{"jsonrpc": "2.0", "id": 1, "method": "set_model_components", "params": {
  "model_id": "llm/qwen3_8/unsloth--qwen3_8-flash-next-gguf__...",
  "components": {"runtime": "strata", "slots": [
    {"slot": "native", "file": "UD-IQ4_XS/Qwen3.8-Flash-Next-UD-IQ4_XS-00001-of-00004.gguf"},
    {"slot": "loop_adapter", "model_id": "unknown/looped-qwen3_8/alesha-pro--looped-qwen3_8-flash-next__...", "file": "ckpt_final.safetensors"}
  ]}}}
```

| Slot | File |
| --- | --- |
| `native` (required) | The model's first GGUF shard; the engine opens the others beside it. |
| `ple` | The shard holding the n-gram table, when the engine cannot find it among the shards. |
| `loop_adapter` | The adapter's weights; its `.json` beside it is read too. |

The adapter stays its own library model. Once a declaration names it, the
library marks it as an adapter and it cannot be served alone.

## Serve with or without the loop

1. In **Runtime Profiles**, add a managed `strata_serve` profile.
2. Serve the base model with that profile. Without `loop_passes` it runs the
   base model. Add `"loop_passes": 2` (2-8) to the serve request's `config` to
   run the adapter's core that many times. Changing the passes reloads the
   model.

The first launch prepares the model's pack (its float tensors and tokenizer)
in `launcher-data/cache/strata-packs`. Nothing is downloaded and the model's
files are not changed. Loading reads the experts from disk and can take
minutes for a large model; the profile's runtime directory holds the server
log, `strata-engine.log` and `strata-pack.log`.

Chat goes through the gateway (`POST /v1/chat/completions`) with the alias
returned by `GET /v1/served-models`.
