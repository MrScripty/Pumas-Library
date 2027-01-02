"""Sidecar boundary hardening: text leases, auth, path confinement, admission.

Fake models and tokenizers stand in for transformers; no GPU or model files.
"""

import asyncio
import contextvars
import json
import os
import subprocess
import sys
import tempfile
import threading
import types
import unittest
import weakref
from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
from functools import partial
from pathlib import Path
from unittest.mock import Mock, patch

TORCH_SERVER_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TORCH_SERVER_ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_validation_and_app import (  # noqa: E402
    _install_optional_dependency_stubs,
    mounted_routes,
)

_install_optional_dependency_stubs()

import control_api  # noqa: E402
import diffusion  # noqa: E402
import fastapi  # noqa: E402
import image_api  # noqa: E402
import model_manager  # noqa: E402
import openai_api  # noqa: E402
import psutil  # noqa: E402
import serve  # noqa: E402
import text_generation  # noqa: E402
import validation  # noqa: E402
from fastapi import HTTPException  # noqa: E402
from model_manager import LoadedModel, ModelManager, ModelSlot, SlotConflict, SlotState  # noqa: E402
from test_model_manager import _FakeDeviceManager  # noqa: E402


class _FakeOutOfMemory(RuntimeError):
    pass


def _fake_torch():
    return types.SimpleNamespace(
        no_grad=nullcontext,
        default_generator=types.SimpleNamespace(manual_seed=Mock()),
        cuda=types.SimpleNamespace(OutOfMemoryError=_FakeOutOfMemory, empty_cache=Mock()),
    )


class _Ids(list):
    """A tensor of token ids, as far as the runtime reads one."""

    @property
    def shape(self):
        return (len(self),) if not self or not isinstance(self[0], list) else (1, len(self[0]))

    def __getitem__(self, index):
        item = super().__getitem__(index)
        return _Ids(item) if isinstance(item, list) else item

    def tolist(self):
        return list(self)


class _Encoding(dict):
    def to(self, _device):
        return self


class _Tokenizer:
    """One token per character after a fixed prompt; "$" ends an answer."""

    eos_token_id = None

    def __init__(self, prompt_tokens, chat_template="{{ messages }}"):
        self.prompt_tokens = prompt_tokens
        self.chat_template = chat_template
        self.rendered = []

    def get_chat_template(self):
        if self.chat_template is None:
            raise ValueError("no template")
        return self.chat_template

    def apply_chat_template(self, messages, **options):
        self.rendered.append((messages, options))
        return self(None, "pt")

    def __call__(self, _prompt, return_tensors):
        return _Encoding(input_ids=_Ids([["p"] * self.prompt_tokens]))

    def decode(self, tokens, skip_special_tokens, clean_up_tokenization_spaces):
        return "".join(tokens)


class _ControlledModel:
    """Streams its answer like transformers; waits for its release before the last token."""

    def __init__(self, *, positions=64, error=None, answer=("o", "k"), ends=None, forced=None):
        self.config = types.SimpleNamespace(max_position_embeddings=positions)
        self.generation_config = types.SimpleNamespace(
            eos_token_id=ends, forced_eos_token_id=forced
        )
        self.answer = list(answer)
        self.started = threading.Event()
        self.release = threading.Event()
        self.stopped_by_streamer = threading.Event()
        self.error = error
        self.options = []

    def generate(self, input_ids, max_new_tokens, streamer, **options):
        self.options.append({"max_new_tokens": max_new_tokens, **options})
        streamer.put(input_ids)
        self.started.set()
        if self.error is not None:
            raise self.error
        try:
            for token in self.answer[:-1]:
                streamer.put(_Ids([token]))
            while not self.release.wait(0.01):
                streamer.put(_Ids([]))
            streamer.put(_Ids(self.answer[-1:]))
        except BaseException:
            self.stopped_by_streamer.set()
            raise
        streamer.end()


_CPU = types.SimpleNamespace(type="cpu")


def _manager_with_text_model(
    model, *, prompt_tokens=3, model_type="text-generation", tokenizer=None
):
    manager = ModelManager(_FakeDeviceManager())
    manager.slots["text"] = ModelSlot(
        slot_id="text",
        model_name="local-text",
        model_path="/fixture",
        device="cpu",
        state=SlotState.READY,
        model_type=model_type,
        _loaded=LoadedModel(model, tokenizer or _Tokenizer(prompt_tokens), _CPU, model_type),
    )
    return manager


def _request(manager, disconnected=lambda: False):
    async def is_disconnected():
        return disconnected()

    return types.SimpleNamespace(
        app=types.SimpleNamespace(state=types.SimpleNamespace(model_manager=manager)),
        is_disconnected=is_disconnected,
    )


def _completion(max_tokens=2, **fields):
    return openai_api.CompletionRequest(
        model="local-text", prompt="Hi", max_tokens=max_tokens, **fields
    )


def _chat(**fields):
    fields = {"messages": [{"role": "user", "content": "Hi"}]} | fields
    return openai_api.ChatCompletionRequest(model="local-text", **fields)


async def _events(response):
    """The data of a streamed answer's events."""
    events = []
    async for event in response.body_iterator:
        data = event.decode().removeprefix("data: ").strip()
        events.append(data if data == "[DONE]" else json.loads(data))
    return events


class TextGenerationLeaseTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        executor = self.enterContext(ThreadPoolExecutor(max_workers=2))

        async def owned_to_thread(func, *args, **kwargs):
            context = contextvars.copy_context()
            work = partial(context.run, partial(func, *args, **kwargs))
            return await asyncio.get_running_loop().run_in_executor(executor, work)

        self.enterContext(patch.object(asyncio, "to_thread", new=owned_to_thread))
        self.torch = _fake_torch()
        self.enterContext(patch.object(openai_api, "torch", self.torch))
        self.enterContext(patch.object(text_generation, "torch", self.torch))

    async def started(self, model):
        self.assertTrue(
            await asyncio.get_running_loop().run_in_executor(None, model.started.wait, 3)
        )

    async def test_health_answers_and_queued_work_waits_its_turn_during_long_generation(self):
        model = _ControlledModel()
        manager = _manager_with_text_model(model)
        request = _request(manager)
        health = next(r.endpoint for r in mounted_routes(serve.create_app()) if r.path == "/health")

        task = asyncio.create_task(openai_api.completions(_completion(), request))
        try:
            await self.started(model)
            reply = await asyncio.wait_for(health(), 1)
            self.assertEqual(reply["status"], "ok")
            # One caller waits for its turn; another gives up before it comes.
            queued = asyncio.create_task(openai_api.completions(_completion(), request))
            gone = openai_api.completions(_completion(), _request(manager, lambda: True))
            with self.assertRaises(HTTPException) as left:
                await asyncio.wait_for(gone, 1)
            self.assertEqual(left.exception.status_code, 499)
            self.assertFalse(task.done() or queued.done())
            self.assertEqual(len(model.options), 1)
            with self.assertRaisesRegex(SlotConflict, "busy"):
                await manager.unload("text")
        finally:
            model.release.set()
        for answer in (task, queued):
            self.assertEqual((await asyncio.wait_for(answer, 3)).choices[0].text, "ok")
        self.assertEqual(len(model.options), 2)
        self.assertFalse(manager._get_device_lock("cpu").locked())

    async def test_unload_waits_for_the_device_and_takes_no_new_work_meanwhile(self):
        model = _ControlledModel()
        manager = _manager_with_text_model(model)
        other = _manager_with_text_model(_ControlledModel()).slots["text"]
        other.slot_id = other.model_name = "other"
        manager.slots["other"] = other
        request = _request(manager)
        task = asyncio.create_task(openai_api.completions(_completion(), request))
        await self.started(model)

        # Its time is over before the device is idle: the model is there as before.
        with self.assertRaisesRegex(SlotConflict, "busy"):
            await manager.unload("other", 0.05)
        self.assertEqual(other.state, SlotState.READY)

        unloads = [asyncio.create_task(manager.unload(slot, 5)) for slot in ("text", "other")]
        await asyncio.sleep(0.05)
        self.assertFalse(any(unload.done() for unload in unloads))
        # Both still hold their models.
        with self.assertRaises(SlotConflict) as full:
            await manager.set_max_loaded_models(1)
        self.assertEqual(full.exception.code, "slot_limit_conflict")
        with self.assertRaises(HTTPException) as gone:
            await openai_api.completions(_completion(), request)
        self.assertEqual(gone.exception.status_code, 404)
        with self.assertRaisesRegex(SlotConflict, "busy"):
            await manager.unload("other", 5)

        # One that gives up leaves the model usable and the device free.
        unloads.pop().cancel()
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        self.assertEqual(other.state, SlotState.READY)

        model.release.set()
        self.assertEqual((await task).choices[0].text, "ok")
        await asyncio.wait_for(unloads.pop(), 3)
        self.assertEqual(list(manager.slots), ["other"])
        self.assertFalse(manager._get_device_lock("cpu").locked())

    async def test_disconnect_stops_decoding_and_holds_lease_until_worker_returns(self):
        model = _ControlledModel()
        manager = _manager_with_text_model(model)
        disconnected = threading.Event()
        request = _request(manager, disconnected.is_set)

        task = asyncio.create_task(openai_api.completions(_completion(), request))
        await self.started(model)
        disconnected.set()
        with self.assertRaises(HTTPException) as caught:
            await asyncio.wait_for(task, 3)
        self.assertEqual(caught.exception.status_code, 499)
        self.assertEqual(caught.exception.detail["code"], "cancelled")
        self.assertTrue(model.stopped_by_streamer.is_set())
        self.assertFalse(manager._get_device_lock("cpu").locked())

    async def test_owner_cancellation_waits_for_the_worker_before_releasing(self):
        model = _ControlledModel()
        manager = _manager_with_text_model(model)
        task = asyncio.create_task(openai_api.completions(_completion(), _request(manager)))
        await self.started(model)
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await asyncio.wait_for(task, 3)
        self.assertTrue(model.stopped_by_streamer.is_set())
        self.assertFalse(manager._get_device_lock("cpu").locked())

    async def test_out_of_memory_frees_cache_and_refuses_with_reason(self):
        model = _ControlledModel(error=_FakeOutOfMemory("CUDA out of memory at /private/path"))
        manager = _manager_with_text_model(model)
        with self.assertRaises(HTTPException) as caught:
            await openai_api.completions(_completion(), _request(manager))
        self.assertEqual(caught.exception.status_code, 507)
        self.assertEqual(caught.exception.detail["code"], "out_of_memory")
        self.assertNotIn("/private/path", caught.exception.detail["message"])
        self.torch.cuda.empty_cache.assert_called_once_with()

    async def test_unexpected_failure_keeps_raw_text_out_of_the_response(self):
        model = _ControlledModel(error=RuntimeError("secret /home/user/model"))
        manager = _manager_with_text_model(model)
        with self.assertRaises(HTTPException) as caught:
            await openai_api.completions(_completion(), _request(manager))
        self.assertEqual(caught.exception.status_code, 500)
        self.assertEqual(caught.exception.detail["code"], "backend_failure")
        self.assertNotIn("secret", caught.exception.detail["message"])

    async def test_prompt_plus_output_beyond_model_positions_is_refused_before_generation(self):
        model = _ControlledModel(positions=8)
        manager = _manager_with_text_model(model, prompt_tokens=6)
        with self.assertRaises(HTTPException) as caught:
            await openai_api.completions(_completion(max_tokens=3), _request(manager))
        self.assertEqual(caught.exception.status_code, 400)
        self.assertEqual(caught.exception.detail["code"], "context_length_exceeded")
        message = caught.exception.detail["message"]
        self.assertIn("6 tokens", message)
        self.assertIn("8-token context", message)
        self.assertIn("max_position_embeddings", message)
        self.assertEqual(model.options, [])

    async def test_request_that_fits_the_model_context_generates(self):
        model = _ControlledModel(positions=8)
        model.release.set()
        manager = _manager_with_text_model(model, prompt_tokens=6)
        response = await openai_api.completions(_completion(max_tokens=2), _request(manager))
        self.assertEqual(response.choices[0].text, "ok")

    async def test_answers_report_their_tokens_and_what_ended_them(self):
        cases = [
            ("cut off at the limit", ("o", "k"), {"ends": ["$"]}, "length", "ok"),
            ("ended before the limit", ("$",), {"ends": ["$"]}, "stop", ""),
            ("ended by the last token allowed", ("o", "$"), {"ends": ["#", "$"]}, "stop", "o"),
            ("one end token, not a list", ("o", "$"), {"ends": "$"}, "stop", "o"),
            ("a model that names no end token", ("o", "k"), {}, "length", "ok"),
            ("an end the config forces", ("o", "$"), {"ends": "$", "forced": "$"}, "length", "o"),
        ]
        # The loaders with their own names give the same model and tokenizer.
        for model_type in ("text-generation", "dllm", "sherry"):
            for name, answer, config, reason, text in cases:
                with self.subTest(name, model_type=model_type):
                    model = _ControlledModel(answer=answer, **config)
                    model.release.set()
                    manager = _manager_with_text_model(
                        model, prompt_tokens=5, model_type=model_type
                    )
                    request = _request(manager)
                    completion = await openai_api.completions(_completion(), request)
                    chat = await openai_api.chat_completions(_chat(max_tokens=2), request)
                    usage = {
                        "prompt_tokens": 5,
                        "completion_tokens": len(answer),
                        "total_tokens": 5 + len(answer),
                    }
                    self.assertEqual(completion.choices[0].text, text)
                    self.assertEqual(chat.choices[0].message.content, text)
                    for response in (completion, chat):
                        self.assertEqual(response.choices[0].finish_reason, reason)
                        self.assertEqual(response.usage.model_dump(), usage)

    async def test_a_streamed_answer_is_the_whole_one_in_pieces(self):
        model = _ControlledModel(answer="warm$", ends="$")
        model.release.set()
        request = _request(_manager_with_text_model(model))
        usage = {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8}

        response = await openai_api.chat_completions(_chat(stream=True), request)
        self.assertEqual(response.media_type, "text/event-stream")
        *events, done = await _events(response)
        self.assertEqual(done, "[DONE]")
        self.assertEqual({event["object"] for event in events}, {"chat.completion.chunk"})
        self.assertEqual(len({event["id"] for event in events}), 1)
        choices = [event["choices"][0] for event in events]
        self.assertEqual(choices[0]["delta"], {"role": "assistant", "content": ""})
        self.assertEqual([c["delta"]["content"] for c in choices[1:-1]], list("warm"))
        self.assertEqual((choices[-1]["delta"], choices[-1]["finish_reason"]), ({}, "stop"))
        # Counted also for a caller that asks for no event of its own.
        self.assertEqual(events[-1]["usage"], usage)

        asked = _completion(None, stream=True, stream_options={"include_usage": True})
        *events, last, done = await _events(await openai_api.completions(asked, request))
        self.assertEqual("".join(event["choices"][0]["text"] for event in events), "warm")
        self.assertNotIn("usage", events[-1])
        self.assertEqual((last["choices"], last["usage"]), ([], usage))

    async def test_a_stream_begins_before_the_answer_is_whole_and_stops_with_its_reader(self):
        for begun in (True, False):
            with self.subTest(begun=begun):
                model = _ControlledModel()
                manager = _manager_with_text_model(model)
                response = await asyncio.wait_for(
                    openai_api.completions(_completion(stream=True), _request(manager)), 3
                )
                self.assertFalse(model.release.is_set())

                async def receive():
                    if not begun:
                        return {"type": "http.disconnect"}
                    await asyncio.Event().wait()

                async def send(message):
                    if message["type"] == "http.response.body" and begun:
                        raise OSError("the client left")

                try:
                    await response({"type": "http", "asgi": {}}, receive, send)
                except* Exception:
                    self.assertTrue(begun)
                async with asyncio.timeout(3), manager.text_lease("local-text"):
                    self.assertTrue(model.stopped_by_streamer.is_set())

    async def test_a_failure_after_the_first_text_ends_the_stream_with_an_error(self):
        class Breaks(_ControlledModel):
            def generate(self, input_ids, max_new_tokens, streamer, **_options):
                streamer.put(input_ids)
                streamer.put(_Ids(["o"]))
                raise RuntimeError("secret")

        request = _request(_manager_with_text_model(Breaks()))
        response = await openai_api.completions(_completion(stream=True), request)
        first, last = await _events(response)
        self.assertEqual(first["choices"][0]["text"], "o")
        self.assertEqual(last["error"]["code"], "backend_failure")

    async def test_stop_sequences_end_the_answer_before_them(self):
        cases = [
            ("bc", "a", "stop"),
            (["zz", "cd"], "ab", "stop"),
            # The held-back start of a stop sequence that never came.
            ("dx", "abcd", "length"),
        ]
        for stop, text, reason in cases:
            with self.subTest(stop=stop):
                model = _ControlledModel(answer="abcd")
                model.release.set()
                request = _request(_manager_with_text_model(model))
                answer = await openai_api.completions(_completion(4, stop=stop), request)
                self.assertEqual(
                    (answer.choices[0].text, answer.choices[0].finish_reason), (text, reason)
                )
                streamed = await openai_api.completions(
                    _completion(4, stop=stop, stream=True), request
                )
                events = (await _events(streamed))[:-1]
                self.assertEqual("".join(e["choices"][0]["text"] for e in events), text)

    async def test_a_special_token_stops_an_answer_whose_text_leaves_it_out(self):
        class Special(_Tokenizer):
            added_tokens_decoder = {
                "#": types.SimpleNamespace(content="<|im_end|>", special=True),
                "!": types.SimpleNamespace(content="<tool>", special=False),
            }

            def decode(self, tokens, **_options):
                return "".join(token for token in tokens if token != "#")

        model = _ControlledModel(answer="ab#cd")
        model.release.set()
        request = _request(_manager_with_text_model(model, tokenizer=Special(3)))
        for stop, text in (("<|im_end|>", "ab"), (["<|im_end|>", "b"], "a"), ("<tool>", "abcd")):
            answer = await openai_api.completions(_completion(9, stop=stop), request)
            self.assertEqual(answer.choices[0].text, text)
            self.assertEqual(answer.choices[0].finish_reason, "stop")
        spelled = _ControlledModel(answer="a<|im_end|>b")
        spelled.release.set()
        manager = _manager_with_text_model(spelled, tokenizer=Special(3))
        answer = await openai_api.completions(_completion(20, stop="<|im_end|>"), _request(manager))
        self.assertEqual(answer.choices[0].text, "a")
        with self.assertRaises(HTTPException) as refused:
            await openai_api.completions(_completion(9, stop="<|im_end|>\n"), request)
        self.assertEqual(refused.exception.status_code, 400)
        self.assertIn("<|im_end|>", refused.exception.detail["message"])

    async def test_the_prompts_end_is_never_read_from_inside_a_character(self):
        class ByteRuns(_Tokenizer):
            """Spells a run of bytes wholly or not at all, as Llama 2's does."""

            def __call__(self, _prompt, return_tensors):
                prompt = "\U0001f600\U0001f600".encode().decode("latin-1")
                return _Encoding(input_ids=_Ids([list("a " + prompt)]))

            def decode(self, tokens, **_options):
                text = "".join(tokens).encode("latin-1")
                try:
                    return text.decode()
                except UnicodeDecodeError:
                    return "\ufffd" * len(text)

        model = _ControlledModel(answer="\U0001f600b".encode().decode("latin-1"))
        model.release.set()
        request = _request(_manager_with_text_model(model, tokenizer=ByteRuns(3)))
        answer = await openai_api.completions(_completion(5), request)
        self.assertEqual(answer.choices[0].text, "\U0001f600b")

    async def test_a_model_that_declares_no_sampling_answers_with_its_likeliest_tokens(self):
        model = _ControlledModel()
        model.release.set()
        model.generation_config.do_sample = False
        request = _request(_manager_with_text_model(model))
        for fields, samples in (({}, False), ({"temperature": 1.0}, True), ({"top_p": 0.9}, True)):
            await openai_api.completions(_completion(**fields), request)
            self.assertEqual(model.options.pop()["do_sample"], samples, fields)

    async def test_a_null_in_a_message_is_not_stated_and_a_wrong_kind_has_a_reason(self):
        model = _ControlledModel()
        model.release.set()
        tokenizer = _Tokenizer(3, "{{ messages }}{{ documents }}")
        request = _request(_manager_with_text_model(model, tokenizer=tokenizer))
        answer = {"role": "assistant", "content": "a", "refusal": None, "tool_calls": None}
        await openai_api.chat_completions(_chat(messages=[answer]), request)
        ((messages, _options),) = tokenizer.rendered
        self.assertEqual(messages, [{"role": "assistant", "content": "a"}])
        tokenizer.apply_chat_template = Mock(side_effect=TypeError("string indices"))
        with self.assertRaises(HTTPException) as refused:
            chat = _chat(chat_template_kwargs={"documents": "x"})
            await openai_api.chat_completions(chat, request)
        self.assertEqual(refused.exception.status_code, 400)
        message = refused.exception.detail["message"]
        self.assertIn("chat_template_kwargs.documents", message)
        self.assertNotIn("string indices", message)

    async def test_a_split_character_is_held_back_until_it_is_whole(self):
        class Bytes(_Tokenizer):
            def decode(self, tokens, **_options):
                return b"".join(t.encode("latin-1") for t in tokens).decode("utf-8", "replace")

        model = _ControlledModel(answer="a\u00c3\u00a9\u00c3")
        model.release.set()
        request = _request(_manager_with_text_model(model, tokenizer=Bytes(3)))
        streamed = await openai_api.completions(_completion(4, stream=True), request)
        texts = [event["choices"][0]["text"] for event in (await _events(streamed))[:-1]]
        self.assertEqual(texts, ["a", "\u00e9", "\ufffd", ""])

    async def test_sampling_takes_the_request_then_the_model_then_openai(self):
        model = _ControlledModel()
        model.release.set()
        model.generation_config.top_k = 20
        model.generation_config.temperature = 0.6
        request = _request(_manager_with_text_model(model))
        await openai_api.completions(_completion(None, top_p=0.5, seed=7), request)
        options = model.options.pop()
        self.assertEqual(options["max_new_tokens"], 61)  # the rest of its context
        self.assertEqual(
            {k: options[k] for k in ("do_sample", "temperature", "top_p", "top_k", "min_p")},
            {"do_sample": True, "temperature": 0.6, "top_p": 0.5, "top_k": 20, "min_p": 0.0},
        )
        seed = self.torch.default_generator.manual_seed
        self.assertEqual(seed.call_args.args, (7,))
        await openai_api.completions(_completion(temperature=0), request)
        self.assertFalse(model.options.pop()["do_sample"])
        self.assertNotEqual(seed.call_args.args, (7,))

    async def test_a_chat_uses_the_models_template_and_refuses_what_it_does_not_read(self):
        model = _ControlledModel()
        model.release.set()
        switch = "{% generation %}{{ messages }}{% endgeneration %}{{ enable_thinking or tools }}"
        cases = [
            (switch, {"reasoning_effort": "none"}, {"enable_thinking": False}),
            (
                switch,
                {"chat_template_kwargs": {"enable_thinking": True}},
                {"enable_thinking": True},
            ),
            (switch, {"reasoning_effort": "high"}, "takes no level"),
            (switch, {"chat_template_kwargs": {"chat_template": "x"}}, "reads enable_thinking"),
            (switch, {"chat_template_kwargs": {"tools": [1]}}, "tool calls"),
            ("{{ reasoning_effort }}", {"reasoning_effort": "high"}, {"reasoning_effort": "high"}),
            (
                "{{ reasoning_effort if enable_thinking }}",
                {"reasoning_effort": "high"},
                {"reasoning_effort": "high", "enable_thinking": True},
            ),
            (
                "{{ reasoning_effort if enable_thinking }}",
                {"reasoning_effort": "none"},
                {"enable_thinking": False},
            ),
            (
                switch,
                {"reasoning_effort": "none", "chat_template_kwargs": {"enable_thinking": True}},
                "disagree",
            ),
            (
                "{{ reasoning_effort if enable_thinking }}",
                {"reasoning_effort": "none", "chat_template_kwargs": {"reasoning_effort": "high"}},
                "disagree",
            ),
            ("{{ messages }}", {"reasoning_effort": "none"}, "does not read it"),
            (None, {}, "/v1/completions"),
        ]
        for template, fields, expected in cases:
            with self.subTest(template=template, fields=fields):
                tokenizer = _Tokenizer(3, template)
                request = _request(_manager_with_text_model(model, tokenizer=tokenizer))
                parts = [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]
                chat = _chat(messages=[{"role": "user", "content": parts}], **fields)
                if isinstance(expected, str):
                    with self.assertRaises(HTTPException) as refused:
                        await openai_api.chat_completions(chat, request)
                    self.assertEqual(refused.exception.status_code, 400)
                    self.assertIn(expected, refused.exception.detail["message"])
                    self.assertEqual(tokenizer.rendered, [])
                    continue
                await openai_api.chat_completions(chat, request)
                ((messages, options),) = tokenizer.rendered
                self.assertEqual(messages, [{"role": "user", "content": "a\nb"}])
                self.assertEqual({k: options[k] for k in expected}, expected)
                self.assertTrue(options["add_generation_prompt"])

    async def test_a_model_whose_first_step_needs_missing_code_is_refused(self):
        self.torch.zeros, self.torch.long = Mock(), int
        model = Mock(side_effect=ImportError("no kernel at /private/path"))
        loaded = LoadedModel(model, _Tokenizer(1), _CPU, "text-generation")
        with self.assertRaisesRegex(validation.ModelLoadRefusal, "needs compiled code") as refused:
            text_generation.require_runnable(loaded)
        self.assertNotIn("/private/path", str(refused.exception))
        # The error's frames hold the model.
        self.assertIsNone(refused.exception.__context__)
        model.side_effect = None
        text_generation.require_runnable(loaded)

    async def test_a_model_refused_at_its_first_step_is_let_go(self):
        class Unrunnable:
            def __call__(self, input_ids):
                keeps_itself = self  # noqa: F841
                raise ImportError("no kernel")

        self.torch.zeros, self.torch.long = Mock(), int
        model = Unrunnable()
        held = weakref.ref(model)
        packages = [(model, _Tokenizer(1), "text-generation")]
        del model
        loaders = types.SimpleNamespace(load_model=lambda *_args: packages.pop())
        device = types.SimpleNamespace(type="cuda")
        manager = ModelManager(_FakeDeviceManager())
        modules = patch.dict(sys.modules, {"loaders": loaders})
        with modules, patch.object(model_manager, "torch", self.torch):
            # assertRaises would clear the frames itself.
            try:
                manager._load_sync("/fixture", device, None)
            except validation.ModelLoadRefusal as refusal:
                self.assertIsNotNone(refusal.__traceback__)
                self.assertIsNone(held())
            else:
                self.fail("the model was not refused")
        self.torch.cuda.empty_cache.assert_called_once_with()

    async def test_a_text_slot_tells_what_its_model_declares(self):
        tokenizer = _Tokenizer(3, "{{ bos_token }}{{ messages }}{{ tools }}{{ enable_thinking }}")
        tokenizer.special_tokens_map = {"bos_token": "<s>"}
        manager = _manager_with_text_model(_ControlledModel(), tokenizer=tokenizer)
        self.assertEqual(
            manager.list_slots()[0]["text_generation"],
            {
                "chat": True,
                "template_variables": ["enable_thinking", "tools"],
                "context_length": 64,
            },
        )
        manager = _manager_with_text_model(_ControlledModel(), model_type="text-embedding")
        self.assertNotIn("text_generation", manager.list_slots()[0])

    async def test_a_device_promised_to_a_waiting_request_is_busy(self):
        manager = _manager_with_text_model(_ControlledModel())
        lock = manager._get_device_lock("cpu")
        await lock.acquire()
        waiting = asyncio.create_task(lock.acquire())
        await asyncio.sleep(0)
        lock.release()
        self.assertFalse(lock.locked())
        self.assertTrue(lock.busy)
        with self.assertRaises(SlotConflict):
            await manager.unload("text")
        await waiting
        lock.release()
        self.assertFalse(lock.busy)

    async def test_non_text_models_and_unknown_names_are_refused_with_reasons(self):
        manager = _manager_with_text_model(_ControlledModel(), model_type="diffusers-image")
        with self.assertRaises(HTTPException) as unsupported:
            await openai_api.completions(_completion(), _request(manager))
        self.assertEqual(unsupported.exception.status_code, 400)
        self.assertEqual(unsupported.exception.detail["code"], "unsupported_model")

        request = openai_api.CompletionRequest(model="missing", prompt="Hi")
        with self.assertRaises(HTTPException) as missing:
            await openai_api.completions(request, _request(manager))
        self.assertEqual(missing.exception.status_code, 404)

    def test_max_tokens_has_no_flat_ceiling(self):
        request = openai_api.CompletionRequest(model="m", prompt="p", max_tokens=1_000_000)
        self.assertEqual(request.max_tokens, 1_000_000)


