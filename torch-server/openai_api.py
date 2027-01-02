"""OpenAI-shaped text-generation API endpoints.

Provides /v1/models, /v1/chat/completions, and /v1/completions.

Each request has a :class:`_Generation`: a task that waits for the slot's device
lease, runs the model on a worker thread and lets the lease go only once that
thread has stopped. A client that leaves, or an owner that cancels, stops the
worker at its next token; the event loop keeps answering /health and the
control routes meanwhile.
"""

import asyncio
import json
import logging
import threading
import time
import uuid
from typing import Annotated, Any, Literal

import torch
from fastapi import APIRouter, HTTPException, Request
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse, StreamingResponse
from fastapi.routing import APIRoute
from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

from text_generation import (
    FinishReason,
    GeneratedText,
    RequestRefused,
    TextGenerationCancelled,
    TextRequest,
    generate_text,
)
from validation import MODEL_NAME_MAX_LENGTH

logger = logging.getLogger(__name__)

_POLL_SECONDS = 0.1


def failure(status: int, code: str, message: str) -> HTTPException:
    """A refusal with a stable code and a caller-safe reason."""
    return HTTPException(status_code=status, detail={"code": code, "message": message})


def _openai_error(refusal: HTTPException) -> dict:
    """The refusal as OpenAI clients read it."""
    return {
        "message": refusal.detail["message"],
        "type": "invalid_request_error" if refusal.status_code < 500 else "server_error",
        "code": refusal.detail["code"],
    }


def _validation_reason(error: RequestValidationError) -> str:
    """Each field at fault, and why."""
    reasons = []
    for problem in error.errors():
        where = ".".join(str(part) for part in problem["loc"] if part != "body")
        why = problem["msg"].removeprefix("Value error, ")
        if problem["type"] == "extra_forbidden":
            why = "the Torch runtime does not take this field"
        reasons.append(f"{where}: {why}" if where else why)
    return "; ".join(reasons)


class _OpenAiRoute(APIRoute):
    """Refuses with OpenAI's ``error``, beside the ``detail`` of the other routes."""

    def get_route_handler(self):
        handler = super().get_route_handler()

        async def answer(request: Request):
            try:
                return await handler(request)
            except RequestValidationError as error:
                refusal = failure(400, "invalid_request", _validation_reason(error))
            except HTTPException as error:
                refusal = error
            return JSONResponse(
                status_code=refusal.status_code,
                content={"detail": refusal.detail, "error": _openai_error(refusal)},
            )

        return answer


router = APIRouter(route_class=_OpenAiRoute)


# --- Request/Response Models ---

# What OpenAI's API has and this runtime does not: the values that ask for
# nothing, and why any other is refused.
_NO_TOOLS = "the Torch runtime reads no tool calls out of an answer; send the request without tools"
_NO_LOGPROBS = "the Torch runtime does not report token probabilities"
_NOT_OFFERED: dict[str, tuple[tuple[Any, ...], str]] = {
    "tools": (([],), _NO_TOOLS),
    "tool_choice": (("none", "auto"), _NO_TOOLS),
    "functions": (([],), _NO_TOOLS),
    "function_call": (("none", "auto"), _NO_TOOLS),
    "response_format": (
        ({"type": "text"},),
        "the Torch runtime cannot hold an answer to a format; ask for it in the prompt",
    ),
    "logprobs": ((False,), _NO_LOGPROBS),
    "top_logprobs": ((), _NO_LOGPROBS),
    "logit_bias": (({},), "the Torch runtime does not weigh single tokens"),
    "n": ((1,), "the Torch runtime gives one answer to a request"),
    "best_of": ((1,), "the Torch runtime gives one answer to a request"),
    "echo": ((False,), "the Torch runtime returns only the new text"),
    "suffix": (("",), "the Torch runtime only continues a text"),
    "modalities": ((["text"],), "the Torch runtime answers chats with text only"),
}
# OpenAI's fields that do not change the answer.
_WITHOUT_EFFECT = frozenset(
    {
        "metadata",
        "parallel_tool_calls",
        "prompt_cache_key",
        "prompt_cache_retention",
        "safety_identifier",
        "service_tier",
        "store",
        "user",
    }
)


