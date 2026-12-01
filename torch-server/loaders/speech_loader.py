"""Speech recognition and speech synthesis for the Torch sidecar.

Pumas holds no per-model code here (ADR 0007). Which task a package can do is
read from its own ``config.json`` ``model_type`` and the installed
Transformers' auto mappings: a speech-to-text (encoder-decoder) or CTC
architecture transcribes, a text-to-waveform architecture speaks. Pumas names
the task the model's library record declares; a package whose architecture
does not implement that task is refused with the reason.

Models load from local files only, without repository code. Each call handles
one bounded recording or one text, and the caller holds the slot's device
lease (``ModelManager.audio_lease``) until the worker returns.
"""

import inspect
import json
import logging
from dataclasses import dataclass
from pathlib import Path
from threading import Event
from typing import Any

from audio_contract import LANGUAGES, MAX_AUDIO_SAMPLES, MAX_TEXT_BYTES, SAMPLE_RATE
from validation import ModelLoadRefusal

logger = logging.getLogger(__name__)

SPEECH_RECOGNITION = "speech-recognition"
SPEECH_SYNTHESIS = "speech-synthesis"
# ``speech`` asks the loader to take the one speech task the package's
# architecture implements, for a model whose record states no task.
SPEECH_ANY = "speech"
SPEECH_TASKS = (SPEECH_RECOGNITION, SPEECH_SYNTHESIS, SPEECH_ANY)
# Pumas' transcript bound. A model whose decoder declares fewer positions
# generates up to its own limit, less room for its decoder prompt.
MAX_NEW_TOKENS = 512
_DECODER_PROMPT_ROOM = 32
_MAX_CONFIG_BYTES = 1024 * 1024
# Speech output must fit the 32 MiB typed response once base64 encoded.
MAX_SPEECH_BYTES = 24 * 1024 * 1024


class SpeechRuntimeUnsupported(ModelLoadRefusal):
    """The installed runtime cannot run this speech task; the message says why."""


class SpeechCancelled(RuntimeError):
    """Inference stopped after cooperative cancellation."""


@dataclass
class SpeechModel:
    """A loaded speech model. ``processor`` is None for a synthesis pipeline."""

    task: str
    model: Any
    processor: Any
    max_new_tokens: int | None = None


def _supported_device(device: Any) -> str:
    kind = getattr(device, "type", str(device).split(":", 1)[0])
    # Managed profiles load on CUDA, or on Metal (MPS) on Apple silicon.
    if kind not in ("cpu", "cuda", "mps"):
        raise SpeechRuntimeUnsupported("Speech models run on CPU, CUDA or MPS")
    return kind


def _mappings():
    """Transformers' speech architecture names, from its auto mappings."""
    try:
        from transformers.models.auto import modeling_auto
    except ImportError as error:
        raise SpeechRuntimeUnsupported(
            "Speech models need a Torch runtime installed with Transformers"
        ) from error
    recognition = set(getattr(modeling_auto, "MODEL_FOR_SPEECH_SEQ_2_SEQ_MAPPING_NAMES", {}))
    ctc = set(getattr(modeling_auto, "MODEL_FOR_CTC_MAPPING_NAMES", {}))
    synthesis = set(getattr(modeling_auto, "MODEL_FOR_TEXT_TO_WAVEFORM_MAPPING_NAMES", {}))
    return recognition, ctc, synthesis


def package_config(model_path: Path) -> tuple[Path, dict]:
    """The package directory and its ``config.json``, or the reason it is unusable."""
    root = Path(model_path).resolve(strict=True)
    if not root.is_dir():
        root = root.parent
    config_path = root / "config.json"
    if not config_path.is_file():
        raise ModelLoadRefusal("Speech models need a package directory with config.json")
    with config_path.open("rb") as reader:
        raw = reader.read(_MAX_CONFIG_BYTES + 1)
    try:
        config = json.loads(raw) if len(raw) <= _MAX_CONFIG_BYTES else None
    except ValueError:
        config = None
    if not isinstance(config, dict) or not isinstance(config.get("model_type"), str):
        raise ModelLoadRefusal("The package's config.json does not declare a model_type")
    if not any(root.glob("*.safetensors")):
        raise ModelLoadRefusal(
            "Speech models must provide .safetensors weights; pickle checkpoints are not loaded"
        )
    return root, config