@unittest.skipUnless(hasattr(fastapi, "__version__"), "requires FastAPI")
class TokenAuthTests(unittest.IsolatedAsyncioTestCase):
    async def status(self, path, headers, **scope):
        """What the guarded app answers; 200 when the request reaches it."""

        async def routes(_scope, _receive, send):
            await send({"type": "http.response.start", "status": 200, "headers": []})

        sent = []

        async def send(message):
            sent.append(message)

        raw = [(name.encode(), value.encode()) for name, value in headers.items()]
        scope = {"type": "http", "path": path, "headers": raw} | scope
        await serve.TokenAuth(routes, "launch-token")(scope, None, send)
        return sent[0]["status"]

    async def test_unauthenticated_request_is_refused(self):
        for headers in ({}, {"x-pumas-torch-token": "wrong"}):
            self.assertEqual(await self.status("/api/slots", headers), 401)

    async def test_token_header_and_health_pass(self):
        for path, headers in (
            ("/api/slots", {"x-pumas-torch-token": "launch-token"}),
            ("/v1/completions", {"authorization": "Bearer launch-token"}),
            ("/health", {}),
        ):
            self.assertEqual(await self.status(path, headers), 200)

    async def test_only_the_routed_path_counts(self):
        self.assertEqual(await self.status("/api/slots", {}, raw_path=b"/health"), 401)

    async def test_a_guarded_route_sees_its_caller_leave(self):
        with patch.dict(os.environ, {validation.API_TOKEN_ENV: "launch-token"}):
            app = serve.create_app()
        left = asyncio.Event()

        @app.post("/work")
        async def work(request: fastapi.Request, _body: dict):
            while not await request.is_disconnected():
                await asyncio.sleep(0.01)
            left.set()

        messages = [
            {"type": "http.request", "body": b"{}", "more_body": False},
            {"type": "http.disconnect"},
        ]

        async def receive():
            return messages.pop(0) if len(messages) > 1 else messages[0]

        async def send(_message):
            pass

        headers = {"x-pumas-torch-token": "launch-token", "content-type": "application/json"}
        scope = {
            "type": "http",
            "method": "POST",
            "path": "/work",
            "query_string": b"",
            "headers": [(name.encode(), value.encode()) for name, value in headers.items()],
        }
        await asyncio.wait_for(app(scope, receive, send), 3)
        self.assertTrue(left.is_set())


