"""Text generation with a loaded Transformers model.

What a request may set is found in the loaded model: its context in its config,
its chat format and thinking switches in its chat template, its sampling
defaults and end tokens in its generation config. Nothing here knows a model by
name. :func:`generate_text` runs on a worker thread, under the slot's device
lease; ``openai_api`` owns the lease, the thread and the wire format.
"""

import logging
import re
import secrets
import threading
from collections.abc import Callable
from contextlib import nullcontext
from dataclasses import dataclass, field
from typing import Any, Literal, NamedTuple

import torch

from validation import ModelLoadRefusal

logger = logging.getLogger(__name__)

# Config fields that name a causal model's maximum sequence length, in the
# order transformers architectures use them.
_POSITION_LIMIT_FIELDS = (
    "max_position_embeddings",
    "n_positions",
    "max_sequence_length",
    "seq_length",
    "n_ctx",
)
# Names a chat template reads that Transformers supplies, not the caller.
_SUPPLIED_VARIABLES = frozenset(
    {"messages", "add_generation_prompt", "raise_exception", "strftime_now"}
)
# How many of the prompt's last tokens the first new ones are decoded with, so
# that a word's leading space and a split character come out right.
_DECODE_CONTEXT_TOKENS = 6
_REPLACEMENT_CHARACTER = "\ufffd"

# "length" when the token limit ended the answer, "stop" when the model or a
# stop sequence did.
FinishReason = Literal["stop", "length"]


class TextGenerationCancelled(RuntimeError):
    """The worker observed cancellation and stopped generating."""


class RequestRefused(ValueError):
    """The loaded model cannot do what the request asks; the message is caller-safe."""

    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code


class _AnswerComplete(Exception):
    """A stop sequence ended the answer; ``generate`` has nothing left to do."""


@dataclass(frozen=True)
class TextFacts:
    """What a loaded text model declares about itself."""

    # Without a chat template there is no format to put messages in.
    chat: bool
    # What the chat template reads beyond the messages, such as
    # ``enable_thinking``, ``reasoning_effort`` or ``tools``.
    template_variables: tuple[str, ...]
    # In tokens, prompt and answer together; None when the config names none.
    context_length: int | None

    def to_dict(self) -> dict:
        return {
            "chat": self.chat,
            "template_variables": list(self.template_variables),
            "context_length": self.context_length,
        }


@dataclass(frozen=True)
class TextRequest:
    """One checked request: ``prompt`` or ``messages``. None means not stated."""

    prompt: str | None = None
    messages: list[dict[str, Any]] | None = None
    template_variables: dict[str, Any] = field(default_factory=dict)
    reasoning_effort: str | None = None
    max_tokens: int | None = None
    temperature: float | None = None
    top_p: float | None = None
    top_k: int | None = None
    min_p: float | None = None
    repetition_penalty: float | None = None
    presence_penalty: float | None = None
    frequency_penalty: float | None = None
    seed: int | None = None
    stop: tuple[str, ...] = ()


class GeneratedText(NamedTuple):
    """One answer, with the token counts of the sequence the model worked on.

    ``prompt_tokens`` includes what the tokenizer adds, such as a start token,
    and ``completion_tokens`` the end-of-sequence token, which ``text`` omits.
    """

    text: str
    finish_reason: FinishReason
    prompt_tokens: int
    completion_tokens: int


# --- What a loaded model declares ---


def text_facts(model: Any, tokenizer: Any) -> TextFacts:
    template = _chat_template(tokenizer)
    limit = model_position_limit(model)
    return TextFacts(
        chat=template is not None,
        template_variables=() if template is None else _template_variables(template, tokenizer),
        context_length=None if limit is None else limit[0],
    )


def model_position_limit(model: Any) -> tuple[int, str] | None:
    """Return the model's maximum sequence length and the config field naming it."""
    config = getattr(model, "config", None)
    # A multimodal config keeps its language model's fields one level down.
    text_config = getattr(config, "get_text_config", None)
    if callable(text_config):
        config = text_config()
    for name in _POSITION_LIMIT_FIELDS:
        value = getattr(config, name, None)
        if isinstance(value, int) and not isinstance(value, bool) and value > 0:
            return value, name
    return None


