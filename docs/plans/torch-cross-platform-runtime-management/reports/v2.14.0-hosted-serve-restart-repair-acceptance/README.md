# Torch v2.14.0 hosted acceptance: driver refusal, install, serve, restart, repair

`torch-native-e2e` (`scripts/release/torch-managed-python-acceptance.py`)
ran on GitHub-hosted runners through manual dispatches of the Build workflow
on branch `feat/torch-cross-platform-acceptance` (PR #189):

| OS | Runner | Run | Source | Result |
| --- | --- | --- | --- | --- |
| Linux x86_64 | ubuntu-24.04 | [46616859434](https://github.com/MrScripty/Pumas-Library/actions/runs/46616859434) | `39e75631` | passed |
| macOS arm64 | macos-15 | [46616859434](https://github.com/MrScripty/Pumas-Library/actions/runs/46616859434) | `39e75631` | passed |
| Windows x86_64 | windows-2025 | [46625802551](https://github.com/MrScripty/Pumas-Library/actions/runs/46625802551) | `e82edba4` | passed |

`e82edba4` differs from `39e75631` only in passing the sidecar's model roots
through `platform::child_process_path`, which changes nothing on Linux or
macOS. The Windows job on `39e75631` failed on exactly that (XP-17).

Each run used a fresh disposable launcher root and three backend sessions on
it. All three OSes showed the same results:

1. **Host driver.** A `cu130` selection was refused before anything was
   provisioned. On Linux and Windows the reason was `host_driver` with
   `state: missing` and `downloadUrl: https://www.nvidia.com/en-us/drivers/`
   (the runners have no NVIDIA driver). macOS returned `unsupported` with
   "CUDA builds of Torch are not published for macOS. On Apple silicon, Torch
   runs on the CPU build and uses Metal (MPS), which macOS provides; choose
   the CPU build." No managed Python, runtime directory or install task
   appeared after either refusal.
2. **Install from scratch** (CPU build, managed CPython 3.14.7). 75 hashed
   artifacts on Linux and macOS, 76 on Windows; text, image and audio
   modalities. Probe passed and the protocol-3 trial and stop passed.
   all-MiniLM-L6-v2 was downloaded through Pumas with its sentence-transformers
   module files, and the Torch sidecar served it through `/v1/embeddings`:
   384-dimension normalized vectors with cosine 0.655 for the paraphrase
   pair and −0.071 for the unrelated pair. It then unloaded.
3. **Restart.** The selection, profile and managed-interpreter identity
   persisted; a fresh CPU tensor operation returned 14; the trial passed; the
   embedder served again with the same similarities.
4. **Repair.** `torch/version.py` was truncated. The trial and serving were
   both refused with "Torch runtime identity check failed: its Torch no longer
   imports as the version that was installed. Remove this version and install
   it again to repair it". The selected version was removed, reinstalled
   (168–225 s), selected again and served again.

Every session shut down gracefully and the root was cleaned. On macOS the
probe's `mps_tensor` capability **passed** (Metal is available on the hosted
macOS 15 arm64 runner); serving there ran on the CPU.

Retained per OS: `acceptance.json` (harness result) and `probe-results.json`
(install-time probe). The full artifacts (`torch-native-Linux`,
`torch-native-macOS`, `torch-native-Windows`) are attached to the runs.