class ControlBoundaryTests(unittest.TestCase):
    def setUp(self):
        os.environ.pop(validation.MODEL_ROOTS_ENV, None)
        self.addCleanup(os.environ.pop, validation.MODEL_ROOTS_ENV, None)

    def test_base_pipeline_paths_outside_model_roots_are_refused(self):
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryDirectory() as outside:
            os.environ[validation.MODEL_ROOTS_ENV] = root
            package = Path(root) / "transformer-package"
            package.mkdir()
            with self.assertRaisesRegex(ValueError, "pipeline_path"):
                control_api.LoadModelRequest(
                    model_path=str(package),
                    model_name="image",
                    model_type="diffusers-image",
                    pipeline_path=outside,
                )
            accepted = control_api.LoadModelRequest(
                model_path=str(package),
                model_name="image",
                model_type="diffusers-image",
                pipeline_path=root,
            )
            self.assertEqual(accepted.pipeline_path, str(Path(root).resolve()))

    def test_model_type_is_closed_and_components_match_the_adapter(self):
        with tempfile.TemporaryDirectory() as root:
            for options in (
                {"model_type": "arbitrary"},
                # Former per-model image types are no longer accepted.
                {"model_type": "nunchaku-z-image-turbo"},
                {"model_type": "flux2-klein-9b-kv-fp8"},
                {"pipeline_path": root},
                {"model_type": "diffusers-video", "pipeline_path": root},
                {"model_type": "diffusers-image", "pipeline_path": root, "vae_path": root},
            ):
                with self.subTest(options=options), self.assertRaises(ValueError):
                    control_api.LoadModelRequest(model_path=root, model_name="m", **options)

    def test_unload_and_configure_reject_unknown_fields(self):
        with self.assertRaises(ValueError):
            control_api.UnloadModelRequest(slot_id="a", force=True)
        with self.assertRaises(ValueError):
            control_api.ConfigureRequest(api_port=8400, unknown=True)

    def test_load_failures_map_to_stable_codes_without_raw_library_text(self):
        cases = (
            (
                SlotConflict("slot_limit_reached", "Maximum loaded models (1) reached."),
                409,
                "slot_limit_reached",
                "Maximum",
            ),
            (
                validation.ModelLoadRefusal("Pipeline component is missing: vae"),
                400,
                "model_rejected",
                "vae",
            ),
            (ValueError("Unrecognized model in /secret/path"), 400, "model_unloadable", None),
            (OSError("no file in /secret/path"), 400, "model_unloadable", None),
            (KeyError("/secret/path"), 500, "internal_error", None),
        )
        with tempfile.TemporaryDirectory() as root:
            for error, status, code, visible in cases:
                with self.subTest(code=code, error=type(error).__name__):
                    manager = types.SimpleNamespace(load=Mock(side_effect=error))

                    async def connected():
                        return False

                    request = types.SimpleNamespace(
                        app=types.SimpleNamespace(
                            state=types.SimpleNamespace(model_manager=manager)
                        ),
                        is_disconnected=connected,
                    )

                    async def load(*_args, **_kwargs):
                        raise error

                    manager.load = load
                    payload = control_api.LoadModelRequest(model_path=root, model_name="m")
                    with self.assertRaises(HTTPException) as caught:
                        asyncio.run(control_api.load_model(payload, request))
                    detail = caught.exception.detail
                    self.assertEqual((caught.exception.status_code, detail["code"]), (status, code))
                    self.assertNotIn("/secret/path", detail["message"])
                    if visible is not None:
                        self.assertIn(visible, detail["message"])