def _chat_template(tokenizer: Any) -> str | None:
    resolve = getattr(tokenizer, "get_chat_template", None)
    if resolve is None:
        return None
    try:
        return resolve()
    except ValueError:
        # No template, or several with no default one.
        return None


def _template_variables(template: str, tokenizer: Any) -> tuple[str, ...]:
    """The names a caller may give ``template``, read from the template itself."""
    from jinja2 import Environment, TemplateError, meta

    # Transformers' own tag; it marks the answer in training data.
    source = re.sub(r"\{%[-+]?\s*(?:end)?generation\s*[-+]?%\}", "", template)
    environment = Environment(autoescape=False, extensions=["jinja2.ext.loopcontrols"])
    try:
        names = meta.find_undeclared_variables(environment.parse(source))
    except TemplateError:
        logger.warning("The chat template's variables cannot be read", exc_info=True)
        return ()
    supplied = _SUPPLIED_VARIABLES | set(environment.globals)
    supplied |= set(getattr(tokenizer, "special_tokens_map", None) or {})
    return tuple(sorted(names - supplied))


def require_runnable(loaded: Any) -> None:
    """Refuse a model whose first step needs code this runtime lacks.

    Transformers loads such a model without complaint. An FP8 checkpoint, for
    one, needs compiled kernels from the Hugging Face Hub, which Pumas keeps
    runtimes from fetching; every request to it would fail.
    """
    needs = None
    try:
        with torch.no_grad():
            loaded.model(input_ids=torch.zeros((1, 1), dtype=torch.long, device=loaded.device))
    except ImportError as error:
        logger.warning("The model needs code that this runtime lacks", exc_info=True)
        needs = error.name or "compiled code that is not part of it"
    # Raised here, the refusal does not carry the error, whose frames hold the model.
    if needs is not None:
        raise ModelLoadRefusal(f"The Torch runtime cannot run this model: it needs {needs}")


# --- One generation ---


def generate_text(
    loaded: Any,
    request: TextRequest,
    cancel: threading.Event,
    emit: Callable[[str], None] | None = None,
) -> GeneratedText:
    """Generate one answer, and ``emit`` its text piece by piece as it grows.

    The pieces joined are the answer's text. Setting ``cancel`` ends the work
    at the next token with :class:`TextGenerationCancelled`.
    """
    model, tokenizer = loaded.model, loaded.tokenizer
    if cancel.is_set():
        raise TextGenerationCancelled("Text generation stopped")
    inputs = _inputs(loaded, request).to(loaded.device)
    prompt_tokens = inputs["input_ids"].shape[-1]
    max_tokens = _output_limit(model, prompt_tokens, request.max_tokens)
    stop_texts, stop_tokens = _stops(tokenizer, request.stop)
    ends = _end_tokens(model, tokenizer) | stop_tokens
    answer = _Answer(
        _Detokenizer(tokenizer, inputs["input_ids"][0].tolist()),
        stop_texts,
        ends,
        cancel,
        emit,
    )
    options = _sampling(model, request)
    penalties = _penalties(request, prompt_tokens)
    if penalties is not None:
        options["logits_processor"] = penalties
    if ends:
        options["eos_token_id"] = sorted(ends)
    _seed(loaded.device, request.seed)
    try:
        with torch.no_grad():
            model.generate(
                input_ids=inputs["input_ids"],
                attention_mask=inputs.get("attention_mask"),
                max_new_tokens=max_tokens,
                num_beams=1,
                num_return_sequences=1,
                streamer=answer,
                tokenizer=tokenizer,
                **options,
            )
    except _AnswerComplete:
        pass
    if cancel.is_set():
        raise TextGenerationCancelled("Text generation stopped")
    text = answer.finish()
    return GeneratedText(
        text=text,
        finish_reason=_finish_reason(model, answer, max_tokens),
        prompt_tokens=prompt_tokens,
        completion_tokens=answer.tokens,
    )