def _same(value: Any, other: Any) -> bool:
    """Equality that tells 1 from True."""
    return type(value) is type(other) and value == other


class ClosedRequestModel(BaseModel):
    """Reject input outside the explicitly supported request contract."""

    model_config = ConfigDict(extra="forbid", strict=True)


class TextPart(ClosedRequestModel):
    type: Literal["text"]
    text: str


class ChatMessage(ClosedRequestModel):
    @model_validator(mode="before")
    @classmethod
    def drop_what_is_not_stated(cls, message: Any) -> Any:
        # OpenAI's clients repeat an answer with its empty fields as null.
        if not isinstance(message, dict):
            return message
        return {name: value for name, value in message.items() if value is not None}

    role: Literal["system", "user", "assistant"]
    content: str | list[TextPart]
    # Read by the chat templates that know them.
    name: str | None = None
    reasoning_content: str | None = None

    def for_template(self) -> dict[str, Any]:
        content = self.content
        if not isinstance(content, str):
            content = "\n".join(part.text for part in content)
        message = {"role": self.role, "content": content}
        for name in ("name", "reasoning_content"):
            if (value := getattr(self, name)) is not None:
                message[name] = value
        return message


class StreamOptions(ClosedRequestModel):
    include_usage: bool | None = None


class TextGenerationRequest(ClosedRequestModel):
    """What chat and completions share. What is omitted is the model's default."""

    model: str = Field(min_length=1, max_length=MODEL_NAME_MAX_LENGTH)
    max_tokens: int | None = Field(default=None, ge=1)
    temperature: float | None = Field(default=None, ge=0.0, le=2.0)
    top_p: float | None = Field(default=None, gt=0.0, le=1.0)
    # 0 and -1 keep every token.
    top_k: int | None = Field(default=None, ge=-1)
    min_p: float | None = Field(default=None, ge=0.0, le=1.0)
    repetition_penalty: float | None = Field(default=None, gt=0.0)
    presence_penalty: float | None = Field(default=None, ge=-2.0, le=2.0)
    frequency_penalty: float | None = Field(default=None, ge=-2.0, le=2.0)
    seed: int | None = Field(default=None, ge=0, lt=2**63)
    stop: str | list[Annotated[str, Field(min_length=1)]] | None = None
    stream: bool | None = None
    stream_options: StreamOptions | None = None

    @model_validator(mode="before")
    @classmethod
    def refuse_what_is_not_offered(cls, body: Any) -> Any:
        if not isinstance(body, dict):
            return body
        fields = {}
        for name, value in body.items():
            # OpenAI reads null as not stated.
            if value is None or name in _WITHOUT_EFFECT:
                continue
            if name in _NOT_OFFERED:
                neutral, reason = _NOT_OFFERED[name]
                if not any(_same(value, other) for other in neutral):
                    raise ValueError(f"{name}: {reason}")
                continue
            fields[name] = value
        return fields

    @field_validator("model")
    @classmethod
    def validate_model_identity(cls, value: str) -> str:
        if value.isspace():
            raise ValueError("model must not be blank")
        return value

    def _request(self, **prompt: Any) -> TextRequest:
        stop = self.stop
        if stop is None or stop == "":
            stop = ()
        elif isinstance(stop, str):
            stop = (stop,)
        return TextRequest(
            max_tokens=self.max_tokens,
            temperature=self.temperature,
            top_p=self.top_p,
            top_k=self.top_k,
            min_p=self.min_p,
            repetition_penalty=self.repetition_penalty,
            presence_penalty=self.presence_penalty,
            frequency_penalty=self.frequency_penalty,
            seed=self.seed,
            stop=tuple(stop),
            **prompt,
        )