class DeviceSynchronizeTests(unittest.TestCase):
    def test_synchronize_failure_never_masks_the_original_error(self):
        cuda = types.SimpleNamespace(
            is_available=lambda: True, synchronize=Mock(side_effect=RuntimeError("sync"))
        )
        with patch.object(diffusion.torch, "cuda", cuda):
            diffusion.finish_device_work("cuda:0", RuntimeError("original"))
            with self.assertRaisesRegex(RuntimeError, "sync"):
                diffusion.finish_device_work("cuda:0", None)

    def test_non_cuda_runs_do_not_synchronize(self):
        cuda = types.SimpleNamespace(is_available=lambda: False, synchronize=Mock())
        with patch.object(diffusion.torch, "cuda", cuda):
            diffusion.finish_device_work(None, None)
        cuda.synchronize.assert_not_called()

    def test_a_cpu_run_does_not_synchronize_a_visible_gpu(self):
        cuda = types.SimpleNamespace(is_available=lambda: True, synchronize=Mock())
        with patch.object(diffusion.torch, "cuda", cuda):
            diffusion.finish_device_work(types.SimpleNamespace(type="cpu"), None)
            diffusion.finish_device_work("cpu", None)
        cuda.synchronize.assert_not_called()


class ImageAdmissionTests(unittest.TestCase):
    def adapter(self, **facts):
        return types.SimpleNamespace(
            max_pixels=2048 * 2048, peak_bytes_per_pixel=1024, device="cuda:0", **facts
        )

    def test_dimensions_beyond_the_adapter_limit_are_refused_with_the_limit(self):
        with self.assertRaises(HTTPException) as caught:
            image_api.admit_dimensions(self.adapter(), 4096, 2048)
        self.assertEqual(caught.exception.status_code, 400)
        self.assertEqual(caught.exception.detail["code"], "dimensions_exceed_limit")
        self.assertIn(str(2048 * 2048), caught.exception.detail["message"])
        self.assertEqual(caught.exception.detail["max_pixels"], 2048 * 2048)

    def test_pixel_budget_follows_free_device_memory(self):
        one_gib = 1024 * 1024 * 1024
        with patch.object(image_api, "_free_device_memory", return_value=one_gib):
            image_api.admit_dimensions(self.adapter(), 1024, 1024)
            with self.assertRaises(HTTPException) as caught:
                image_api.admit_dimensions(self.adapter(), 1024, 1025)
        self.assertEqual(caught.exception.status_code, 507)
        self.assertEqual(caught.exception.detail["code"], "out_of_memory")
        self.assertIn("1024 MiB is free", caught.exception.detail["message"])


