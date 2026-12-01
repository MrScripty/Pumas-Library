# Execution ledger: rerankers and embedders

## M0 acquisition (through Pumas RPC only)

| Purpose | Repo | Files | Size | Status |
| --- | --- | --- | --- | --- |
| LFM3 (resume) | LiquidAI/LFM3-Omni-2B-GGUF | `LFM3-Omni-2B-Q4_K_M.gguf`, `mmproj-LFM3-Omni-2B-Q8_0.gguf` | 1.6 GB | pending |
| LFM3 (resume) | LiquidAI/LFM3-VL-2B-GGUF | `LFM3-VL-2B-Q4_K_M.gguf`, `mmproj-LFM3-VL-2B-Q8_0.gguf` | 1.3 GB | pending |
| LFM3 (resume) | LiquidAI/d1-2B-GGUF | `d1-2B-Q8_0.gguf`, `mmproj-d1-2B-Q8_0.gguf` | 2.1 GB | pending |
| LFM3 (resume) | LiquidAI/d1-Omni-2B-GGUF | `d1-Omni-2B-Q8_0.gguf`, `mmproj-d1-Omni-2B-Q8_0.gguf` | 2.2 GB | pending |
| LFM3 | LiquidAI/LFM3-1.7B-GGUF | `LFM3-1.7B-Q4_K_M.gguf` | 1.1 GB | pending |
| Qwen3-Reranker-4B (has a head) | Voodisss/Qwen3-Reranker-4B-GGUF-llama_cpp | `Qwen3-Reranker-4B-Q4_K_M.gguf` | 2.5 GB | pending |
| A1 subject (headless) | mradermacher/Qwen3-Reranker-0.6B-GGUF | `Qwen3-Reranker-0.6B.Q8_0.gguf` | 0.64 GB | pending |
| A1 oracle, Torch | Qwen/Qwen3-Reranker-0.6B | full package | 1.2 GB | pending |
| zerank-2 (headless) | mradermacher/zerank-2-GGUF | `zerank-2.Q4_K_M.gguf` | 2.5 GB | pending |
| bge-reranker, llama.cpp | gpustack/bge-reranker-v2-m3-GGUF | `bge-reranker-v2-m3-Q8_0.gguf` | 0.64 GB | pending |
| bge-reranker, ONNX | onnx-community/bge-reranker-v2-m3-ONNX | `onnx/model_int8.onnx`, tokenizer, config | 0.6 GB | pending |
| bge-reranker, oracle and Torch | BAAI/bge-reranker-v2-m3 | full package | 2.3 GB | pending |
| harrier, Torch and oracle | microsoft/harrier-oss-v1-270m | full package | 0.57 GB | pending |
| harrier, llama.cpp | mykor/harrier-oss-v1-270m-GGUF | `harrier-oss-v1-270M-Q8_0.gguf` | 0.29 GB | pending |
| harrier, ONNX | onnx-community/harrier-oss-v1-270m-ONNX | `onnx/model_fp16.onnx` (+ data), tokenizer, config | 0.6 GB | pending |
| Prism-0.8B contract files | infgrad/Prism-Qwen3.5-Reranker-0.8B | `modules.json`, `config_sentence_transformers.json`, `sentence_bert_config.json` | KB | pending |

Free space before M0: `/media/jeremy/OrangeCream` 76 GB.

### M0 notes (2026-11-09)

- Sixteen concurrent downloads at about 4 MB/s total; at 21:49Z every
  in-flight resume was refused with `HTTP continuation representation or
  resource changed` (signed CDN redirect changed). Single resumes succeed; a
  queue keeps four active. Full-repo downloads with non-LFS files
  (`Qwen/Qwen3-Reranker-0.6B`, `BAAI/bge-reranker-v2-m3`) cannot resume
  (no receipt for partial non-LFS files) and are restarted after deleting the
  partial package once no download holds the library.
- `gpustack/bge-reranker-v2-m3-GGUF` and its ONNX/safetensors siblings were
  classified `decision` (HF `text-classification`, `*ForSequenceClassification`):
  M4 classification fix.
- `mykor/harrier-oss-v1-270m-GGUF` declares `gemma3.pooling_type = 3` (last
  token); llama.cpp uses it without a `--pooling` flag. Its record has no
  `base_model`.

## M1 structural evidence