class ChatCompletionRequest(TextGenerationRequest):
    messages: list[ChatMessage] = Field(min_length=1)
    max_completion_tokens: int | None = Field(default=None, ge=1)
    reasoning_effort: str | None = Field(default=None, min_length=1)
    chat_template_kwargs: dict[str, Any] | None = None

    @model_validator(mode="after")
    def validate_one_output_limit(self) -> "ChatCompletionRequest":
        # OpenAI's newer name for the same limit.
        if self.max_completion_tokens is not None:
            if self.max_tokens not in (None, self.max_completion_tokens):
                raise ValueError("max_tokens and max_completion_tokens differ; send one of them")
            self.max_tokens = self.max_completion_tokens
        return self

    def text_request(self) -> TextRequest:
        return self._request(
            messages=[message.for_template() for message in self.messages],
            template_variables=self.chat_template_kwargs or {},
            reasoning_effort=self.reasoning_effort,
        )


class CompletionRequest(TextGenerationRequest):
    prompt: str

    @field_validator("prompt", mode="before")
    @classmethod
    def one_text(cls, value: Any) -> Any:
        if isinstance(value, list):
            if len(value) != 1 or not isinstance(value[0], str):
                raise ValueError("the Torch runtime takes one prompt, as text")
            return value[0]
        return value

    def text_request(self) -> TextRequest:
        return self._request(prompt=self.prompt)


class AssistantMessage(BaseModel):
    role: Literal["assistant"]
    content: str


class ChatChoice(BaseModel):
    index: int = 0
    message: AssistantMessage
    finish_reason: FinishReason


class CompletionChoice(BaseModel):
    index: int = 0
    text: str
    finish_reason: FinishReason


class UsageInfo(BaseModel):
    prompt_tokens: int
    completion_tokens: int
    total_tokens: int


class ChatCompletionResponse(BaseModel):
    id: str
    object: str = "chat.completion"
    created: int
    model: str
    choices: list[ChatChoice]
    usage: UsageInfo


class CompletionResponse(BaseModel):
    id: str
    object: str = "text_completion"
    created: int
    model: str
    choices: list[CompletionChoice]
    usage: UsageInfo


# --- Endpoints ---


@router.get("/models")
async def list_models(request: Request):
    """List loaded models in OpenAI format."""
    manager = request.app.state.model_manager
    model_names = manager.list_model_names()

    return {
        "object": "list",
        "data": [
            {
                "id": name,
                "object": "model",
                "created": int(time.time()),
                "owned_by": "local",
            }
            for name in model_names
        ],
    }


@router.post("/chat/completions")
async def chat_completions(req: ChatCompletionRequest, request: Request):
    """Answer a chat, whole or streamed."""
    if req.stream:
        return await _streamed(request, req, _ChatChunks(req.model))
    answer = await _whole(request, req)
    return ChatCompletionResponse(
        id=_answer_id("chatcmpl"),
        created=int(time.time()),
        model=req.model,
        choices=[
            ChatChoice(
                message=AssistantMessage(role="assistant", content=answer.text),
                finish_reason=answer.finish_reason,
            )
        ],
        usage=_usage(answer),
    )


@router.post("/completions")
async def completions(req: CompletionRequest, request: Request):
    """Continue one text, whole or streamed."""
    if req.stream:
        return await _streamed(request, req, _CompletionChunks(req.model))
    answer = await _whole(request, req)
    return CompletionResponse(
        id=_answer_id("cmpl"),
        created=int(time.time()),
        model=req.model,
        choices=[CompletionChoice(text=answer.text, finish_reason=answer.finish_reason)],
        usage=_usage(answer),
    )


def _answer_id(prefix: str) -> str:
    return f"{prefix}-{uuid.uuid4().hex}"


def _usage(answer: GeneratedText) -> UsageInfo:
    return UsageInfo(
        prompt_tokens=answer.prompt_tokens,
        completion_tokens=answer.completion_tokens,
        total_tokens=answer.prompt_tokens + answer.completion_tokens,
    )


async def _whole(request: Request, req: TextGenerationRequest) -> GeneratedText:
    generation = _Generation(request, req, streamed=False)
    try:
        outcome = await generation.next(request)
    except BaseException:
        # The device is free again before the caller hears of the end.
        await generation.stopped()
        raise
    return outcome