class TextWeightFormatTests(unittest.TestCase):
    def test_text_models_without_safetensors_weights_are_refused_with_a_reason(self):
        from loaders import _require_safetensors_weights

        with tempfile.TemporaryDirectory() as root:
            (Path(root) / "pytorch_model.bin").write_bytes(b"")
            with self.assertRaisesRegex(validation.ModelLoadRefusal, "safetensors"):
                _require_safetensors_weights(Path(root))
            (Path(root) / "model.safetensors").write_bytes(b"")
            _require_safetensors_weights(Path(root))

    def test_auto_map_code_that_pumas_will_not_run_is_named_in_the_refusal(self):
        from loaders import _refuse_unexecuted_custom_code

        transformers = types.ModuleType("transformers")
        transformers.CONFIG_MAPPING = {"llama": object()}
        auto_map = {
            "AutoConfig": "configuration_trado.TradoConfig",
            "AutoModelForCausalLM": "modeling_trado.TradoForCausalLM",
        }
        with (
            tempfile.TemporaryDirectory() as root,
            patch.dict(sys.modules, {"transformers": transformers}),
        ):
            config = Path(root) / "config.json"
            config.write_text(json.dumps({"model_type": "trado", "auto_map": auto_map}))
            with self.assertRaisesRegex(
                validation.ModelLoadRefusal,
                r"configuration_trado\.py, modeling_trado\.py.*never executes",
            ):
                _refuse_unexecuted_custom_code(Path(root))
            # A natively implemented architecture loads without its auto_map code.
            config.write_text(json.dumps({"model_type": "llama", "auto_map": auto_map}))
            _refuse_unexecuted_custom_code(Path(root))
            config.write_text(json.dumps({"model_type": "trado"}))
            _refuse_unexecuted_custom_code(Path(root))