def _inputs(loaded: Any, request: TextRequest):
    tokenizer = loaded.tokenizer
    if request.messages is None:
        inputs = tokenizer(request.prompt, return_tensors="pt")
    else:
        from jinja2 import TemplateError

        variables = _chat_variables(loaded.text, request)
        try:
            inputs = tokenizer.apply_chat_template(
                request.messages,
                add_generation_prompt=True,
                tokenize=True,
                return_dict=True,
                return_tensors="pt",
                **variables,
            )
        except TemplateError as error:
            # The template's author wrote the reason, such as the order of roles.
            raise RequestRefused(
                "invalid_request", f"The model's chat template refuses these messages: {error}"
            ) from None
        except (AttributeError, KeyError, TypeError, ValueError):
            # A value of a kind the template does not work with. The library's
            # own words stay in the log.
            logger.warning("The chat template could not be rendered", exc_info=True)
            given = ", ".join(f"chat_template_kwargs.{name}" for name in variables)
            raise RequestRefused(
                "invalid_request",
                "The model's chat template cannot work with the value or kind of "
                f"{given or 'these messages'}",
            ) from None
    if inputs["input_ids"].shape[-1] == 0:
        raise RequestRefused("invalid_request", "The prompt is empty: it gives no tokens")
    return inputs


def _chat_variables(facts: TextFacts, request: TextRequest) -> dict[str, Any]:
    """What the request gives the chat template, refusing what it does not read."""
    if not facts.chat:
        raise RequestRefused(
            "unsupported_model",
            "This model has no chat template, so it takes no messages; use /v1/completions",
        )
    known = facts.template_variables
    variables = dict(request.template_variables)
    if "tools" in variables:
        raise RequestRefused(
            "invalid_request",
            "chat_template_kwargs.tools: the Torch runtime reads no tool calls out of an answer",
        )
    for name in variables:
        if name not in known:
            reads = ", ".join(other for other in known if other != "tools") or "no variables"
            raise RequestRefused(
                "invalid_request",
                f"chat_template_kwargs.{name}: this model's chat template does not read it; "
                f"it reads {reads}",
            )
    effort = request.reasoning_effort
    if effort is None:
        return variables
    if "enable_thinking" in known and effort == "none":
        asked = {"enable_thinking": False}
    elif "reasoning_effort" in known:
        asked = {"reasoning_effort": effort}
        if "enable_thinking" in known:
            asked["enable_thinking"] = True
    elif "enable_thinking" in known:
        raise RequestRefused(
            "invalid_request",
            f"reasoning_effort: this model's chat template turns thinking on or off and takes "
            f"no level such as '{effort}'; send 'none', or chat_template_kwargs.enable_thinking",
        )
    else:
        raise RequestRefused(
            "invalid_request", "reasoning_effort: this model's chat template does not read it"
        )
    if "reasoning_effort" in variables:
        asked["reasoning_effort"] = effort
    for name, value in asked.items():
        if variables.setdefault(name, value) != value:
            raise RequestRefused(
                "invalid_request",
                f"reasoning_effort '{effort}' and chat_template_kwargs.{name} disagree; "
                "send one of them",
            )
    return variables


def _output_limit(model: Any, prompt_tokens: int, max_tokens: int | None) -> int:
    """How many tokens the answer may have; refuse, never truncate, what cannot fit."""
    limit = model_position_limit(model)
    if limit is None:
        if max_tokens is None:
            raise RequestRefused(
                "invalid_request", "max_tokens is required: this model names no context length"
            )
        return max_tokens
    positions, name = limit
    room = positions - prompt_tokens
    if max_tokens is None and room >= 1:
        return room
    if max_tokens is None or max_tokens > room:
        asked = "" if max_tokens is None else f" and max_tokens is {max_tokens}"
        advice = f" or lower max_tokens to at most {room}" if room >= 1 else ""
        raise RequestRefused(
            "context_length_exceeded",
            f"The prompt is {prompt_tokens} tokens{asked}, which does not fit this model's "
            f"{positions}-token context ({name}). Shorten the prompt{advice}.",
        )
    return max_tokens