def architecture_task(model_type: str, task: str) -> str:
    """Check that this Transformers build implements ``task`` for ``model_type``.

    Returns ``"seq2seq"``, ``"ctc"`` or ``"waveform"``. For ``speech`` the
    architecture must implement exactly one of the two tasks.
    """
    recognition, ctc, synthesis = _mappings()
    if task == SPEECH_ANY:
        recognizes = model_type in recognition or model_type in ctc
        speaks = model_type in synthesis
        if recognizes and speaks:
            raise ModelLoadRefusal(
                f"model_type {model_type!r} both transcribes and speaks; record the "
                "model's task (automatic-speech-recognition or text-to-speech) to choose"
            )
        if not recognizes and not speaks:
            raise SpeechRuntimeUnsupported(
                f"The installed Transformers has no speech architecture for "
                f"model_type {model_type!r}"
            )
        task = SPEECH_RECOGNITION if recognizes else SPEECH_SYNTHESIS
    if task == SPEECH_RECOGNITION:
        if model_type in recognition:
            return "seq2seq"
        if model_type in ctc:
            return "ctc"
        raise SpeechRuntimeUnsupported(
            f"The installed Transformers has no speech recognition architecture for "
            f"model_type {model_type!r}"
        )
    if task == SPEECH_SYNTHESIS:
        if model_type in synthesis:
            return "waveform"
        raise SpeechRuntimeUnsupported(
            f"The installed Transformers has no text-to-waveform architecture for "
            f"model_type {model_type!r}"
        )
    raise ValueError(f"Unknown speech task {task!r}")


def _decoder_limit(model) -> int:
    """Pumas' bound, lowered to the decoder positions the model declares."""
    config = getattr(model, "config", None)
    positions = getattr(config, "max_target_positions", None)
    if isinstance(positions, int) and positions > _DECODER_PROMPT_ROOM:
        return min(MAX_NEW_TOKENS, positions - _DECODER_PROMPT_ROOM)
    return MAX_NEW_TOKENS


def _named_library(message: str) -> str | None:
    """The package Transformers says it requires ("... requires the librosa
    library ..."); only a package-shaped name crosses, never other text."""
    import re

    match = re.search(r"requires the ([A-Za-z0-9_.-]{1,64}) librar", message)
    return match.group(1) if match else None


def load_speech_model(model_path: Path, device: Any, task: str) -> SpeechModel:
    """Load a package for ``task`` from local files, without repository code."""
    _supported_device(device)
    root, config = package_config(model_path)
    kind = architecture_task(config["model_type"], task)
    try:
        return _load(root, device, kind)
    except ImportError as error:
        # A package the architecture needs (librosa for some feature
        # extractors, for example) is missing from this runtime.
        missing = error.name or _named_library(str(error)) or "a required package"
        raise SpeechRuntimeUnsupported(
            f"This speech model needs {missing}, which this Torch runtime does not include; "
            "reinstall the runtime so it carries the audio packages"
        ) from error
    except OSError as error:
        raise ModelLoadRefusal(
            "The installed Transformers could not read this package's processor or weights "
            "(for example a missing preprocessor_config.json); inspect the runtime log"
        ) from error


def _load(root: Path, device: Any, kind: str) -> SpeechModel:
    if kind == "waveform":
        from transformers import pipeline

        synthesizer = pipeline(
            "text-to-audio",
            model=str(root),
            device=str(device),
            dtype="auto",
            trust_remote_code=False,
            # Load the safetensors weights, never a pickle file beside them.
            model_kwargs={"use_safetensors": True},
        )
        synthesizer.model.eval()
        return SpeechModel(SPEECH_SYNTHESIS, synthesizer, None)
    from transformers import AutoModelForCTC, AutoModelForSpeechSeq2Seq, AutoProcessor

    processor = AutoProcessor.from_pretrained(
        str(root), local_files_only=True, trust_remote_code=False
    )
    model_class = AutoModelForSpeechSeq2Seq if kind == "seq2seq" else AutoModelForCTC
    model = model_class.from_pretrained(
        str(root),
        local_files_only=True,
        trust_remote_code=False,
        use_safetensors=True,
        dtype="auto",
        device_map=str(device),
    )
    model.eval()
    limit = _decoder_limit(model) if kind == "seq2seq" else None
    return SpeechModel(SPEECH_RECOGNITION, model, processor, limit)


