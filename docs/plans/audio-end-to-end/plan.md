# Plan: Audio end to end (speech to text and text to speech)

**Plan status:** `Verifying`

**Current phase:** A3, review and CI of the pull request (2026-12-01)

**Next slice:** A3: resolve review comments and CI on the PR; then delete
this plan, keeping the pending owner decisions in ADR 0005 or the release
plan.

**Acceptance status:** `partial` (A1–A4 satisfied live and locally; A5
awaits CI on the PR)

**Decisions:** [ADR 0005](../../adr/0005-modality-primitives.md) (speech as
a modality primitive, amended 2026-12-01), [ADR 0007](../../adr/0007-model-declarations.md)
(no per-model code). Contract: [model operations](../../contracts/model-operations-v1.md#speech).

## Objective

Speech recognition and speech synthesis work end to end through Pumas, on
every runtime that can do them, discovered from runtime and model
declarations:

- **STT:** `audio_transcription` runs on llama.cpp models that take audio
  (LFM3-Audio, LFM3-Omni) and on Torch speech-recognition models (Whisper,
  Cohere ASR and any architecture the installed Transformers implements).
- **TTS:** a new `speech_generation` capability produces the audio
  primitive (encoding and sample rate declared in the result) on llama.cpp
  models that declare speech output (LFM3-Audio, LFM3-Omni, through `/tts`)
  and on Torch text-to-waveform models (VITS/MMS and any architecture the
  installed Transformers implements).
- OpenAI-compatible `POST /v1/audio/transcriptions` and `POST /v1/audio/speech`
  routes, and JSON-RPC methods for the desktop, all projected from the typed
  operations.
- Models that cannot serve report `unavailable` with a specific reason.

Before this plan, transcription existed only for Cohere ASR on Torch, through
a family-specific loader, and the installed Torch runtime (installed before
every install carried the audio packages) could not load it: Cohere's
feature extractor needs librosa. llama.cpp audio models could only answer
chat about a clip. Speech output was not available anywhere.

## Objective Acceptance

| ID | Observable criterion | Kind | Environment | Mode | Status | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| A1 | A real speech clip is transcribed correctly through `POST /v1/audio/transcriptions`, on llama.cpp (LFM3-Audio-2B) and on Torch (Whisper). | `system` | `required-real` | `manual` | `satisfied` | [ledger, A2 live](execution-ledger.md#2026-12-01-a2-live-qualification): LFM3-Audio, LFM3-Omni and Whisper transcribed the VoxPopuli clip word for word |
| A2 | Text synthesized through `POST /v1/audio/speech` round-trips through the STT of A1 to the same words, on llama.cpp (LFM3-Audio-2B) and on Torch (MMS-TTS). | `system` | `required-real` | `manual` | `satisfied` | [ledger](execution-ledger.md#2026-12-01-a2-live-qualification): LFM3-Audio, LFM3-Omni and MMS-TTS speech came back as the same words through Whisper (and LFM3-Audio through itself) |
| A3 | `GET /v1/served-models` reports `audio_transcription` and `speech_generation` available for the models above, with llama.cpp voices listed, and unavailable with a specific reason for models that cannot (a decision model, a vision model, a transcription-only model asked to speak). | `system` | `required-real` | `manual` | `satisfied` | [ledger](execution-ledger.md#2026-12-01-a2-live-qualification): discovery table and 503 `speech_generation: model_task_mismatch` for d1-Omni and Whisper |
| A4 | Typed operations: WAV reading, PCM conversion, the multipart form, the speech projection, availability reasons and the gateway projections are covered by focused tests; the sidecar speech loader by unit tests. | `focused` | `not-applicable` | `automated` | `satisfied` | `cargo test -p pumas-rpc -- model_operations openai_gateway` (170 passed); sidecar unit tests (234 passed); clippy and ruff clean |
| A5 | Existing v1 requests and results are unchanged; model-operations, vision and consumer tests pass; new values are additive. | `contract` | `simulated` | `automated` | `pending` | PR CI |

## Scope

### In scope

- `rust/crates/pumas-rpc`: typed speech capability and dispatch
  (`model_operations/{speech,audio}.rs`), availability, gateway routes
  (`openai_gateway_audio.rs`), JSON-RPC methods `run_model_operation`,
  `get_served_models`, `get_model_capabilities`.
- `rust/crates/pumas-app-manager/src/torch_client.rs`: speech synthesis call.
- `torch-server`: one declaration-driven speech loader replacing the Cohere
  ASR loader; `/api/audio/speech`.
- Contract, ADR 0005, changelog, Electron RPC registry entries.

### Out of scope

- Streaming speech (llama.cpp `/v1/realtime`, `/tts` streaming).
- Compressed audio containers (MP3, Opus, FLAC) on the OpenAI routes.
- GUI (the GUI agent projects the RPC methods).
- Install-time probe names: the Torch probe still checks the audio stack under
  the `cohere_asr` key (Torch cross-platform lane).

## Binding decisions

| Decision | Owner |
| --- | --- |
| Speech output is the `audio` primitive as a result: `speech_generation` takes `text` and returns `{kind: "audio", encoding, sample_rate_hz, channels, sample_count, data_base64}` in the requested `pcm_s16le`/`pcm_f32le`. Pumas converts between the two encodings. | ADR 0005 |
| llama.cpp transcribes through its own `/v1/audio/transcriptions` (it owns the prompt) and speaks through `/tts`; speech is live when the session's `/props` lists voices, which the descriptor reports. | ADR 0005, contract |
| Torch serves any speech architecture the installed Transformers maps for the task the model's record declares (`automatic-speech-recognition`, `text-to-speech`/`text-to-audio`); a record with no task lets the runtime take the one task the architecture implements. No per-model code. | ADR 0007 |
| The OpenAI routes are projections of the typed operations and accept or return WAV only. | contract |

## Decisions pending owner

- **Compressed containers on `/v1/audio/transcriptions`.** Only WAV is read;
  MP3/FLAC/Opus are refused with `unsupported_media`. llama.cpp could decode
  them itself if the upload were forwarded unchanged, but Torch could not, and
  one behaviour across runtimes was chosen. Reversible: forward containers to
  runtimes that decode them.
- **Multipart parsing without a new dependency.** The form reader is a strict
  subset parser in `openai_gateway_audio.rs` (no nested parts or transfer
  encodings) instead of enabling axum's `multipart` feature, which adds
  `multer` and a release-attribution refresh. Reversible: switch to axum's
  extractor in the release lane.
- **`/v1/audio/speech` voices.** OpenAI clients send voices such as `alloy`;
  Pumas refuses voices the model does not list, naming the ones it has,
  rather than mapping names.

## Milestones

| ID | Goal | Write set | Gate | State |
| --- | --- | --- | --- | --- |
| A1 | Typed speech capability, adapters, gateway and RPC | see In scope | `cargo test -p pumas-rpc` (model operations, gateway), sidecar unit tests, clippy | `Accepted` |
| A2 | Live qualification | this plan, ledger | Acceptance A1–A3 | `Accepted` |
| A3 | Review and CI | PR | Acceptance A5, review comments resolved | `Verifying` |

## Re-plan triggers

- llama.cpp drops or changes `/tts` or `/v1/audio/transcriptions`.
- A Transformers speech architecture needs inputs beyond audio plus an
  optional language (for example a chat prompt): it is refused today with the
  runtime's reason.

## Links

- [Execution ledger](execution-ledger.md)
- Modality primitives plan: closed and deleted by this work; see the
  [ledger](execution-ledger.md#2026-12-01-modality-primitives-plan-closed)
