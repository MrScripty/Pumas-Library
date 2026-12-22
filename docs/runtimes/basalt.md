# Managed Basalt

Pumas lists every published [Basalt release](https://github.com/jesdga95/basalt/releases) and installs any of them through the same version manager, acquisition, verification and activation as its other runtimes. It installs the release's Python environment beside the engine and serves one `.basalt` v2 pack per managed runtime profile. No Basalt version is pinned. The Basalt build feature is enabled by default in `pumas-rpc`. Use `--no-default-features --features inference-plugins` for the other inference plugins without Basalt.

## Versions and platforms

Pumas picks the release archive for the host: `basalt-<tag>-linux-x64.tar.gz`, `linux-arm64.tar.gz`, `windows-x64.zip` or `windows-arm64.zip`. A release without an archive for the host stays in the list, marked unavailable, with the reason. For example, releases before v0.3.2 publish no archives, Linux Arm64 archives start at v0.6.0 and Windows Arm64 archives at v0.7.2. Basalt publishes no macOS build, so Basalt is out of scope on macOS.

Every archive is checked against the SHA-256 digest GitHub publishes for it, through Pumas's shared release acquisition. From v0.8.0 Basalt also publishes a `release.json` signed with minisign. Pumas does not check that signature yet. Signing beyond digests is open question 3 of [ADR 0014](../adr/0014-inference-backend-plugin-system.md#open-questions-for-the-owner). It applies to every runtime, not Basalt alone.

Releases differ in their interface. Pumas drives each by what the installed release declares rather than by its version number:

- **Server requirements.** Up to v0.7, the archive pins them in `requirements.txt`. From v0.8.0 it declares them in `pyproject.toml` (`[project].dependencies` and `requires-python`). Pumas installs whichever the archive has, as binary wheels only, into the version's own `.venv`. An interpreter outside the declared `requires-python` is refused with the range.
- **Requests at once.** Up to v0.6 the setting is `--parallel N`. In v0.5 `--slot-full-context` gives each slot the whole context. From v0.7.0 the setting is `--max-running N` ([0.7.0 changelog](https://github.com/jesdga95/basalt/blob/v0.10.0/docs/changelog/0.7.0.md)). Pumas reads the installed server's `--help` (and `basalt --list-flags` from v0.7.0), passes the flag the release declares, and refuses a count above the range its help states.
- **GPU selection.** v0.5.7 removed `--gpu auto` ([0.5.7 changelog](https://github.com/jesdga95/basalt/blob/v0.10.0/docs/changelog/0.5.7.md#upgrading)). Pumas passes no `--gpu` to any release. Each release plans the first visible card, and the profile's device setting picks the card through `CUDA_VISIBLE_DEVICES`.

## Host requirements

See the [Basalt platform requirements](https://github.com/jesdga95/basalt/blob/v0.10.0/docs/platforms.md).

- An NVIDIA Blackwell GPU: compute capability 12.0 on x64, or the integrated 12.1 GPU of the DGX Spark (Linux Arm64) and RTX Spark (Windows Arm64). You also need a current NVIDIA driver, which the host owns.
- cuBLAS 13 where the system finds it: `libcublas.so.13` and `libcublasLt.so.13` on the Linux loader path, or `cublas64_13.dll` and `cublasLt64_13.dll` beside `basalt.exe` or on `PATH` on Windows. Pumas does not install them. A launch without them is refused before Basalt starts, and the reason says what to install. On Windows the reason links NVIDIA's `libcublas` download for the host's architecture.
- Releases up to v0.7 also link the CUDA 13 runtime. Pumas checks every CUDA library the installed engine links.
- On Windows, a release built with the dynamic MSVC runtime (v0.9.0 and earlier) needs the [Visual C++ v14 Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist) for its architecture. Pumas reads the engine's imports. If it imports `VCRUNTIME140.dll` or `MSVCP140.dll` and the host has neither, the launch is refused with that link.
- Python 3 with its venv module on `PATH` (`python3` or `python`; on Windows `python`, not the Microsoft Store alias). Releases from v0.7.0 need Python 3.12 or newer. Basalt uses the host's Python, not the Python Pumas manages for Torch, vLLM and SGLang, because that one has no Arm64 build for Linux or Windows.
- The Linux archives need glibc 2.38 (Ubuntu 24.04 or newer).
- Enough memory to load the chosen pack. The managed launcher runs Basalt's GPU planner (`basalt --gpu-plan`) under the profile's CUDA device visibility before it starts the server.

If cuBLAS is installed in a separate directory, start Pumas with `PUMAS_BASALT_CUDA_LIB_DIR` set to that absolute directory. Pumas puts it first on the loader path (`LD_LIBRARY_PATH` on Linux, `PATH` on Windows) and searches it first.

What has run where:

| Platform | Status |
| --- | --- |
| Linux x64 | Run on an RTX 5090 Laptop GPU: v0.10.0 installed by Pumas and serving Inkling 2 Mini. Older interfaces run with v0.5.6 and v0.5.7. |
| Windows x64 | Pumas's handling verified in CI against a stub: archive selection, zip and executable handling, and the cuBLAS and Visual C++ refusals. Never run on real Basalt or a Blackwell GPU on this platform. |
| Windows Arm64, Linux Arm64 | Pumas's handling verified in CI against a stub: archive selection, reading what the engine links, and the cuBLAS and Visual C++ refusals. The zip install runs in the x64 CI only. Never run on real Basalt or a Blackwell GPU on this platform. |
| macOS | Out of scope: Basalt publishes no macOS build. |

## Install and serve

1. Open **Basalt** in the sidebar and install a release from the list. Activate it, or pin the installed version in the profile.
2. Download or import a `.basalt` pack, such as `Inkling-2-Mini-NVFP4-DQ8.basalt`. Choose a single pack for one model record.
3. In **Runtime Profiles**, add an enabled managed Basalt profile. Select **Auto** or a specific compatible GPU. The managed process listens on loopback.
4. Serve the model with that profile. Pumas records it as loaded once the owned Basalt process reports this model ready. Unload stops that profile's serving process.

Basalt provides chat generation through the Pumas gateway. The loaded runtime declares whether image input is available. Use the alias and profile returned by `GET /v1/served-models`.

## Set model defaults

Ctrl+click the model name, open **Inference**, then choose a **Thinking Level** and any sampling overrides. Use **Model default** or clear a numeric field to use the pack's defaults. Save settings to apply them to subsequent requests without reloading the model.

Inkling can emit reasoning tokens even at Thinking Level `none`. Allow enough output tokens for the model's answer. See the [Inkling chat and thinking behavior](https://github.com/jesdga95/basalt/blob/v0.5.6/docs/models/inkling2.md#chat-thinking-and-tools).

API clients can read the descriptors with the `get_inference_settings` JSON-RPC method and submit the edited descriptors with `update_inference_settings`. Both take `model_id`. For an update, pass the edited descriptors as `settings`; the `default` field carries the selected per-model value. An empty settings list clears the overrides. Pumas validates values against the provider schema.

Settings include thinking level, maximum output tokens, temperature, top P, top K, min P, repetition, presence and frequency penalties, and seed. On `POST /v1/chat/completions` send explicit values in the request body. On `POST /v1/model-operations` use text-generation options, with additional values such as `reasoning_effort` under `options.sampling`. Explicit request values take precedence. See the [Pumas model operations contract](../contracts/model-operations-v1.md) and [Saved inference settings](inference-settings.md) for the other runtimes.

## Serve several requests at once

Basalt serves one request at a time by default; others wait in its queue. Set **Requests at Once** on the Basalt profile to serve more. Pumas passes `--max-running N`, or `--parallel N` on releases before v0.7.0 (with `--slot-full-context` where the release declares it), so each request can reach the whole context. A count above the range the installed release's help states is refused at launch with that range. See [Parallel requests](parallel-requests.md).

## Diagnose a launch

A missing cuBLAS or CUDA library, a missing Visual C++ runtime, an unsupported GPU or an unavailable device returns a serving error, with what to install, before model readiness is published. If a compatible GPU is already busy, use the runtime log for model-load errors and verify memory availability. The profile status exposes the log path. To release memory, unload the model through Pumas.