@unittest.skipUnless(hasattr(psutil, "Process"), "requires psutil process inspection")
class ParentWatchdogTests(unittest.TestCase):
    def test_watchdog_stops_the_server_once_its_launcher_exits(self):
        launcher = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        self.addCleanup(launcher.kill)
        orphaned = threading.Event()
        serve.start_parent_watchdog(launcher.pid, interval=0.02, on_orphaned=orphaned.set)
        self.assertFalse(orphaned.wait(0.2))
        launcher.kill()
        launcher.wait(5)
        self.assertTrue(orphaned.wait(5))

    def test_a_missing_launcher_stops_the_server_immediately(self):
        launcher = subprocess.Popen([sys.executable, "-c", "pass"])
        launcher.wait(5)
        orphaned = threading.Event()
        serve.start_parent_watchdog(launcher.pid, interval=0.02, on_orphaned=orphaned.set)
        self.assertTrue(orphaned.wait(5))

    def test_parent_pid_configuration_is_validated(self):
        self.addCleanup(os.environ.pop, validation.PARENT_PID_ENV, None)
        os.environ.pop(validation.PARENT_PID_ENV, None)
        self.assertIsNone(validation.configured_parent_pid())
        os.environ[validation.PARENT_PID_ENV] = "4242"
        self.assertEqual(validation.configured_parent_pid(), 4242)
        for value in ("1", "-5", "abc"):
            os.environ[validation.PARENT_PID_ENV] = value
            with self.subTest(value=value), self.assertRaises(ValueError):
                validation.configured_parent_pid()


if __name__ == "__main__":
    unittest.main()