async def _streamed(request: Request, req: TextGenerationRequest, chunks: "_Chunks"):
    """Stream an answer as server-sent events.

    The response begins with the first text, so a request that is refused or
    fails before then still gets its own HTTP status.
    """
    generation = _Generation(request, req, streamed=True)
    try:
        first = await generation.next(request)
    except BaseException:
        await generation.stopped()
        raise
    include_usage = bool(req.stream_options and req.stream_options.include_usage)
    return _GenerationResponse(generation, _events(generation, first, chunks, include_usage))


async def _events(generation: "_Generation", item, chunks: "_Chunks", include_usage: bool):
    if (opening := chunks.opening()) is not None:
        yield _event(opening)
    while isinstance(item, str):
        yield _event(chunks.text(item))
        try:
            item = await generation.next()
        except HTTPException as error:
            # The status is sent; an error and no [DONE] says the answer is not whole.
            yield _event({"error": _openai_error(error)})
            return
    usage = _usage(item).model_dump()
    last = chunks.end(item.finish_reason)
    if include_usage:
        yield _event(last)
        yield _event(chunks.chunk([]) | {"usage": usage})
    else:
        # Counted for every answer, without an event the caller did not ask for.
        yield _event(last | {"usage": usage})
    yield b"data: [DONE]\n\n"


def _event(data: dict) -> bytes:
    return f"data: {json.dumps(data, ensure_ascii=False)}\n\n".encode()


class _Chunks:
    """One streamed answer's events, in OpenAI's shape."""

    prefix: str
    object: str

    def __init__(self, model: str):
        self._head = {
            "id": _answer_id(self.prefix),
            "object": self.object,
            "created": int(time.time()),
            "model": model,
        }

    def chunk(self, choices: list[dict]) -> dict:
        return self._head | {"choices": choices}

    def opening(self) -> dict | None:
        return None

    def text(self, text: str) -> dict:
        raise NotImplementedError

    def end(self, finish_reason: FinishReason) -> dict:
        raise NotImplementedError


class _ChatChunks(_Chunks):
    prefix = "chatcmpl"
    object = "chat.completion.chunk"

    def _delta(self, delta: dict, finish_reason: FinishReason | None = None) -> dict:
        return self.chunk([{"index": 0, "delta": delta, "finish_reason": finish_reason}])

    def opening(self) -> dict:
        return self._delta({"role": "assistant", "content": ""})

    def text(self, text: str) -> dict:
        return self._delta({"content": text})

    def end(self, finish_reason: FinishReason) -> dict:
        return self._delta({}, finish_reason)


class _CompletionChunks(_Chunks):
    prefix = "cmpl"
    object = "text_completion"

    def text(self, text: str) -> dict:
        return self.chunk([{"index": 0, "text": text, "finish_reason": None}])

    def end(self, finish_reason: FinishReason) -> dict:
        return self.chunk([{"index": 0, "text": "", "finish_reason": finish_reason}])


class _GenerationResponse(StreamingResponse):
    """Stops its generation however the response ends, also before it began."""

    def __init__(self, generation: "_Generation", events):
        super().__init__(
            events, media_type="text/event-stream", headers={"cache-control": "no-cache"}
        )
        self._generation = generation

    async def __call__(self, scope, receive, send) -> None:
        try:
            await super().__call__(scope, receive, send)
        finally:
            self._generation.stop()


# --- Generation ownership ---