def _token_ids(value: Any) -> set[int]:
    if value is None:
        return set()
    return set(value) if isinstance(value, (list, tuple)) else {value}


def _end_tokens(model: Any, tokenizer: Any) -> set[int]:
    config = getattr(model, "generation_config", None)
    return _token_ids(getattr(config, "eos_token_id", None)) | _token_ids(
        getattr(tokenizer, "eos_token_id", None)
    )


def _stops(tokenizer: Any, stop: tuple[str, ...]) -> tuple[tuple[str, ...], set[int]]:
    """The stop sequences to find in the text, and the tokens that are one.

    An answer's text leaves special tokens out, so one of those can only be
    found as a token.
    """
    if not stop:
        return (), set()
    added = getattr(tokenizer, "added_tokens_decoder", None) or {}
    special = {token.content: number for number, token in added.items() if token.special}
    for text in stop:
        for name in special:
            if name in text and text not in special:
                raise RequestRefused(
                    "invalid_request",
                    f"stop: {text!r} holds the special token {name} beside other text, and an "
                    f"answer's text leaves special tokens out; send {name!r} alone",
                )
    # A model may also spell such a name with ordinary tokens.
    return stop, {special[text] for text in stop if text in special}


def _finish_reason(model: Any, answer: "_Answer", max_tokens: int) -> FinishReason:
    """An end token that is also the last one allowed is the model's own end,
    unless the model's config forces one there: then the limit ended the answer."""
    if answer.tokens < max_tokens or answer.stopped:
        return "stop"
    config = getattr(model, "generation_config", None)
    forced = _token_ids(getattr(config, "forced_eos_token_id", None))
    ended = answer.end_token is not None and answer.end_token not in forced
    return "stop" if ended else "length"


def _sampling(model: Any, request: TextRequest) -> dict[str, Any]:
    """The request's sampling; what it omits is the model's own default."""
    config = getattr(model, "generation_config", None)

    def value(name: str, otherwise: Any) -> Any:
        stated = getattr(request, name)
        if stated is None:
            stated = getattr(config, name, None)
        return otherwise if stated is None else stated

    options: dict[str, Any] = {"repetition_penalty": value("repetition_penalty", 1.0)}
    temperature = value("temperature", 1.0)
    chosen = (request.temperature, request.top_p, request.top_k, request.min_p)
    if getattr(config, "do_sample", None) is False and chosen == (None,) * 4:
        # The model's own default is its likeliest token.
        temperature = 0
    options["do_sample"] = temperature > 0
    if temperature > 0:
        options["temperature"] = float(temperature)
        options["top_p"] = float(value("top_p", 1.0))
        # Transformers would choose 50 when nobody chose; 0 is every token.
        options["top_k"] = max(value("top_k", 0), 0)
        options["min_p"] = float(value("min_p", 0.0))
    return options


def _penalties(request: TextRequest, prompt_tokens: int):
    """OpenAI's presence and frequency penalties, which count the answer's tokens."""
    presence, frequency = request.presence_penalty or 0.0, request.frequency_penalty or 0.0
    if not presence and not frequency:
        return None
    from transformers import LogitsProcessor, LogitsProcessorList

    class AnswerPenalties(LogitsProcessor):
        def __call__(self, input_ids, scores):
            answer = input_ids[:, prompt_tokens:]
            counts = torch.zeros_like(scores).scatter_add_(
                1, answer, torch.ones_like(answer, dtype=scores.dtype)
            )
            return scores - frequency * counts - presence * (counts > 0)

    return LogitsProcessorList([AnswerPenalties()])


def _seed(device: Any, seed: int | None) -> None:
    """Seed the generator of ``device``, which the caller's lease covers.

    An answer without a seed gets a fresh one: it must not go on from the
    numbers an earlier request's seed began.
    """
    seed = secrets.randbits(63) if seed is None else seed
    if device.type == "cpu":
        torch.default_generator.manual_seed(seed)
        return
    backend = getattr(torch, device.type)
    scope = getattr(backend, "device", None)
    with nullcontext() if scope is None else scope(device):
        backend.manual_seed(seed)


