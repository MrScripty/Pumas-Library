"""Speech recognition and speech synthesis for the Torch sidecar.

Pumas holds no per-model code here (ADR 0007). Which task a package can do is
read from its own ``config.json`` ``model_type`` and the installed
Transformers' auto mappings: a speech-to-text (encoder-decoder) or CTC
architecture transcribes, a text-to-waveform architecture speaks. Pumas names
the task the model's library record declares; a package whose architecture
does not implement that task is refused with the reason. How a processor takes
a recording is read from its own signature (``transcription_call``), and one
that needs something Pumas does not have is refused at load.

Models load from local files only, without repository code. Each call handles
one bounded recording or one text, and the caller holds the slot's device
lease (``ModelManager.audio_lease``) until the worker returns.
"""

import inspect
import json
import logging
import sys
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from threading import Event
from typing import Any

from audio_contract import LANGUAGES, MAX_AUDIO_SAMPLES, MAX_TEXT_BYTES, SAMPLE_RATE
from probe_runtime import COMPONENT_CAPABILITIES, MODALITY_IMPORTS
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
# The names under which Transformers' processors declare the spoken language.
_LANGUAGE_PARAMETERS = ("language", "source_language")
# Asked of a model that takes a recording only inside a prompt.
_INSTRUCTION = "Transcribe the speech with proper punctuation and capitalization."
# What a library raises for a call that does not fit it, as opposed to a
# failure of the device or the runtime.
_CALL_ERRORS = (TypeError, ValueError, LookupError, AttributeError, ImportError)


class SpeechRuntimeUnsupported(ModelLoadRefusal):
    """The installed runtime cannot run this speech task; the message says why."""


class SpeechCancelled(RuntimeError):
    """Inference stopped after cooperative cancellation."""


class SpeechCallRefused(RuntimeError):
    """The processor did not take a recording, or a package is missing, so the
    call produced nothing.

    The message is written here and names classes and types only. The
    library's own text, which can carry local paths, goes to the log.
    """


class SpeechModelFailed(RuntimeError):
    """The model failed on a recording or a text it was given; the message,
    written here as for ``SpeechCallRefused``, says where."""


@dataclass(frozen=True)
class TranscriptionCall:
    """How one processor takes a recording, read from its own signature."""

    entry: Callable
    # None when the processor takes no language.
    language: str | None
    # Arguments that are the same for every recording.
    fixed: dict

    def prepare(self, audio, language: str):
        """The model inputs the processor makes of one recording."""
        options = dict(self.fixed)
        if self.language is not None:
            options[self.language] = language
        return self.entry(audio=audio, **options)


@dataclass
class SpeechModel:
    """A loaded speech model.

    ``processor`` and ``call`` are None for a synthesis pipeline.
    """

    task: str
    model: Any
    processor: Any
    max_new_tokens: int | None = None
    call: TranscriptionCall | None = None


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