def _check_cancel(cancel: Event) -> None:
    if cancel.is_set():
        raise SpeechCancelled("Speech inference cancelled")


def _finish_device_work(torch, device, failure) -> None:
    """Wait for queued CUDA kernels; never replace an earlier failure."""
    if getattr(device, "type", None) != "cuda":
        return
    try:
        torch.cuda.synchronize(device)
    except Exception:
        if failure is None:
            raise
        logger.warning("CUDA synchronize failed after an earlier failure", exc_info=True)


def _accepts(callable_, name: str) -> bool:
    try:
        return name in inspect.signature(callable_).parameters
    except (TypeError, ValueError):
        return False


def _forward_inputs(model, inputs) -> dict:
    """Processor outputs the model's forward pass takes; metadata such as
    chunk indexes is dropped by the model's own signature, not by name."""
    try:
        parameters = inspect.signature(model.forward).parameters
    except (TypeError, ValueError):
        return dict(inputs)
    if any(p.kind is inspect.Parameter.VAR_KEYWORD for p in parameters.values()):
        return dict(inputs)
    return {key: value for key, value in inputs.items() if key in parameters}


def _finish_reason(sequence: list, prefix_length: int, limit: int) -> str:
    """``length`` whenever generation reached the token bound, else ``stop``.

    Generation ends before the bound only at an end-of-sequence token (a
    cancellation raises instead). Some models' ``generate`` (Whisper) strip
    that token from the sequences they return, so its presence is not
    required.
    """
    return "length" if len(sequence[prefix_length:]) >= limit else "stop"


def transcribe(
    loaded: SpeechModel, pcm16le: bytes, language: str, cancel: Event
) -> tuple[str, str]:
    """Transcribe one 16 kHz mono recording; return ``(text, finish_reason)``.

    The language goes to whichever of the processor or ``generate`` declares a
    ``language`` parameter; a model that takes none transcribes as it was
    trained. ``finish_reason`` is ``"length"`` whenever generation reached
    the token bound and ``"stop"`` when it ended on an end-of-sequence token
    before that. CTC models decode in one pass and always report ``"stop"``.
    """
    _check_cancel(cancel)
    if loaded.task != SPEECH_RECOGNITION:
        raise ValueError("Selected model does not support audio transcription")
    model, processor = loaded.model, loaded.processor
    _supported_device(model.device)
    if (
        type(pcm16le) is not bytes
        or not pcm16le
        or len(pcm16le) % 2
        or len(pcm16le) > MAX_AUDIO_SAMPLES * 2
    ):
        raise ValueError("Audio must be 1-480000 mono PCM16LE samples at 16 kHz")
    if type(language) is not str or language not in LANGUAGES:
        raise ValueError(f"language must be one of: {', '.join(sorted(LANGUAGES))}")
    import numpy as np
    import torch

    audio = np.frombuffer(pcm16le, dtype="<i2").astype(np.float32) / 32768.0
    processor_language = _accepts(processor.__call__, "language")
    options = {"language": language} if processor_language else {}
    failure = None
    output = None
    try:
        inputs = processor(audio, sampling_rate=SAMPLE_RATE, return_tensors="pt", **options)
        _check_cancel(cancel)
        inputs = inputs.to(model.device, dtype=model.dtype)
        inputs = _forward_inputs(model, inputs)
        with torch.inference_mode():
            if loaded.max_new_tokens is None:
                logits = model(**inputs).logits
                output = logits.argmax(dim=-1)
            else:
                from transformers import StoppingCriteria, StoppingCriteriaList

                class CancelCriterion(StoppingCriteria):
                    def __call__(self, input_ids, scores, **kwargs):
                        return cancel.is_set()

                generate_options = {}
                if not processor_language and _accepts(model.generate, "language"):
                    generate_options["language"] = language
                output = model.generate(
                    **inputs,
                    max_new_tokens=loaded.max_new_tokens,
                    stopping_criteria=StoppingCriteriaList([CancelCriterion()]),
                    **generate_options,
                )
        _check_cancel(cancel)
    except BaseException as error:
        failure = error
        raise
    finally:
        # Queued CUDA work finishes before the caller releases the device lease,
        # whether inference succeeded, failed or was cancelled.
        _finish_device_work(torch, model.device, failure)
    if loaded.max_new_tokens is None:
        finish_reason = "stop"
    else:
        sequences = output.tolist() if hasattr(output, "tolist") else list(output)
        # generate() returns the decoder prompt plus the new tokens.
        prompt = inputs.get("decoder_input_ids")
        prefix_length = prompt.shape[-1] if prompt is not None else 1
        reasons = {
            _finish_reason(list(sequence), prefix_length, loaded.max_new_tokens)
            for sequence in sequences
        }
        finish_reason = "length" if "length" in reasons else "stop"
    texts = processor.batch_decode(output, skip_special_tokens=True)
    text = " ".join(part.strip() for part in texts if isinstance(part, str)).strip()
    if len(text.encode("utf-8")) > MAX_TEXT_BYTES:
        raise ValueError("Speech recognition returned an oversized transcript")
    return text, finish_reason


