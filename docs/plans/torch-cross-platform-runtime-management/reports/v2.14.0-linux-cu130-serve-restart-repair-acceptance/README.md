# Torch v2.14.0 cu130 on Linux: install, serve on CUDA, restart, repair

Local run on 2026-12-01 under the shared GPU lock (`gpu.sh`). Host: Linux
x86_64, NVIDIA GeForce RTX 5090 Laptop GPU, driver 595.84 (reports CUDA 13).
The backend was a debug `pumas-rpc` built from branch
`feat/torch-cross-platform-acceptance` at the content of `0ed82361`, with the
resolver torchvision fix and without the later declarations-reactor fix. The
command was:

```text
torch-managed-python-acceptance.py <pumas-rpc dir> --build cu130 --device gpu \
  --host-driver present --native-tests --evidence-dir <dir>
```

The launcher root was disposable and on the data drive. The model was
downloaded through Pumas into that root, not the shared library.

## Result: passed

| Step | Observation |
| --- | --- |
| Host-driver answer | A `cu130` selection was admitted: the driver reports CUDA 13, which covers `cu130` |
| Install from scratch | Managed CPython 3.14.7. 94 hashed artifacts: `torch 2.14.0+cu130` and `torchvision 0.29.1+cu130` from the official cu130 index (PyPI's newer 0.29.2 was passed over); text, image and audio all resolved |
| Probe | `cuda_tensor` passed; core and sidecar checks passed |
| Serve (session 1) | all-MiniLM-L6-v2, downloaded through Pumas, served by the Torch sidecar with `device_mode: gpu` (CUDA device 0): 384-dim normalized embeddings, cosine 0.655 for the paraphrase and −0.071 for the unrelated sentence; unloaded |
| Restart (session 2) | Persisted selection, profile and interpreter identity; CPU tensor check `14`; trial passed; served again on the GPU with the same similarities |
| Repair (session 3) | Truncated `torch/version.py`. The trial was refused with "Torch runtime identity check failed: its Torch no longer imports as the version that was installed. Remove this version and install it again to repair it", and serving was refused too. The selected version was removed and reinstalled (1323 s, mostly CUDA wheel downloads), selected again, and served on the GPU |
| `torch-server/tests_native` | Ran in the repaired CUDA runtime: 7 tests, OK, 1 skipped (Nunchaku boundary: the optional extra is not installed) |
| Shutdown | Graceful in all three sessions; root cleaned |

## Files

- [acceptance.json](acceptance.json): the harness result. Local paths are
  replaced with `<scratch>`/`<repo>`.
- [resolution.json](resolution.json): the 94 locked artifacts with URLs and
  SHA-256.
- [probe-results.json](probe-results.json): the install-time probe.
- [native-sidecar-tests.txt](native-sidecar-tests.txt): tail of the
  `tests_native` run.
