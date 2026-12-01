# Execution ledger: Audio end to end

## 2026-12-01: audit

- **Transcription before this work** existed only for Cohere ASR on Torch,
  through a family-specific loader. The installed Torch runtime (v2.15.0,
  installed 2026-11-12, before every install carried the audio packages)
  has no librosa, which Cohere's feature extractor needs, so the model could
  not load. llama.cpp audio models (LFM3-Audio, LFM3-Omni) took audio only as
  chat parts; there was no transcription route for them.
- **Speech output** was declared by llama.cpp (`/v1/models`
  `output_modalities: ["text","audio"]` for LFM3-Audio) but Pumas reported no
  speech capability.
- **Runtime facts (llama.cpp b12099, probed directly):** `/v1/audio/transcriptions`
  transcribes an uploaded WAV with the model's projector
  (`{"type":"transcript.text.done","text":...}`); `/tts` with
  `{"input","voice"}` answers `audio/wav` (PCM16 mono 24 kHz); `/props` lists
  `voices: ["female","male"]`.
- **Transformers 5.22 (installed runtime):** `MODEL_FOR_SPEECH_SEQ_2_SEQ`
  includes `whisper`, `cohere_asr`, `qwen3_asr`, `granite_speech`, `voxtral`;
  `MODEL_FOR_TEXT_TO_WAVEFORM` includes `vits`, `csm`, `bark`, `pocket_tts`.
  Cohere's processor takes `language` as a call argument; Whisper's `generate`
  does.

## 2026-12-01: A1 implemented

Typed `speech_generation`, `audio_transcription` on llama.cpp, the
declaration-driven Torch speech loader (replacing the Cohere loader), the
OpenAI routes and JSON-RPC methods. Gates: `cargo test -p pumas-rpc --bin
pumas-rpc -- model_operations openai_gateway` 170 passed; sidecar
`unittest discover` 234 passed (3 skipped); ruff clean.

## 2026-12-01: A2 live qualification

Environment: dev `pumas-rpc` owning a scratch launcher root
(`/media/jeremy/OrangeCream/pumas-scratch-a1636/root`) so the desktop owner of
the real library kept running; the scratch root referenced the installed
llama.cpp b12099+cuda-12 and Torch v2.15.0 (cu134, Transformers 5.22) by
version links and metadata only. Models were imported through `import_model`
from the real library: LFM3-Audio-2B Q4_0, LFM3-Omni-2B Q4_K_M, d1-Omni-2B
Q8_0 (each with its projector), whisper-large-v3-turbo, cohere-transcribe,
and facebook/mms-tts-eng (downloaded into the real library through the
desktop owner first). RTX 5090 Laptop, dedicated llama.cpp profiles, one Torch
profile. Clip: VoxPopuli test clip shipped in the Cohere package (CC0),
5.44 s, 16 kHz mono.

Discovery (`GET /v1/served-models`):

| Model | Runtime | Modalities | `audio_transcription` | `speech_generation` |
| --- | --- | --- | --- | --- |
| lfm3-audio | llama.cpp | text, audio → text, audio | available | available, voices female/male |
| lfm3-omni | llama.cpp | text, image, audio, video → text, audio | available | available, voices female/male |
| d1-omni | llama.cpp | text, image, audio, video → json | model_task_mismatch | model_task_mismatch |
| whisper | Torch | audio → text | available | model_task_mismatch |
| mms-tts | Torch | text → audio | model_task_mismatch | available |

Neither Torch record stated a task; the runtime loaded each for the one task
its architecture implements.

STT through `POST /v1/audio/transcriptions` (reference: "If not, there will be
a big crisis between you and the European Parliament."):

- lfm3-audio: "if not there will be a big crisis between you and the european parliament." (0.69 s)
- lfm3-omni: same words (0.31 s)
- whisper: "If not, there will be a big crisis between you and the European Parliament." (5.25 s, first call)
- JSON-RPC `run_model_operation` to whisper: same text, `finish_reason: stop`
  (the first run reported `length`: Whisper's `generate` strips the EOS it
  stopped on; fixed, regression test added).

TTS through `POST /v1/audio/speech` of "The quick brown fox jumps over the
lazy dog.", transcribed back through the gateway:

| TTS | Audio | STT | Heard | Same words |
| --- | --- | --- | --- | --- |
| lfm3-audio (female) | PCM16 24 kHz, 3.28 s | whisper | The quick brown fox jumps over the lazy dog. | yes |
| lfm3-audio (female) | | lfm3-audio | The quick brown fox jumps over the lazy dog. | yes |
| lfm3-omni | PCM16 24 kHz, 3.20 s | whisper | The quick brown fox jumps over the lazy dog. | yes |
| mms-tts | PCM16 16 kHz, 3.71 s | whisper | The quick brown fox jumps over the lazy dog. | yes |
| mms-tts | | lfm3-audio | The quick brown fox jumps over the lazy dot. | no (STT error) |

Spoken question (closes modality primitives S4): lfm3-audio spoke "Is the
circle in the picture red?" (male voice, 2.24 s); whisper heard exactly that.
The clip went to d1-Omni-2B as decision audio with a picture of a circle and
the noul question "Answer the question asked in the audio clip about the
picture": red circle 0.932, blue circle 0.069.

Speech output unavailable with a reason (closes modality primitives
acceptance 5): `speech_generation` to d1-omni and to whisper answers 503
`capability_unavailable`, `not_admitted`, "speech_generation:
model_task_mismatch".

Cohere ASR on the runtime installed without the audio packages: serving
refuses with "The speech model could not load in this Torch runtime: ... This
speech model needs a required package, which this Torch runtime does not
include; reinstall the runtime so it carries the audio packages". The package
name is now taken from Transformers' own message as well (librosa), with a
regression test.

Every server was stopped after each session (GPU back to idle).

## 2026-12-01: modality primitives plan closed

The [modality primitives plan](https://github.com/MrScripty/Pumas-Library/blob/b5f31c5c/docs/plans/modality-primitives/plan.md)
is deleted: S1–S4 accepted (S4's spoken question and acceptance 5 above);
S5, the `json` result primitive for chat structured output, is not
implemented and is recorded with its open validator decision (D1) in
ADR 0005's consequences. D2 (router-mode multimodal) was resolved in S1.