def _installation() -> dict:
    """What Pumas recorded when it installed this runtime; empty when unknown."""
    try:
        record = json.loads((Path(sys.prefix).parent / "runtime.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return record if isinstance(record, dict) else {}


def _missing_package(name: str | None) -> str:
    """Why this runtime lacks package or module ``name``, and what helps."""
    if name is None:
        return (
            "This speech model needs a package that this Torch runtime does not include; "
            "details are in the Torch runtime log"
        )

    def spelled(value: str) -> str:
        value = value.lower().replace("-", "_")
        # The distribution protobuf is the module google.protobuf.
        return value.removeprefix("google.").partition(".")[0]

    module = spelled(name)
    needs = f"This speech model needs {name}, which this Torch runtime does not include"
    installation = _installation()
    omitted = installation.get("omitted_modalities") or {}
    left_out = installation.get("omitted_packages") or {}
    owners = [
        modality
        for modality, modules in MODALITY_IMPORTS.items()
        if module in map(spelled, modules)
    ]
    # One modality that was installed is enough for the package to be expected.
    reasons = [omitted.get(modality) for modality in owners]
    if not all(reasons):
        reasons = []
    for package, (_, _, owner) in COMPONENT_CAPABILITIES.items():
        if module == spelled(package):
            owners.append(owner)
            reasons += [left_out.get(package), omitted.get(owner)]
    if not owners:
        return f"{needs}, and reinstalling it may not bring that package"
    reason = next(filter(None, reasons), None)
    if reason:
        return f"{needs}: {reason}. Another Torch version, build or Python may have it"
    return f"{needs}; reinstall the runtime to add it"


def _parameters(callable_) -> dict[str, inspect.Parameter]:
    """The parameters ``callable_`` declares; none when it declares nothing readable."""
    try:
        return dict(inspect.signature(callable_).parameters)
    except (TypeError, ValueError):
        return {}


def _accepts(callable_, name: str) -> bool:
    return name in _parameters(callable_)


def _transcription_prompt(processor) -> str | None:
    """The model's own chat template around one recording and the instruction.

    None unless the processor declares both a marker for the recording and a
    template, and the rendered text holds the marker exactly once. A template
    takes a message as typed parts or as plain text, so both are tried.
    """
    marker = getattr(processor, "audio_token", None)
    tokenizer = getattr(processor, "tokenizer", None)
    owner = processor if getattr(processor, "chat_template", None) else tokenizer
    if not isinstance(marker, str) or not marker or not getattr(owner, "chat_template", None):
        return None
    parts = [{"type": "audio"}, {"type": "text", "text": _INSTRUCTION}]
    for content in (parts, f"{marker}{_INSTRUCTION}"):
        try:
            text = owner.apply_chat_template(
                [{"role": "user", "content": content}],
                tokenize=False,
                add_generation_prompt=True,
            )
        except Exception:  # a template can raise anything on content it does not take
            logger.debug("Chat template refused a message form", exc_info=True)
            continue
        if isinstance(text, str) and text.count(marker) == 1 and _INSTRUCTION in text:
            return text
    return None


def transcription_call(processor) -> TranscriptionCall:
    """Read how ``processor`` takes a recording, or refuse it with the reason.

    A processor with ``apply_transcription_request``, Transformers' method for
    preparing a transcription, is called through it: it writes the model's
    prompt. Any other is called directly. When that call requires text, the
    text is the model's own chat template around the recording.
    """
    name = type(processor).__name__
    for part in ("feature_extractor", "audio_processor"):
        rate = getattr(getattr(processor, part, None), "sampling_rate", None)
        if isinstance(rate, int) and rate != SAMPLE_RATE:
            raise ModelLoadRefusal(
                f"{name} takes audio at {rate} Hz, and Pumas prepares recordings at "
                f"{SAMPLE_RATE} Hz"
            )
    request = getattr(processor, "apply_transcription_request", None)
    entry = request if callable(request) else processor.__call__
    parameters = _parameters(entry)
    kinds = {parameter.kind for parameter in parameters.values()}
    # Transformers' processors that declare only (*args, **kwargs) read
    # ``audio`` from the latter.
    undeclared = {inspect.Parameter.VAR_POSITIONAL, inspect.Parameter.VAR_KEYWORD}
    if "audio" not in parameters and kinds != undeclared:
        raise ModelLoadRefusal(f"{name} declares no parameter for a recording")
    language = next((known for known in _LANGUAGE_PARAMETERS if known in parameters), None)
    fixed = {"return_tensors": "pt"}
    # The request method hands undeclared options to the chat template.
    if "sampling_rate" in parameters or entry is not request:
        fixed["sampling_rate"] = SAMPLE_RATE
    if inspect.Parameter.VAR_KEYWORD not in kinds:
        fixed = {key: value for key, value in fixed.items() if key in parameters}
    needed = [
        key
        for key, parameter in parameters.items()
        if parameter.default is inspect.Parameter.empty
        and parameter.kind not in (inspect.Parameter.VAR_POSITIONAL, inspect.Parameter.VAR_KEYWORD)
        and key not in ("audio", language, *fixed)
    ]
    if "text" in needed and entry is not request:
        prompt = _transcription_prompt(processor)
        if prompt is None:
            raise ModelLoadRefusal(
                f"{name} needs text beside the recording, and the package has no chat "
                "template that places a recording in it"
            )
        fixed["text"] = prompt
        needed.remove("text")
    if needed:
        raise ModelLoadRefusal(
            f"{name} needs {', '.join(needed)} to transcribe, which Pumas does not provide"
        )
    return TranscriptionCall(entry, language, fixed)


def _seq2seq_class(model_type: str) -> type:
    """The class Transformers' auto mapping names for a speech-to-text ``model_type``."""
    import transformers
    from transformers.models.auto import modeling_auto

    return getattr(transformers, modeling_auto.MODEL_FOR_SPEECH_SEQ_2_SEQ_MAPPING_NAMES[model_type])


def _check_generate_language(model_class: type, call: TranscriptionCall) -> None:
    """Refuse a model whose ``generate`` takes a language Pumas has no value for.

    Such a model would guess the language.
    """
    declared = [name for name in _parameters(model_class.generate) if "lang" in name]
    if call.language is None and declared and "language" not in declared:
        raise ModelLoadRefusal(
            f"{model_class.__name__} needs {', '.join(declared)} to transcribe, which Pumas "
            "does not provide"
        )


def _generate_language(model, call: TranscriptionCall, language: str) -> str | None:
    """The language to pass to ``generate``, or None when it is not to be told one."""
    if call.language is not None or not _accepts(model.generate, "language"):
        return None
    generation = getattr(model, "generation_config", None)
    if getattr(generation, "is_multilingual", None) is not False:
        return language
    # An English-only Whisper model refuses to be told any language, even its own.
    if language != "en":
        raise ValueError(f"This model transcribes English only, not language {language!r}")
    return None


def _missing_recording_settings(root: Path) -> str | None:
    """Which file with the recording settings a readable package lacks, if any.

    Transformers reads them from ``preprocessor_config.json``, or from a section
    of ``processor_config.json`` that not every package's file has.
    """
    # A package that is gone altogether (a drive went away) is not incomplete.
    if not (root / "config.json").is_file() or (root / "preprocessor_config.json").is_file():
        return None
    combined = root / "processor_config.json"
    if not combined.is_file():
        return "neither preprocessor_config.json nor processor_config.json"
    try:
        settings = json.loads(combined.read_bytes())
    except (OSError, ValueError):
        return None
    if not isinstance(settings, dict) or {"feature_extractor", "audio_processor"} & set(settings):
        return None
    return "no preprocessor_config.json, and no recording settings in its processor_config.json"


def load_speech_model(model_path: Path, device: Any, task: str) -> SpeechModel:
    """Load a package for ``task`` from local files, without repository code."""
    _supported_device(device)
    root, config = package_config(model_path)
    kind = architecture_task(config["model_type"], task)
    try:
        return _load(root, device, kind, config["model_type"])
    except ImportError as error:
        # A package the architecture needs (librosa for some feature
        # extractors, for example) is missing from this runtime.
        missing = error.name or _named_library(str(error))
        logger.warning("A speech model needs a package this runtime lacks", exc_info=error)
        raise SpeechRuntimeUnsupported(_missing_package(missing)) from error
    except OSError as error:
        missing = _missing_recording_settings(root) if kind != "waveform" else None
        if missing is not None:
            raise ModelLoadRefusal(
                f"This package has {missing}, so nothing says how to prepare a recording for "
                "the model; get a complete copy of the model"
            ) from error
        raise ModelLoadRefusal(
            "The installed Transformers could not read this package's processor or weights; "
            "inspect the runtime log"
        ) from error


def _load(root: Path, device: Any, kind: str, model_type: str) -> SpeechModel:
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
    # A model Pumas cannot call is refused before its weights load.
    call = transcription_call(processor)
    if kind == "seq2seq":
        _check_generate_language(_seq2seq_class(model_type), call)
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
    return SpeechModel(SPEECH_RECOGNITION, model, processor, limit, call)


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


def _safe_failure(
    kind: type,
    owner,
    error: Exception,
    *,
    language: str | None = None,
    speaker_id: int | None = None,
    given: str = "recording",
) -> Exception:
    """The caller-safe ``kind`` of failure for ``error``, which ``owner`` raised.

    ``language`` or ``speaker_id`` is the one this call passed. It is the only
    value of the call the caller chose besides what was ``given``, so a
    ``ValueError`` is answered as a request refusal. A package this runtime
    lacks is ``SpeechCallRefused`` whoever asked for it.
    """
    name = type(owner).__name__
    logger.warning("%s failed on a speech request", name, exc_info=error)
    if isinstance(error, ImportError):
        missing = error.name or _named_library(str(error)) or "a package"
        return SpeechCallRefused(
            f"{name} needs {missing}, which this Torch runtime does not include "
            "(details are in the Torch runtime log)"
        )
    if language is not None and isinstance(error, ValueError):
        return ValueError(
            f"{name} did not take this recording with language {language!r}; the model or its "
            "generation_config.json may not support it (details are in the Torch runtime log)"
        )
    if speaker_id is not None and isinstance(error, ValueError):
        return ValueError(
            f"{name} did not take this {given} with speaker_id {speaker_id}; the model may not "
            "have that speaker (details are in the Torch runtime log)"
        )
    return kind(
        f"{name} could not process the {given} ({type(error).__name__}); "
        "details are in the Torch runtime log"
    )


def _generated(sequences: list, inputs: dict) -> list[tuple[list, int]]:
    """Each sequence without the prompt it repeats, and how many of the tokens
    left at its front were not generated.

    Most models' ``generate`` returns the prompt before the new tokens. Without
    a prompt among the inputs, a decoder still begins with its start token,
    which decodes to nothing and is left in place.
    """
    prompt = inputs.get("decoder_input_ids")
    if prompt is None:
        prompt = inputs.get("input_ids")
    if prompt is None:
        return [(list(sequence), 1) for sequence in sequences]
    found = []
    for sequence, row in zip(sequences, prompt.tolist(), strict=True):
        repeats = list(sequence[: len(row)]) == list(row)
        found.append((list(sequence[len(row) :] if repeats else sequence), 0))
    return found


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
    parameter for it; a model that takes none transcribes as it was trained.
    ``finish_reason`` is ``"length"`` whenever generation reached the token
    bound and ``"stop"`` when it ended on an end-of-sequence token before that.
    CTC models decode in one pass and always report ``"stop"``.

    A recording the processor does not take raises ``SpeechCallRefused`` and a
    failure after that ``SpeechModelFailed``, or either ``ValueError`` when the
    language may be the cause. None carries the library's own text.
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
    call = loaded.call
    failure = None
    output = None
    try:
        try:
            inputs = call.prepare(audio, language)
        except _CALL_ERRORS as error:
            raise _safe_failure(
                SpeechCallRefused, processor, error, language=language if call.language else None
            ) from error
        _check_cancel(cancel)
        inputs = inputs.to(model.device, dtype=model.dtype)
        inputs = _forward_inputs(model, inputs)
        generate_options = {}
        if loaded.max_new_tokens is not None:
            from transformers import StoppingCriteria, StoppingCriteriaList

            class CancelCriterion(StoppingCriteria):
                def __call__(self, input_ids, scores, **kwargs):
                    return cancel.is_set()

            told = _generate_language(model, call, language)
            if told is not None:
                generate_options["language"] = told
        try:
            with torch.inference_mode():
                if loaded.max_new_tokens is None:
                    output = model(**inputs).logits.argmax(dim=-1)
                else:
                    output = model.generate(
                        **inputs,
                        max_new_tokens=loaded.max_new_tokens,
                        stopping_criteria=StoppingCriteriaList([CancelCriterion()]),
                        **generate_options,
                    )
        except _CALL_ERRORS as error:
            raise _safe_failure(
                SpeechModelFailed, model, error, language=generate_options.get("language")
            ) from error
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
        generated = _generated(sequences, inputs)
        reasons = {
            _finish_reason(sequence, prefix_length, loaded.max_new_tokens)
            for sequence, prefix_length in generated
        }
        finish_reason = "length" if "length" in reasons else "stop"
        output = [sequence for sequence, _ in generated]
    try:
        texts = processor.batch_decode(output, skip_special_tokens=True)
        # A model that writes more than the words says how to take them out.
        extract = getattr(processor, "extract_transcription", None)
        if callable(extract):
            texts = extract(texts)
    except _CALL_ERRORS as error:
        raise _safe_failure(SpeechModelFailed, processor, error) from error
    text = " ".join(part.strip() for part in texts if isinstance(part, str)).strip()
    if len(text.encode("utf-8")) > MAX_TEXT_BYTES:
        raise ValueError("Speech recognition returned an oversized transcript")
    return text, finish_reason


def synthesize(loaded: SpeechModel, text: str, speaker_id: int | None, cancel: Event) -> dict:
    """Speak ``text``; return the audio primitive as float PCM.

    The result is ``{"encoding": "pcm_f32le", "sample_rate_hz", "channels",
    "sample_count", "data_base64"}`` at the model's own sample rate, with
    samples clipped to [-1, 1]. A model that fails on the text raises
    ``SpeechModelFailed``, ``ValueError`` when the speaker may be the cause, or
    ``SpeechCallRefused`` when a package is missing, without the library's own
    text.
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
        try:
            with torch.inference_mode():
                output = synthesizer(text, **options)
        except _CALL_ERRORS as error:
            raise _safe_failure(
                SpeechModelFailed, synthesizer.model, error, speaker_id=speaker_id, given="text"
            ) from error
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
