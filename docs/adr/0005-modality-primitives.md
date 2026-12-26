# ADR 0005: Modalities are composable primitives

Status: Accepted (2026-11-06); amended 2026-12-01 for speech output.
Content and result primitives are implemented and qualified live on
llama.cpp b12099 (the modality primitives plan, closed 2026-12-01). Speech
input and output end to end are tracked in the
[audio end-to-end plan](../plans/audio-end-to-end/plan.md).

Affected boundaries: the typed model operations in
`rust/crates/pumas-rpc/src/handlers/model_operations*` (request grammar,
capability descriptors, provider projection and result checks), the
[model operations contract](../contracts/model-operations-v1.md) and the
consumer descriptor schema in `scripts/consumers/contracts/`.

## Context

Each new kind of input was added as its own capability path:
`image_to_text`, `multimodal_embedding`, decision `images`, and next
decision audio, chat audio and embedding audio. Every path carried its own
readiness check, input formats, provider encoding and tests, so supporting a
new model family meant new code even when its runtime already handled it.
Liquid AI's LFM3 and d1 models (text, image, audio and video in; text, audio
or decisions out) would have needed several more such paths.

llama.cpp already reports what a loaded model accepts and produces:
`/props` reports `modalities` (`vision`, `audio`) and `/v1/models` reports
`architecture.input_modalities` and `output_modalities`.

## Decision

- **A modality primitive is one definition of a kind of data**: its shape in
  the Pumas API, its validation and bounds, and its encoding to and from each
  runtime protocol. A primitive is the same whether it is an input or an
  output.
- **What a primitive is for is a role, not another primitive.** A mask is an
  `image` with the role `mask`; it has the image's shape, bounds and
  validation. A served model lists the roles it takes (`image_roles`), and a
  role it does not take is refused.
- **Content primitives** are `text`, `image`, `audio` and `video`. **Result
  primitives** are output-only: `json` (valid JSON that must match a schema
  supplied by the capability or the caller) and `vector` (embeddings: fixed
  dimension, finite values, comparable only within one model's space).
  Decision answers and relevance scores are `json` with their capability's
  schema.
- **A served model declares an input set and an output set.** They come from
  the runtime when it reports them (llama.cpp) and from the provider's static
  declaration otherwise (ONNX Runtime: text to vector; Torch image provider:
  text to image). Pumas does not configure modalities per model.
- **Protocols compose primitives.** Each runtime protocol (llama.cpp chat,
  embeddings, `/v1/systemone`, `/v1/rerank`) defines once how each primitive is
  packed into its envelope. A capability is a task over a protocol, plus the
  schema of its result. It accepts any input primitive the served model
  declares.
- **A part in an undeclared modality is refused before admission** with
  `unsupported_modality` naming the model's declared set. A runtime that
  misreports a modality yields the runtime's own error, with its reason.
- **Contract v1 stays compatible.** Existing capability, input-kind and output
  names keep their meaning. Discovery gains `modalities` per served model and
  `input_modalities`/`output_modalities` per capability; part lists gain new
  part kinds. All of this is additive under the v1 compatibility rules.

## Alternatives considered

- **Keep one capability per model and modality pair.** Rejected: the paths
  multiply with every model family, and each one needs Pumas to know the
  model's exact task before its runtime can be used.
- **Configure modalities per model in the library.** Rejected: it adds setup
  for users and can disagree with what the loaded runtime actually supports.
- **Treat structured results as `text`.** Rejected: a decision or ranking can
  be checked mechanically, and the check is what turns an incoherent provider
  answer into `invalid_provider_result` instead of a silent wrong value.

## Consequences

- A model whose runtime declares a supported combination works without a
  Pumas change. Pumas guarantees well-formed requests and primitive-level
  results; task-level correctness comes from the capability's schema where
  one exists.
- Image validation moves into the shared primitive layer unchanged. Audio
  input reuses the existing PCM part shape and bounds; Pumas adds the WAV
  header itself for the runtime.
- Speech output is the `audio` primitive as a result (amended 2026-12-01).
  `speech_generation` takes `text` and returns
  `{kind: "audio", encoding, sample_rate_hz, channels, sample_count,
  data_base64}` in the requested encoding at the model's own sample rate;
  Pumas converts between the two PCM encodings. llama.cpp serves it through
  `/tts` (b12099 and later) when the loaded session lists voices in
  `/props`, and those voices are discovered on the descriptor; Torch serves
  it from text-to-waveform architectures the installed Transformers maps.
  Speech input to text (`audio_transcription`) runs on llama.cpp's own
  `/v1/audio/transcriptions` for models that take audio, and on Torch
  speech-to-text and CTC architectures. A model that cannot do either reports
  why on its descriptor. Streaming speech (llama.cpp `/v1/realtime`) is not
  used.
- Audio containers are converted at the edges with the host's FFmpeg
  (amended 2026-12-01, owner decision). Any audio input may be a file
  (`encoding: "file"`) in one of the containers that hold their own sound.
  Pumas knows it by its first bytes and tells FFmpeg which one it reads: left to
  guess, FFmpeg opens the files and addresses that a playlist or manifest names.
  Pumas decodes it to the PCM primitive for a request that the model takes and
  the caller may make, so every runtime receives the same samples. Speech on the
  OpenAI-compatible route is answered as WAV or raw PCM without FFmpeg, or
  encoded to MP3, Opus, FLAC or AAC with it.
  FFmpeg is host-owned, with the discovery and reason of ADR 0010: without it
  WAV still works and other formats are refused with a reason naming FFmpeg.
- No runtime reads a media file of another caller as it was sent (amended
  2026-12-26). For requests from the network or a connector, Pumas decodes each
  inline picture and recording itself and passes on a PNG or a WAV that it
  wrote (`handlers/model_operations/fresh_media.rs`). It scales a large picture
  down rather than refuse it, since clients send photos as cameras write them.
  Video, which Pumas cannot decode, and unreadable files are refused with a
  reason. Requests of the owner's own apps are passed on as they are.
- Voices are declarations, not Pumas lists: a runtime's own list (llama.cpp
  `/props` voices) or the model's files (`voice_aliases`, a `voices` list or
  voices file, a speaker-id map, a `voices/` directory), read by
  `model_library::voices`. A model that declares none takes its default
  voice.
- Not yet implemented: the `json` result primitive for chat structured output
  against a caller schema (decisions and rankings already check their own
  schemas). It needs a JSON Schema validator decision first: the `jsonschema`
  crate (full drafts, a new audited dependency) or a documented subset (types,
  required properties, enums, arrays).
