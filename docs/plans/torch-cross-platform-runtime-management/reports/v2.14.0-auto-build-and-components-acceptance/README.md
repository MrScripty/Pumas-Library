# Automatic builds, compressed-tensors and image components (PR #201)

## Hosted `torch-native-e2e`, installing with `build=auto`

Dispatch run [46767347975](https://github.com/MrScripty/Pumas-Library/actions/runs/46767347975)
on `a15b0794` passed all three sessions (install and serve, restart, repair)
on every target:

| OS | Automatic plan from the preview | Installed | compressed-tensors / sdnq / av | Embedder cosine (paraphrase, unrelated) |
| --- | --- | --- | --- | --- |
| Linux x86_64 (ubuntu-24.04) | `["cpu"]`, `driverState: missing`, reason names the missing driver and links https://www.nvidia.com/en-us/drivers/ | `cpu` | 0.20.1 / 0.3.0 / 19.0.2 | 0.655, −0.071 |
| Windows x86_64 (windows-2025) | `["cpu"]`, `driverState: missing`, same reason and link | `cpu` | 0.20.1 / 0.3.0 / 19.0.2 | 0.655, −0.071 |
| macOS arm64 (macos-15) | `["cpu"]`, reason: CUDA builds are not published for macOS, Torch uses Metal (MPS) | `cpu` | 0.20.1 / 0.3.0 / 19.0.2 | 0.655, −0.071 |

After #201 was rebased onto main (which by then included #189 and #188),
dispatch run [46794269862](https://github.com/MrScripty/Pumas-Library/actions/runs/46794269862)
on `62d7a7ad` passed `torch-native-e2e` on all three targets again. In that
run, "Headless without inference plugins" failed in two `acquired_gguf_vision`
import tests; the same job passed in the pull-request run on the same commit
(46794269262).

On every OS the text modality's import probe (which imports
`compressed_tensors`) passed, and `sdnq_backend` and `video_io` imported. No
package was left out (`omitted_packages: {}`). Retained per OS:
`acceptance.json` and `probe-results.json`.

## Local Linux GPU: automatic CUDA and an NVFP4 embedder

The host has an RTX 5090 Laptop GPU and driver 595.84, which reports CUDA 13.2. The run held the GPU lock and used a disposable launcher root.

- The automatic preview planned `["cu134", "cu132", "cu130", "cu129", "cpu"]`.
  The official index has no Torch 2.14.0 `cu134` wheel, so the install moved
  on to `cu132` and installed `torch 2.14.0+cu132`, `torchvision
  0.29.2+cu132`, `transformers 5.25.0`, `compressed-tensors 0.20.1`,
  `sdnq 0.3.0` and `av 19.0.2`. Probe: `cuda_tensor` passed; text, image,
  `sdnq_backend` and `video_io` imported.
- `alexliap/Qwen3-Embedding-8B-NVFP4` (`compressed-tensors`,
  `nvfp4-pack-quantized`) is a copy of the library package's model files.
  The sidecar's own loader (`loaders/text_encoder_loader.load_text_encoder`)
  loaded it on `cuda:0` in the Pumas-installed runtime's interpreter. Before
  this change, Transformers lacked its quantization backend here.
  - Load took 8.1 s, with at most 4.83 GiB allocated on the GPU.
  - Embeddings had 4096 dimensions and were all finite.
  - Cosine was 0.864 for the paraphrase pair and 0.597 for the unrelated pair.
  - The sidecar used its default mean pooling, because this package records
    no sentence-transformers declarations; Qwen3-Embedding's own pooling is
    the last token.
- Serving it through Pumas's own import path was blocked by two import
  issues outside this PR (XP-19 in the plan's issues):
  - A copy import renames `model.safetensors.index.json` to
    `model_safetensors_index.json`, so Transformers cannot find the shards.
  - An in-place import of a directory outside the library is refused with
    "download recovery path is outside its verified filesystem authority".