class _Answer:
    """The streamer ``generate`` hands each token to: text, counts and the end."""

    def __init__(self, detokenizer, stop, ends, cancel, emit):
        self._detokenizer = detokenizer
        self._stop = _StopSequences(stop)
        self._ends = ends
        self._cancel = cancel
        self._emit = emit
        self._pieces: list[str] = []
        self._prompt_seen = False
        self.tokens = 0
        # The end token that ended the answer.
        self.end_token: int | None = None

    @property
    def stopped(self) -> bool:
        """Whether a stop sequence ended the answer."""
        return self._stop.found

    def put(self, value) -> None:
        if self._cancel.is_set():
            raise TextGenerationCancelled("Text generation stopped")
        if not self._prompt_seen:
            # ``generate`` begins with the prompt.
            self._prompt_seen = True
            return
        for token in value.tolist():
            if self.end_token is not None:
                return
            self.tokens += 1
            if token in self._ends:
                self.end_token = token
                return
            self._add(self._stop.feed(self._detokenizer.add(token)))
            if self.stopped:
                raise _AnswerComplete

    def end(self) -> None:
        """``generate`` is done; :meth:`finish` completes the text, also after a stop."""

    def finish(self) -> str:
        if not self.stopped:
            self._add(self._stop.feed(self._detokenizer.rest()))
            self._add(self._stop.rest())
        return "".join(self._pieces)

    def _add(self, text: str) -> None:
        if text:
            self._pieces.append(text)
            if self._emit is not None:
                self._emit(text)


class _Detokenizer:
    """Text of a growing token sequence.

    A token is decoded beside the ones before it, and held back while it ends
    in an incomplete character.
    """

    def __init__(self, tokenizer: Any, prompt: list[int]):
        self._tokenizer = tokenizer
        self._ids = prompt[-_DECODE_CONTEXT_TOKENS:]
        # It must not begin inside a character, which has up to 4 bytes: some
        # tokenizers then lose the whole run of bytes, the answer's too.
        for begin in range(_DECODE_CONTEXT_TOKENS, _DECODE_CONTEXT_TOKENS + 4):
            context = prompt[-begin:]
            if not self._decode(context).startswith(_REPLACEMENT_CHARACTER):
                self._ids = context
                break
        self._start = 0
        self._read = len(self._ids)

    def add(self, token: int) -> str:
        self._ids.append(token)
        return self._new_text(partial=False)

    def rest(self) -> str:
        return self._new_text(partial=True)

    def _new_text(self, *, partial: bool) -> str:
        before = self._decode(self._ids[self._start : self._read])
        now = self._decode(self._ids[self._start :])
        if len(now) <= len(before) or (now.endswith(_REPLACEMENT_CHARACTER) and not partial):
            return ""
        self._start, self._read = self._read, len(self._ids)
        return now[len(before) :]

    def _decode(self, ids: list[int]) -> str:
        return self._tokenizer.decode(
            ids, skip_special_tokens=True, clean_up_tokenization_spaces=False
        )


class _StopSequences:
    """Cuts a text at the first stop sequence, which may span several pieces."""

    def __init__(self, stop: tuple[str, ...]):
        self._stop = stop
        self._held = ""
        self.found = False

    def feed(self, text: str) -> str:
        """The part of the text so far that no stop sequence can claim any more."""
        if not self._stop:
            return text
        self._held += text
        starts = [at for at in (self._held.find(stop) for stop in self._stop) if at >= 0]
        if starts:
            self.found = True
            text, self._held = self._held[: min(starts)], ""
            return text
        keep = max(_overlap(self._held, stop) for stop in self._stop)
        cut = len(self._held) - keep
        text, self._held = self._held[:cut], self._held[cut:]
        return text

    def rest(self) -> str:
        text, self._held = self._held, ""
        return text


def _overlap(text: str, stop: str) -> int:
    """How many of the last characters of ``text`` begin ``stop``."""
    for length in range(min(len(text), len(stop) - 1), 0, -1):
        if stop.startswith(text[-length:]):
            return length
    return 0
