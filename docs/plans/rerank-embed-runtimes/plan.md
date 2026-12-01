# Plan: Rerankers and embedders across llama.cpp, ONNX and PyTorch

**Plan status:** `Verifying` (2026-12-01)

**Current phase:** final acceptance. The source for M0–M4 is on `main` (PR #127)
and this plan's branch adds the acceptance fixes. Every claim except the ONNX
halves of A4 and A5 is satisfied.

**Next slice:** the ONNX evidence for A4 and A5. Once ONNX Runtime can be
installed through Pumas again (see Blockers), install it and launch
`onnx-text-live`. Then run the oracle's `pumas` step for the harrier ONNX and
bge ONNX packages. Compare the results with the committed references
(`reports/results/ref-harrier.json` and `ref-bge.json`; procedure in the
[ledger](execution-ledger.md#procedure)). Retire this plan after that.

**Acceptance status:** `blocked`. A4 and A5 cannot run their ONNX half.

**Execution ledger:** [execution-ledger.md](execution-ledger.md)

**Decision:** [ADR 0006](../../adr/0006-derived-ranking-heads.md) (ranking
heads; amended 2026-12-01).

## Objective

Consumers (phased-memory, Pantograph, Pumas-Playground) can run these models
through the typed `rerank` and `text_embedding` operations:

- Qwen3-Reranker-0.6B and 4B, bge-reranker-v2-m3, zerank-2,
  Prism-Qwen3.5-Reranker-0.8B and harrier-oss-v1-270m;
- the rerank and embedding models already in the library.

Each model runs on at least one runtime that suits it. Models over 1B run from
quantized GGUFs. Pumas reads each model's own declarations and holds no
per-model code. The LFM3 and d1 GGUFs are acquired for the modality primitives
plan's S4.

## Reconciliation (2026-12-01)

All work recorded in the ledger is on `main`. PR #127 merged
`feat/rerank-embed-runtimes` (head `7ba04b78`) on 2026-11-12. The ledger's
fixes are ancestors of `main`: `d5969a20`, `b14bcc6f`, `f402c09c` and
`99a1f4ba`. The removed `rerank-embed` worktree was detached at `e31d5f75`,
which is the merge of PR #152 on `main`. No branch holds unmerged commits for
this plan, so nothing needed recovering.

## Objective Acceptance

Tolerances: Q8_0 and bf16 scores may differ from the fp32 sentence-transformers
reference by up to 0.5 in logit space. The order must match except for pairs
whose reference scores are within that 0.5.

| ID | Observable criterion | Kind | Environment | Mode | Status | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| A1 | A head derived from the headless Qwen3-Reranker-0.6B Q8_0 GGUF, served by Pumas on llama.cpp, scores the oracle pairs like sentence-transformers on the original safetensors, within the tolerance. | `system` | `required-real` | `automated` | `satisfied` | Ledger 2026-12-01: max \|Δ\| 0.255; the only inversions are pairs 0.15 apart. |
| A2 | A one-token head derived from the same GGUF matches `LogitScore` with no false token, within the tolerance. zerank-2 with a derived head orders its card pair as the card does and reproduces its logits (5.41 and −4.50) within quantization error. | `system` | `required-real` | `automated` | `satisfied` | Ledger 2026-12-01: max \|Δ\| 0.33 with the scaled head (the unscaled head tied relevant documents). zerank-2 card pair: Q8_0 5.23/−4.46, Q4_K_M 4.42/−4.46. |
| A3 | Prism-0.8B, bge-reranker-v2-m3 and Qwen3-Reranker-0.6B rerank on Torch through Pumas, matching sentence-transformers on the same package within the tolerance. (Replaces "Prism reproduces its card's 0.98/0.01": the card computes that with the 4B model.) | `system` | `required-real` | `automated` | `satisfied` | Ledger 2026-12-01: bge exact, Prism ≤ 0.11, Qwen ≤ 0.28. |
| A4 | harrier-oss-v1-270m embeds on llama.cpp (GGUF), ONNX and Torch, each with cosine ≥ 0.99 against sentence-transformers on the same inputs. | `system` | `required-real` | `automated` | `blocked` | GGUF min 0.99965 and Torch min 0.99994 (2026-12-01). ONNX is blocked: no ONNX Runtime can be installed. |
| A5 | bge-reranker-v2-m3 reranks on llama.cpp (GGUF) and ONNX, within the tolerance of the reference. | `system` | `required-real` | `automated` | `blocked` | GGUF max \|Δ\| 0.49, one inverted pair 0.11 apart (2026-12-01). ONNX is blocked as for A4. |
| A6 | Every rerank and embedding model in the library either serves or reports a specific reason. | `integration` | `representative` | `automated` | `satisfied` | Ledger 2026-12-01: 18 served; every refusal names its cause. The NVFP4 reason is new on this branch. |
| A7 | Existing v1 requests and results are unchanged. The model operations, gateway, serving, ONNX and conversion tests pass. New fields and variants are additive. | `contract` | `simulated` | `automated` | `satisfied` | Ledger 2026-12-01. |
| A8 | The LFM3-1.7B, LFM3-Omni-2B, LFM3-VL-2B, d1-2B and d1-Omni-2B GGUFs are in the library with their projectors, downloaded through Pumas. | `integration` | `required-real` | `manual` | `satisfied` | Ledger 2026-12-01. |

## Scope

### In Scope

- **llama.cpp:** a conversion that derives a ranking head into a new GGUF from
  the model's `LogitScore` contract, and embedder pooling from each model's
  declaration.
- **Torch:** sentence-transformers semantics for embeddings and rerank from
  local packages.
- **ONNX:** declared pooling, external tensor data, primary files inside
  `onnx/`, and cross-encoder rerank.
- Classification of cross-encoders and mislabelled library entries.
- Contract, ADR and changelog updates.

### Out Of Scope

- Prism above 1B on llama.cpp: `qwen35` applies the head in-graph, and rank
  pooling aborts on it.
- Running the CLM-v0.1-8B head stack, which is a separate PyTorch file.
- Testing safetensors packages over 4 GB. This limits what is downloaded for
  testing. Pumas itself has no size limit, and the 4.27 GB Qwen3-VL-Embedding-2B
  already in the library serves.
- Rewriting downloaded artifacts in place, and pinning any runtime version.

## Constraints

- All model files arrive through Pumas download or import.
- Runtimes resolve current versions. A version that worked is evidence, not a
  pin.
- Changes are additive. Every refusal carries its reason. Capabilities are
  discovered.
- The frontend is a projection. Behaviour lives in the backend.

## Binding Decisions

| Decision | Owner | Evidence | Supersedes |
| --- | --- | --- | --- |
| Use a GGUF that already ships a head when a popular one exists. Derive a head only when none does. | Owner (2026-11-09) | Conversation | none |
| Ranking heads are derived from the model's `LogitScore` contract. | ADR 0006 | A1, A2 | none |
| A one-token head serves `σ(ℓ_true / 4)`: the true row is scaled by ¼. | ADR 0006 amendment (2026-12-01, pending owner) | A2 | `σ(ℓ_true)` |
| Qwen3-Reranker-4B uses Voodisss Q4_K_M. zerank-2 uses mradermacher with a derived head. | Owner (2026-11-09) | Conversation | none |
| The QuantFactory Qwen3-Reranker-4B stays refused, with a reason that names the fix. | Owner (2026-11-09) | A6 | none |

## Decisions Pending Owner

1. **One-token head scale.** zerank-2's derived head served `σ(ℓ_true)`.
   llama.cpp's float32 softmax rounds that to 0.99999988 above a logit of
   about 16, so three relevant passages tied. I chose a fixed ¼ scale: it is
   exact in F32, keeps the order, and stays distinct up to a logit of about 64.
   Two-token heads are unchanged. This is reversible: derive the head again.
   The zerank-2 head already in the library keeps the old scale until it is
   derived again.
2. **A3's Prism criterion.** The card's 0.98/0.01 comes from its 4B sibling.
   I replaced it with agreement with sentence-transformers on the 0.8B
   package.
3. **NVFP4 and FP8 packages on Torch.** These packages (`compressed-tensors`)
   now load with a specific refusal instead of an internal error. Serving them
   would mean adding `compressed-tensors` to the Torch text modality, which is
   the Torch-install owner's choice.

## Milestones

| Milestone | Goal | Status |
| --- | --- | --- |
| M0 Acquisition | Test models and LFM3/d1 GGUFs in the library through Pumas | `Accepted` (A8) |
| M1 Derived ranking heads | A1, A2 | `Accepted` |
| M2 Torch sentence-transformers serving | A3, Torch half of A4 | `Accepted` |
| M3 ONNX pooling and cross-encoder rerank | ONNX halves of A4 and A5 | `Verifying` (blocked) |
| M4 llama.cpp embedder pooling, classification, library sweep | GGUF halves of A4 and A5, A6 | `Accepted` |

The remaining M3 evidence writes only to this plan's ledger and reports.

## Blockers

- **ONNX Runtime cannot be installed.** `microsoft/onnxruntime` returns 404 on
  GitHub, so `get_available_versions` for `onnx-runtime` fails and no version
  is installed. A launch of `onnx-text-live` then refuses with "No ONNX Runtime
  version is installed and active". Another agent is adding a NuGet/PyPI
  source to the ONNX Runtime version manager. This plan resumes when that
  lands.

## Re-Plan Triggers

- The ONNX check fails beyond the tolerance.
- The owner rejects the one-token scale.

## Follow-ups

These are outside this plan and have no owner yet:

- Derived models are listed by `get_models` without `format` or `sizeBytes`.
- The library holds two partial records that refuse with "no executable
  primary artifact": the 0-byte Qwen3-Reranker-0.6B `full_repo` and the
  Qwen3-VL-Embedding-8B FP8.
- The harrier ONNX package carries 2 GB of data files for graphs it does not
  include (`model.onnx_data`, `model_q4.onnx_data` and others).
- The Torch audio refusal still says "reinstall or repair it", but no repair
  operation exists (modality and audio owner).