class _Generation:
    """One request's work: its turn on the device, its worker thread and its outcome.

    A task of its own owns the lease, so the lease outlives whoever asked for
    the answer and ends when the worker thread has.
    """

    # The event loop keeps only weak references to tasks.
    _running: set[asyncio.Task] = set()

    def __init__(self, request: Request, req: TextGenerationRequest, *, streamed: bool):
        self._manager = request.app.state.model_manager
        self._model = req.model
        self._request = req.text_request()
        self._streamed = streamed
        self._cancel = threading.Event()
        # Pieces of text, then a GeneratedText or an HTTPException.
        self._items: asyncio.Queue = asyncio.Queue()
        self._loop = asyncio.get_running_loop()
        self._task = asyncio.create_task(self._run())
        self._running.add(self._task)
        self._task.add_done_callback(self._running.discard)

    async def next(self, request: Request | None = None):
        """The next piece of text, or the finished answer; raises why there is none.

        With ``request``, a client that leaves meanwhile ends the generation.
        """
        waiting = asyncio.ensure_future(self._items.get())
        try:
            while not waiting.done():
                if request is not None and await request.is_disconnected():
                    logger.info("Text generation cancellation requested by disconnect")
                    self.stop()
                    raise failure(499, "cancelled", "Text generation stopped")
                await asyncio.wait({waiting}, timeout=None if request is None else _POLL_SECONDS)
            item = waiting.result()
        finally:
            waiting.cancel()
        if isinstance(item, HTTPException):
            raise item
        return item

    def stop(self) -> None:
        """End the work: at once while it waits for its turn, else at the next token."""
        self._cancel.set()
        self._task.cancel()

    async def stopped(self) -> None:
        """Stop, and wait until the device is free of this work."""
        self.stop()
        cancelled = None
        while not self._task.done():
            try:
                await asyncio.wait({self._task})
            except asyncio.CancelledError as error:
                cancelled = error
        if cancelled is not None:
            raise cancelled

    async def _run(self) -> None:
        try:
            async with self._manager.text_lease(self._model) as loaded:
                outcome = await self._worker(loaded)
        except KeyError:
            outcome = failure(404, "model_unavailable", f"Model '{self._model}' not loaded")
        except ValueError as error:
            outcome = failure(400, "unsupported_model", str(error))
        except Exception:
            # Without an outcome the caller would wait for ever.
            logger.exception("Text generation failed outside its worker")
            outcome = _backend_failure()
        # After the lease, so a request sent on reading the end finds the device free.
        self._items.put_nowait(outcome)

    async def _worker(self, loaded):
        """Run the model on a thread and return only after that thread has stopped."""
        worker = asyncio.create_task(asyncio.to_thread(self._generate, loaded))
        cancelled = None
        while not worker.done():
            try:
                # Waiting does not cancel the worker: that would not stop its thread.
                await asyncio.wait({worker})
            except asyncio.CancelledError as error:
                self._cancel.set()
                cancelled = error
        if cancelled is not None:
            raise cancelled
        return worker.result()

    def _emit(self, text: str) -> None:
        self._loop.call_soon_threadsafe(self._items.put_nowait, text)

    def _generate(self, loaded) -> GeneratedText | HTTPException:
        """Generate on the worker thread.

        Failures become outcomes here: an exception that travelled on would
        keep the failed step's tensors alive with its traceback.
        """
        try:
            emit = self._emit if self._streamed else None
            return generate_text(loaded, self._request, self._cancel, emit)
        except RequestRefused as error:
            return failure(400, error.code, str(error))
        except TextGenerationCancelled:
            return failure(499, "cancelled", "Text generation stopped")
        except Exception as error:
            if _is_out_of_memory(error):
                logger.warning("Text generation ran out of device memory", exc_info=True)
                outcome = failure(
                    507,
                    "out_of_memory",
                    "Insufficient device memory for this generation; "
                    "shorten the prompt, lower max_tokens, or free memory",
                )
            else:
                logger.exception("Text generation failed")
                outcome = _backend_failure()
        if outcome.status_code == 507:
            # Give back the failed step's blocks while the lease is held.
            torch.cuda.empty_cache()
        return outcome


def _backend_failure() -> HTTPException:
    return failure(500, "backend_failure", "Text runtime failed; inspect the Pumas runtime log")


def _is_out_of_memory(error: BaseException) -> bool:
    oom = getattr(getattr(torch, "cuda", None), "OutOfMemoryError", None)
    return isinstance(oom, type) and isinstance(error, oom)
