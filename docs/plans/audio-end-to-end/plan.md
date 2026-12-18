# Plan: Audio end to end (speech to text and text to speech)

**Plan status:** `Accepted` (2026-12-17, release sign-off)

**Current phase:** none; every claim is satisfied on `main`.

**Next slice:** none. The plan can be deleted once 0.9.0 ships; ADR 0005 and
the [model operations contract](../../contracts/model-operations-v1.md#speech)
are the durable record.

**Acceptance status:** `satisfied` (A1–A4 live and locally; A5 on `main`,
2026-12-17)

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
| A5 | Existing v1 requests and results are unchanged; model-operations, vision and consumer tests pass; new values are additive. | `contract` | `simulated` | `automated` | `satisfied` | [#191] and [#207] merged. `main` Build [50167768115](https://github.com/MrScripty/Pumas-Library/actions/runs/50167768115) (push, `028ca5c4`) green. Release sign-off 2026-12-17 on `dd59f2f5`, scratch HOME: `cargo test -p pumas-rpc -- model_operations openai_gateway artifacts runtime_profiles` 272 passed (speech, vision, video and audio-gateway tests among them); frontend 1149 passed, Electron 490 passed |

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

None open. Resolved by the owner on 2026-12-01 and implemented in the
follow-up (A4):

- **Containers:** any format the host's FFmpeg decodes is accepted for audio
  input everywhere, decoded by Pumas before any runtime; speech is answered in
  any `response_format` FFmpeg can encode, WAV and PCM without it.
- **Multipart:** axum's `multipart` (multer) replaces the in-tree parser.
- **Voices:** declaration-driven discovery replaces the KittenTTS voice list;
  OpenAI voice names are still refused unless a model declares them.

## Milestones

| ID | Goal | Write set | Gate | State |
| --- | --- | --- | --- | --- |
| A1 | Typed speech capability, adapters, gateway and RPC | see In scope | `cargo test -p pumas-rpc` (model operations, gateway), sidecar unit tests, clippy | `Accepted` |
| A2 | Live qualification | this plan, ledger | Acceptance A1–A3 | `Accepted` |
| A3 | Review and CI | PR | Acceptance A5, review comments resolved | `Accepted` (A5 satisfied 2026-12-17) |
| A4 | Owner follow-up: FFmpeg audio in and out, axum multipart, CodeQL #127, declared voices | `model_operations/{ffmpeg,audio,speech,modality}.rs`, `openai_gateway{,_audio}.rs`, `pumas-core/model_library/{voices,library}.rs`, sidecar speech loader, docs | model-operations, gateway and voices tests; live MP3/OGG/WAV in and out | `Accepted` ([#207], merged) |

## Re-plan triggers

- llama.cpp drops or changes `/tts` or `/v1/audio/transcriptions`.
- A Transformers speech architecture needs inputs beyond audio plus an
  optional language (for example a chat prompt): it is refused today with the
  runtime's reason.

## Links

- [Execution ledger](execution-ledger.md)
- Modality primitives plan: closed and deleted by this work; see the
  [ledger](execution-ledger.md#2026-12-01-modality-primitives-plan-closed)

[#191]: https://github.com/MrScripty/Pumas-Library/pull/191
[#207]: https://github.com/MrScripty/Pumas-Library/pull/207