def synthesize(loaded: SpeechModel, text: str, speaker_id: int | None, cancel: Event) -> dict:
    """Speak ``text``; return the audio primitive as float PCM.

    The result is ``{"encoding": "pcm_f32le", "sample_rate_hz", "channels",
    "sample_count", "data_base64"}`` at the model's own sample rate, with
    samples clipped to [-1, 1].
    """
    _check_cancel(cancel)
    if loaded.task != SPEECH_SYNTHESIS:
        raise ValueError("Selected model does not generate speech")
    if type(text) is not str or not text.strip():
        raise ValueError("Speech text must not be blank")
    import base64

    import numpy as np
    import torch

    synthesizer = loaded.model
    device = getattr(synthesizer, "device", None)
    options = {}
    if speaker_id is not None:
        # A multi-speaker model takes the speaker in its forward pass.
        if type(speaker_id) is not int or not _accepts(synthesizer.model.forward, "speaker_id"):
            raise ValueError("This model takes no speaker id")
        options["forward_params"] = {"speaker_id": speaker_id}
    failure = None
    try:
        if getattr(synthesizer.model, "can_generate", lambda: False)():
            from transformers import StoppingCriteria, StoppingCriteriaList

            class CancelCriterion(StoppingCriteria):
                def __call__(self, input_ids, scores, **kwargs):
                    return cancel.is_set()

            options["generate_kwargs"] = {
                "stopping_criteria": StoppingCriteriaList([CancelCriterion()])
            }
        with torch.inference_mode():
            output = synthesizer(text, **options)
        _check_cancel(cancel)
    except BaseException as error:
        failure = error
        raise
    finally:
        _finish_device_work(torch, device, failure)
    rate = output.get("sampling_rate") if isinstance(output, dict) else None
    samples = np.asarray(output.get("audio") if isinstance(output, dict) else None)
    if not isinstance(rate, (int, np.integer)) or not 8000 <= int(rate) <= 192000:
        raise ValueError("Speech synthesis returned no usable sample rate")
    samples = np.squeeze(samples.astype(np.float32, copy=False))
    if samples.ndim == 0:
        samples = samples.reshape(1)
    if samples.ndim == 1:
        channels, frames = 1, samples
    elif samples.ndim == 2 and min(samples.shape) in (1, 2):
        # (channels, frames) or (frames, channels): interleave frames.
        frames = samples.T if samples.shape[0] <= 2 else samples
        channels = frames.shape[1]
    else:
        raise ValueError("Speech synthesis returned audio of an unsupported shape")
    if frames.size == 0 or not np.isfinite(frames).all():
        raise ValueError("Speech synthesis returned empty or non-finite audio")
    data = np.clip(frames, -1.0, 1.0).astype("<f4").tobytes()
    if len(data) > MAX_SPEECH_BYTES:
        raise ValueError(
            "The speech is longer than the 32 MiB response bound allows; "
            "split the text and synthesize it in parts"
        )
    return {
        "encoding": "pcm_f32le",
        "sample_rate_hz": int(rate),
        "channels": int(channels),
        "sample_count": int(len(data) // (4 * channels)),
        "data_base64": base64.b64encode(data).decode("ascii"),
    }