Derivation script on `mradermacher/Qwen3-Reranker-0.6B-GGUF` Q8_0 (headless)
with the `LogitScore` contract of `Qwen/Qwen3-Reranker-0.6B` (true 9693
`yes`, false 2152 `no`, its `chat_template.jinja`), compared with
`ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF` (head from llama.cpp's converter):

| Property | Derived | ggml-org |
| --- | --- | --- |
| `cls.output.weight` rows | F32, cosine 1.0 and max abs diff 0.0 vs dequantized reference | Q8_0 |
| `qwen3.pooling_type` | 4 (rank) | 4 |
| classifier labels | `yes`, `no` | `yes`, `no` |
| `tokenizer.chat_template.rerank` | identical bytes | converter's hard-coded template |

This is structural evidence; A1's score agreement with sentence-transformers
remains pending the reference safetensors and a served session.

## Live evidence (2026-11-10, pumas-rpc from this branch)

- **Download resumes:** root cause of the mass `HTTP continuation
  representation or resource changed` failures: Hugging Face's CDN
  (`us.aws.cdn.hf.co/xet-bridge-us`, CloudFront-signed) returns the same query
  parameters in a different order on each redirect. Fixed by comparing retained
  parameters as a sorted multiset (PR #126; also on this branch). No recurrence
  after restart.
- **Declaration resolution:** `resolve_model_declarations` on
  `mradermacher/Qwen3-Reranker-0.6B-GGUF` searched the repository (no
  `modules.json`), then its card's base model `Qwen/Qwen3-Reranker-0.6B` at
  `e61197ed…`. It recorded `CrossEncoder`, `LogitScore` true 9693 `yes`, false
  2152 `no`, activation Identity, and the 741-character template. This needed
  two fixes found live: base model from `model_card`, and declaration files
  fetched without the API client's 30 s total timeout.
- **Conversion through Pumas:** `setup` → `check_conversion_environment` ready
  (jinja2 probe) → `start_model_conversion` `gguf_to_ranking_gguf` →
  completed. 311 tensors; output `…-ranking`, `model_type` reranker,
  `pipeline_tag` text-ranking, declarations inherited.
- **Serving and rerank:** served on llama.cpp b12099 (dedicated, GPU).
  `/v1/served-models` reports `rerank` available and `text_embedding`
  `model_task_mismatch`. Typed `rerank` on two queries × eight documents
  ranks relevant documents first (for example 0.9999 / 0.9751 / 0.8437 for the
  three boiling-point passages vs ≤0.0004 for unrelated ones).
- **Still pending:**
  - A1 numeric agreement with sentence-transformers. The reference
    safetensors are still downloading.
  - The ggml-org comparison run. Serving that older entry is refused with
    `conflict` while downloads hold the library.
- **Library resilience (found live):** one record with
  `dependency_bindings: null` (`audio/lfm3/lfm3-audio-2b-gguf`, a copy-import
  from 2026-11-07) failed `get_models`, so the desktop showed "Library
  unavailable". The catalog now leaves such records out and lists them in
  `unavailable_records` with the reason. After the fix the live library
  loads 112 models. Two records are reported: that one and
  `reranker/qwen3/qwen3-reranker-0_6b-q8_0-gguf`. Both are copied
  publications that never acknowledged a Ready index; Pumas refuses to
  reclassify them and has no recovery API for them.
- **Derived 4B head:** `qwen3-reranker-4b-gguf` (QuantFactory, Q8_0) had no
  ranking head and its card names no base model, so
  `resolve_model_declarations` with `repo_id` `Qwen/Qwen3-Reranker-4B`
  recorded the declarations (at `22e68366…`; yes 9693, no 2152, Identity).
  `gguf_to_ranking_gguf` completed, and the output served on llama.cpp
  ranks the oracle pairs in the expected order (top document 0.996 and 0.997;
  unrelated documents ≤0.03). Results are in `scratchpad/oracle/derived_4b.json`.
- **Found live: derived models were hidden.** A derived model inherited its
  source's `repo_id` and quant, so duplicate-artifact grouping folded it into
  its source and `get_models` never listed it. Fixed on this branch.
- **Sweep of refusals** (`validate_model_serving_config`, complete packages):
  every embedding GGUF, the bge GGUF, Prism, and the Torch safetensors pass.
  Refused with a reason: reranker GGUFs without a ranking head
  (`CLM-v0.1-8B-GGUF` has no sentence-transformers package in its lineage
  (`czl/CLM-v0.1-8B-GGUF`, `Contrastive-LM/CLM-v0.1-8B`), so no head can be
  derived).
- **ONNX live (nomic-embed-text-v1.5 ONNX, CPU profile `onnx-text-live`):**
  declarations resolved from `nomic-ai/nomic-embed-text-v1.5@e9b67630`
  (mean pooling, no Normalize, max_seq_length 8192). `serve_model` failed
  with a bare "could not load". The cause, found by loading the same
  package through `OnnxRuntimeSession::load`, was `config.json`'s differing
  `max_position_embeddings` (2048) and `n_positions` (8192). Both are fixed
  on this branch: the smaller limit applies, and load refusals carry their
  reason. The loader then embeds with ONNX Runtime 1.24.2. A dev backend
  needs `ORT_DYLIB_PATH`; packaged builds ship the library.
- **Library errors fixed (2026-11-10, user report):**
  - **Two stranded copy-imports.** The cause was a metadata refresh that
    overlapped the import's hash pass, so the final index commit conflicted.
    Fixed on this branch (ADR 0008). Running `finish_retained_import` on them
    still refused: their receipts recorded device 259:6, and the NVMe
    partition is 259:8 since the 11-09 reboot (Linux file identity is
    `st_dev` plus inode). Their payloads hashed equal to their receipts. They
    were deleted and re-imported from their own files through Pumas, and the
    catalog now shows 116 models and no `unavailable_records`. Moving Linux
    identity to the filesystem's stable ID is a separate, later change.
  - **Five LFM3 downloads in error with no reason.** The reason was not
    persisted (fixed; records from before the fix now say so), and they had
    failed on the HF CDN query reordering (#126). All were resumed.
  - **The Torch v2.15.0 install failed** with "exceeded the installation
    deadline" (a flat one hour per stage) while still downloading at about
    80 KB/s. A stage now fails only after 30 minutes without bytes or log
    output. The install was restarted.
  - **Registry row left behind on a graceful shutdown.** The failed install
    remained an owned-task error, so shutdown was "incomplete" and the row
    stayed. I removed it by hand after a backup (`registry-backup-2026-11-10b.db`).
    Telling a failure whose effects were settled from one whose effects were
    not needs a typed installer error; that is still open.
- **Open items closed (2026-11-10):**
  - **Linux volume identity** is now the filesystem UUID from udev by-uuid,
    with the device number as fallback. Records that hold a device number are
    translated when read. Pinned and legacy-record tests pass.
  - **A failed Torch install no longer fails shutdown or keeps the registry
    row.** A test extending `torch_direct_install_enters_stage…` asserts that
    shutdown succeeds after a failed install. It failed before the change.
    The native-install custody gate is unchanged.
  - **Torch text serving on v2.14.0** is refused with the capability reason.
    That runtime carries the sidecar copy from before the text routes, so the
    checks wait for the v2.15.0 install. The changelog no longer mentions a
    "repair" operation, because none exists.
  - **Pending live check after the next restart:** in-flight downloads keep
    their custody under the new volume IDs, and a graceful shutdown removes
    the registry row.
- **A1 (2026-11-12): pass.** Qwen/Qwen3-Reranker-0.6B safetensors completed.
  On the oracle pairs, the head derived from the headless mradermacher
  Q8_0 GGUF agrees with sentence-transformers CrossEncoder (bf16, local
  package) to within 0.24 in logit space (l_yes − l_no), in the same order
  on every pair. Script: `scratchpad/oracle/a1_compare.py`.
- **zerank-2 (A2, partial).** Its declarations come from
  `zeroentropy/zerank-2-reranker@5eae30d5`: true token "Yes" 9454, no false
  token, Identity. `gguf_to_ranking_gguf` completed on the Q4_K_M GGUF. On the
  card's pairs ("What is 2+2?" against "4" and against "The answer is
  definitely 1 million"), the derived head gives logits 4.42 and −4.46. The
  card's bf16 values are 5.41 and −4.50. The order is correct, and the
  negative pair is within 0.04. The positive pair is 1.0 low, which is
  plausibly Q4_K_M quantization, but that has not been confirmed: the bf16
  package exceeds the 4 GB testing limit. The true-token-only half of A2
  (the 0.6B against sentence-transformers) is still pending.
- **Network outage (2026-11-11/12).** DNS failed for download-r2.pytorch.org
  and the Torch v2.15.0 install stopped at 415/540 MB ("incomplete-download");
  it was restarted. Model downloads continued.
- **Torch v2.15.0 (2026-11-12): installed, active and default.** It ships
  Transformers 5.22.2 and torch 2.15.0+cu134.
  - **Prism-0.8B, served:** card pairs give 0.867 and 0.294. Sentence-
    transformers in the same runtime gives identical values (parity script:
    difference 0.0), and fp32 gives 0.874 and 0.309. The card's 0.98/0.01
    comes from its CrossEncoder example, which loads
    `infgrad/Prism-Qwen3.5-Reranker-4B`, the 4B sibling. Pumas matches the
    reference library for the 0.8B. Batching moves the first pair slightly
    (0.881 alone vs 0.867 batched): Qwen3.5 linear attention runs on the
    reference implementation without causal_conv1d or flash-linear-attention.
    That matches sentence-transformers' batched output.
  - **Qwen3-Reranker-0.6B, served:** within bf16 of sentence-transformers
    (8.69 vs 8.75 …), same order on every pair.
  - **bge-reranker-v2-m3 (loader parity in v2.15.0):** identical to
    sentence-transformers CrossEncoder (difference 0.0). harrier-270m:
    cosine 1.001 against SentenceTransformer, because bf16 normalization
    leaves norms slightly off 1. Serving both was blocked by the sidecar's
    128-character model-name limit, fixed in `99a1f4ba`; the installed v2.15.0
    still carried the old sidecar copy.
  - **bge and harrier served on Torch (2026-11-12, v2.15.0 reinstalled through
    Pumas with the `flux2` adapter from the local pip cache):** bge gateway
    scores equal the in-process loader (difference 0.0); harrier gateway
    embeddings have cosine 1.0 against it (640 dimensions). The first
    reinstall used the default `none` adapter and lacked Transformers. Its
    refusal named a "Transformers adapter", which does not exist, so the
    message needs to name the adapters that do. A separate PR makes runtimes
    run the sidecar shipped with Pumas, so sidecar fixes stop requiring a
    reinstall.
  - **Declarations, found live and fixed in `d5969a20`:** named
    `pooling_mode` (EmbeddingGemma 2, Qwen3-VL-Embedding), and lineage search
    past a partial package (local Qwen3-Embedding-0.6B).
  - **ONNX model IDs** were also capped at 128 bytes (harrier and bge ONNX);
    fixed in `b14bcc6f`.
- **Disk:** the library drive reached 0 bytes free from build output. My
  worktree's target was 79 GB, 52 GB of it incremental cache, which I removed.
  The main checkout's `rust/target` is 317 GB and `worktrees/integration` is
  48 GB; neither is mine.
- **Cross-runtime checks (2026-11-12), against the Torch references:**
  - harrier GGUF (llama.cpp): cosine 0.9993–0.9998.
  - harrier ONNX (fp16, pre-pooled `sentence_embedding`): cosine ≥ 0.9995
    once pooled outputs are read (`f402c09c`).
  - bge ONNX (INT8): same order on both oracle sets, within about 0.5 logit.
  - bge GGUF (Q8_0): same order except one near-tie (−3.30/−3.56 vs Torch
    −3.29/−3.08).
  - Voodisss Qwen3-Reranker-4B Q4_K_M (its own head): matches the derived 4B
    Q8_0 head; the only order difference is a 0.019 vs 0.018 near-tie.
- **LFM3 / modality primitives S4:** see the modality-primitives plan. All
  four remaining models pass their live checks.
- **Library change by the user:** five Qwen3.5/3.6 GGUFs were deleted
  through Pumas at 08:11–08:13 to free disk space (user-confirmed).

## Acceptance run (2026-12-01)

### Reconciliation

All the work above is on `main`, through PR #127 (`feat/rerank-embed-runtimes`,
head `7ba04b78`, merged 2026-11-12T22:12Z). `d5969a20`, `b14bcc6f`, `f402c09c`
and `99a1f4ba` are ancestors of `main`. The removed `rerank-embed` worktree was
detached at `e31d5f75`, the merge of PR #152 on `main`. No local or remote
branch holds unmerged commits for this plan.

The old scratchpad oracle scripts (`scratchpad/oracle/*`) were lost with their
session. The scripts were rewritten and are kept in
[reports/oracle](reports/oracle/).

### Environment

- Pumas 0.8.0 (the installed desktop build; its owner was attached, not
  restarted). llama.cpp b12099+cuda-12. Torch v2.15.0 (torch 2.15.0+cu134,
  Transformers 5.22.2) running the sidecar that ships with Pumas.
- RTX 5090 Laptop, driver 595.84.
- Each GPU session ran under the GPU lock. Each served model was unserved, and
  its profile was stopped afterwards.

### Procedure

Run the scripts from a checkout. `paths.sh` and `paths.py` resolve the
launcher root (`PUMAS_ROOT`, by default the checkout), the results directory
(`ORACLE_RESULTS`, by default `reports/results`) and a git-ignored scratch
directory (`ORACLE_WORK`) for the oracle venv and derived GGUFs. `compare`
refuses a subject that is missing a set, a score or a vector.

1. `run_references.sh` builds the oracle: sentence-transformers 6.3.0 in fp32
   on CUDA, run on each local package. It uses a separate venv layered on the
   Torch v2.15.0 site-packages, so the subject's own code is not part of the
   reference. To build that venv, create `$ORACLE_WORK/venv` with the Torch
   install's managed Python and add a `.pth` file naming the v2.15.0
   site-packages. Then run `pip install --no-deps sentence-transformers` and
   `pip install scipy scikit-learn`. Prism's three sentence-transformers config files (KB) come from
   `infgrad/Prism-Qwen3.5-Reranker-0.8B@c6072978`, the revision Pumas recorded
   its declarations from.
2. `run_subjects.sh` serves each subject through `serve_model`, runs the same
   inputs through `POST /v1/model-operations`, then calls `unserve_model` and
   `stop_runtime_profile`. For ONNX, pass `--launch-profile` with
   `--provider onnx_runtime --profile-id onnx-text-live --device-mode cpu`.
3. `compare_all.sh` compares the results in logit space. Sigmoid outputs are
   converted back: ×4 for the scaled one-token head. Embeddings are compared
   by cosine.

The inputs are four rerank sets (a boiling-point query with 8 documents, a
Red Planet query with 6, zerank-2's card pair and Prism's card pair) and six
embedding texts in English, German, Japanese and a 40-sentence passage.

### Results

| Claim | Subject (runtime) | Result |
| --- | --- | --- |
| A1 | derived 0.6B head, Q8_0 (llama.cpp via Pumas) | max \|Δ\| 0.255. Two inversions, both pairs whose reference scores are ≤ 0.146 apart |
| A2 | 0.6B one-token head, scaled, derived by this branch's script (llama-server b12099 directly) | max \|Δ\| 0.326 over reference logits up to 21.3. One inversion, a pair 0.036 apart |
| A2 | zerank-2 Q4_K_M, derived head from 2026-11-12 (Pumas) | card pair 4.42 / −4.46, correct order. Three relevant passages tie at 0.99999988 (= 1 − 2⁻²³) |
| A2 | zerank-2 Q4_K_M, scaled head (llama-server directly) | card pair 4.42 / −4.46. The tied passages now score 15.66, 16.22 and 15.66, distinct |
| A2 | zerank-2 Q8_0, downloaded through Pumas today, scaled head (llama-server directly) | card pair 5.23 / −4.46 against the card's bf16 5.41 / −4.50. Q4_K_M's 1.0 shortfall on the positive pair is therefore quantization |
| A3 | Qwen3-Reranker-0.6B (Torch via Pumas, bf16) | max \|Δ\| 0.281. One inversion, a pair 0.045 apart |
| A3 | bge-reranker-v2-m3 (Torch via Pumas) | identical to the reference (Δ 0.0) |
| A3 | Prism-0.8B (Torch via Pumas, Sigmoid declared) | max \|Δ\| 0.106, same order everywhere |
| A4 | harrier GGUF Q8_0 (llama.cpp via Pumas) | cosine ≥ 0.99965, 640 dimensions |
| A4 | harrier safetensors (Torch via Pumas) | cosine ≥ 0.99994 |
| A5 | bge GGUF Q8_0 (llama.cpp via Pumas) | max \|Δ\| 0.49. Two inversions, pairs ≤ 0.112 apart |
| A4, A5 | ONNX | blocked: see below |

The A3 criterion was corrected. The Prism card's 0.98/0.01 is produced with
`infgrad/Prism-Qwen3.5-Reranker-4B`. The 0.8B package gives 0.889/0.192 on
that pair, both in sentence-transformers fp32 and through Pumas.

The Qwen3-Reranker-4B heads were also served for comparison. The derived Q8_0
head and Voodisss' own Q4_K_M head order every set the same way. Their largest
logit difference is 1.5, on the "2+2" pair, where both scores are negative.

**Finding: one-token heads saturate.** llama.cpp computes rank pooling's
softmax in float32. `σ(ℓ_true)` therefore rounds to 0.99999988 once ℓ_true
passes about 16. Relevant documents for zerank-2 reach that, and so does the
0.6B `yes` logit (20–21), so those documents tie. Fixed in `e7ef82ce`: the
true row is scaled by ¼, and ADR 0006 is amended (decision pending owner).

### A6 sweep

`validate_model_serving_config` was run on all 29 rerank and embedding
records, then every record that passed was served
([reports/results/a6.json](reports/results/a6.json)).

- **Served, with an operation answered (18).**
  - llama.cpp:
    - rerank: bge GGUF; derived 0.6B, zerank-2 and 4B heads; Voodisss 4B;
      ggml-org Qwen3-Reranker-0.6B Q8_0;
    - embed: harrier GGUF; EmbeddingGemma 2 (768 dimensions); Qwen3-Embedding
      0.6B, 4B, 8B Q4_K_M and 8B Q8 (1024, 2560, 4096 and 4096 dimensions).
  - Torch:
    - rerank: bge, Qwen3-Reranker-0.6B, Prism-0.8B;
    - embed: harrier, Qwen3-Embedding-0.6B, Qwen3-VL-Embedding-2B (4.27 GB,
      2048 dimensions).
- **Refused at validation with a reason.**
  - Headless reranker GGUFs: the mradermacher 0.6B, zerank-2 Q4_K_M,
    QuantFactory 4B and CLM-v0.1-8B. Reason: "no ranking head
    (cls.output.weight) … derive one with the gguf_to_ranking_gguf conversion".
  - Two partial records: "model has no executable primary artifact".
  - Three ONNX packages: "selected runtime profile is not running". Launching
    the profile refuses with "No ONNX Runtime version is installed and active".
- **Refused at load.** The two NVFP4 `compressed-tensors` packages, both over
  4 GB. On 0.8.0 the reason is generic: "Torch runtime failed to load model;
  inspect its log". The log shows that `compressed-tensors>=0.15.0` is
  missing. Fixed in `b83e6d3b`. This branch's sidecar, run standalone in the
  v2.15.0 runtime, answers both loads with 400 `model_rejected`: "its weights
  are quantized with 'compressed-tensors' (nvfp4-pack-quantized), and this
  Torch install does not include the package Transformers needs to load that
  format". Pumas already maps `model_rejected` into the serving reason.

### A7

On this branch:

- `cargo test -p pumas-rpc --bin pumas-rpc -- model_operations openai_gateway serving`: 195 passed.
- `cargo test -p pumas-library --lib -- onnx_runtime conversion declarations`: 222 passed.
- `cargo test -p pumas-rpc --bin pumas-rpc serving_torch`: 7 passed, including
  the new refusal test.
- `cargo clippy -p pumas-rpc --bin pumas-rpc -- -D warnings`, and
  `cargo fmt --check`.
- The ranking-head script tests (15) and the Torch sidecar tests (226) pass,
  and ruff passes.

No wire type changed. The one-token score scale is the only new behaviour,
and it applies only to heads derived from now on.

### A8

All five models are in the library and `complete`, each recorded with its
Hugging Face `download_url` and selected files:

- LFM3-1.7B: Q4_K_M;
- LFM3-Omni-2B: Q4_K_M with its Q8_0 mmproj;
- LFM3-VL-2B: Q4_K_M with its Q8_0 mmproj;
- d1-2B: Q8_0 with its mmproj;
- d1-Omni-2B: Q8_0 with its mmproj.

Their live checks are in the modality primitives plan (S4, 2026-11-12).

### Library changes

- Added `mradermacher/zerank-2-GGUF` `zerank-2.Q8_0.gguf` (4.28 GB) through
  Pumas. It has no head yet: a derivation through the installed 0.8.0 would
  write the unscaled layout. Derive it after this branch ships.
- The heads derived for A2 and the zerank-2 checks were written to a scratch
  directory outside the library and deleted afterwards.

### ONNX blocker

`api.github.com/repos/microsoft/onnxruntime` returns 404, and so does the
github.com page. Pumas 0.8.0's `get_available_versions` for `onnx-runtime`
fails with "GitHub API returned 404 Not Found", and no ONNX Runtime version is
installed. The ONNX evidence from 2026-11-12 was taken before ONNX moved to a
host process (ADR 0009) and before `e3808864`, so it does not count as
acceptance. The coordinator assigned a NuGet/PyPI source for ONNX Runtime to
another agent.

## ONNX acceptance (2026-12-01, after #186)

#186 made ONNX Runtime installable again: Microsoft's PyPI wheels and CUDA
feeds, with GitHub as a fallback. The installed 0.8.0 GUI owner still has the
old behaviour, so this check did not use it. It ran this branch's `pumas-rpc`,
rebased on `main` at `b6b08a5a` (debug build, through `build-slot.sh`), against
a scratch launcher root. The real library was never opened as an owner. The
scripts are `stage.sh`, `setup_scratch.py` and `session.sh` in
[reports/oracle](reports/oracle/).

1. `stage.sh` copied the needed files read-only from the real library into
   the scratch library:
   - harrier ONNX: `config.json`, the tokenizer files, and
     `onnx/model_fp16.onnx` with its `.onnx_data`;
   - bge ONNX: `config.json`, the tokenizer files and
     `onnx/model_int8.onnx`.
2. Then everything went through Pumas RPC:
   - `import_model_in_place` for both packages.
   - `resolve_model_declarations` for harrier, from
     `microsoft/harrier-oss-v1-270m@31de22b6`: last-token pooling and
     Normalize.
   - `get_available_versions` listed 42 builds. `install_version
     v1.32.0+cpu` installed `onnxruntime-1.32.0-cp314-cp314t-manylinux_2_28_x86_64.whl`
     (sha256 `b224d11c…`).
   - A CPU `onnx_serve` profile pinned to that version was launched. Each
     model was served, ran the oracle inputs through
     `/v1/model-operations`, was unserved, and the profile was stopped. The
     owner then shut down cleanly.
3. The precisions were chosen per the ONNX agent's finding:
   - harrier runs on CPU. Its fp16 graph gives NaN on CUDA, and plain
     `onnxruntime-gpu` 1.32 does the same. The library copy has no fp32
     `model.onnx` graph.
   - bge uses its int8 graph, the only usable one in the library copy.

| Claim | Subject | Result |
| --- | --- | --- |
| A4 | harrier ONNX fp16, CPU (Pumas, ONNX Runtime 1.32.0) | cosine 1.0000 on all six inputs (≥ 0.99999 to five places), 640 dimensions |
| A5 | bge ONNX int8, CPU | max \|Δ\| 0.419. Two inversions, pairs ≤ 0.112 apart |

With this, A4 and A5 are satisfied, and so is every claim in the plan.

**Non-finite embeddings (fixed in `e0aec8fb`).** The ONNX agent saw
harrier's fp16 NaN reach callers as 502 "The ONNX provider could not
complete the request". The NaN became `null` in the host's JSON, which the
parent rejected as malformed. The session now refuses non-finite embeddings
with a Pumas-authored reason that names the input and suggests the CPU or
another precision. The gateway shows that reason, still as a 502. Unit tests
cover the check and the gateway projection. A live CUDA rerun was not done;
it would need the 2 GB CUDA build of ONNX Runtime.

Checks on the rebased branch:

- `cargo test -p pumas-library --lib -- onnx_runtime`: 65 passed.
- `cargo test -p pumas-rpc --bin pumas-rpc -- openai_gateway_onnx serving_onnx model_operations serving_torch`: 113 passed.
- `cargo clippy -p pumas-library -p pumas-rpc --all-targets -- -D warnings`: clean.

## Commits

| Commit | Change |
| --- | --- |
| #127 (`7ba04b78`) | M0–M4 source: derived heads, Torch and ONNX text serving, declarations, sweep fixes |
| `1b19079b` | One-token ranking heads scaled by ¼ (ADR 0006 amendment) |
| `16197f2f` | Torch text refusals name an existing remedy; quantized packages refused with their method |
| `e0aec8fb` | ONNX non-finite embeddings refused with the reason |
| `06c60f0c`, `baf34d7f`, `8c88e8b8` | Plan reconciliation, oracle scripts and references |
