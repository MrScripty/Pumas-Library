import asyncio
import importlib
import json
import os
import sys
import tempfile
import types
import unittest
from pathlib import Path


TORCH_SERVER_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TORCH_SERVER_ROOT))


def _install_optional_dependency_stubs() -> None:
    try:
        import fastapi  # noqa: F401
    except ModuleNotFoundError:
        fastapi_module = types.ModuleType("fastapi")
        responses_module = types.ModuleType("fastapi.responses")

        class HTTPException(Exception):
            def __init__(self, status_code: int, detail: str):
                super().__init__(detail)
                self.status_code = status_code
                self.detail = detail

        class Request:
            pass

        class APIRouter:
            def __init__(self, **_kwargs):
                self.routes = []

            def get(self, path):
                return self._route(path)

            def post(self, path):
                return self._route(path)

            def _route(self, path):
                def decorator(func):
                    self.routes.append(types.SimpleNamespace(path=path, endpoint=func))
                    return func

                return decorator

        class FastAPI:
            def __init__(self, *args, **kwargs):
                self.routes = []
                self.middleware_handlers = []
                self.state = types.SimpleNamespace()

            def include_router(self, router, prefix=""):
                self.routes.extend(
                    types.SimpleNamespace(path=f"{prefix}{route.path}", endpoint=route.endpoint)
                    for route in getattr(router, "routes", [])
                )

            def get(self, path):
                def decorator(func):
                    self.routes.append(types.SimpleNamespace(path=path, endpoint=func))
                    return func

                return decorator

            def add_middleware(self, middleware, **options):
                self.middleware_handlers.append((middleware, options))

        class JSONResponse:
            def __init__(self, status_code, content):
                self.status_code = status_code
                self.content = content

        class StreamingResponse:
            def __init__(self, content, media_type=None, **_kwargs):
                self.body_iterator = content
                self.media_type = media_type

        fastapi_module.APIRouter = APIRouter
        fastapi_module.FastAPI = FastAPI
        fastapi_module.HTTPException = HTTPException
        fastapi_module.Request = Request
        responses_module.JSONResponse = JSONResponse
        responses_module.StreamingResponse = StreamingResponse
        routing_module = types.ModuleType("fastapi.routing")
        routing_module.APIRoute = object
        exceptions_module = types.ModuleType("fastapi.exceptions")
        exceptions_module.RequestValidationError = type("RequestValidationError", (Exception,), {})
        sys.modules["fastapi.routing"] = routing_module
        sys.modules["fastapi.exceptions"] = exceptions_module
        sys.modules["fastapi"] = fastapi_module
        sys.modules["fastapi.responses"] = responses_module

    try:
        import torch  # noqa: F401
    except ModuleNotFoundError:
        torch_module = types.ModuleType("torch")

        class _Device:
            def __init__(self, value):
                self.type = str(value).split(":", maxsplit=1)[0]
                self.value = value

            def __str__(self):
                return str(self.value)

        torch_module.device = _Device
        torch_module.cuda = types.SimpleNamespace(
            is_available=lambda: False,
            device_count=lambda: 0,
            empty_cache=lambda: None,
            memory_allocated=lambda device: 0,
        )
        torch_module.backends = types.SimpleNamespace(
            mps=types.SimpleNamespace(is_available=lambda: False)
        )
        sys.modules["torch"] = torch_module

    try:
        import uvicorn  # noqa: F401
    except ModuleNotFoundError:
        uvicorn_module = types.ModuleType("uvicorn")
        uvicorn_module.run = lambda *args, **kwargs: None
        sys.modules["uvicorn"] = uvicorn_module

    try:
        import psutil  # noqa: F401
    except ModuleNotFoundError:
        psutil_module = types.ModuleType("psutil")
        psutil_module.virtual_memory = lambda: types.SimpleNamespace(
            total=16 * 1024 * 1024,
            available=8 * 1024 * 1024,
        )
        sys.modules["psutil"] = psutil_module


_install_optional_dependency_stubs()


def mounted_routes(app):
    """Every route the app serves, with the path it is served at.

    FastAPI 0.137 and newer keep an included router as one entry in
    ``app.routes``; ``iter_route_contexts`` resolves it to its routes.
    """
    try:
        from fastapi.routing import iter_route_contexts
    except ImportError:
        return list(app.routes)
    return list(iter_route_contexts(app.routes))


class TorchValidationTests(unittest.TestCase):
    def setUp(self):
        os.environ.pop("PUMAS_TORCH_ALLOW_LAN", None)
        os.environ.pop("PUMAS_TORCH_API_TOKEN", None)
        os.environ.pop("PUMAS_TORCH_MODEL_ROOTS", None)

        self.control_api = importlib.import_module("control_api")
        self.openai_api = importlib.import_module("openai_api")
        self.serve = importlib.import_module("serve")

    def test_load_request_canonicalizes_existing_model_path(self):
        with tempfile.TemporaryDirectory() as root:
            request = self.control_api.LoadModelRequest(
                model_path=root,
                model_name="local/test-model",
                device="CPU",
            )

        self.assertEqual(request.model_path, str(Path(root).resolve()))
        self.assertEqual(request.model_name, "local/test-model")
        self.assertEqual(request.device, "cpu")

    def test_windows_verbatim_paths_compare_in_ordinary_form(self):
        validation = importlib.import_module("validation")
        ordinary = validation.ordinary_path
        self.assertEqual(
            ordinary(r"\\?\C:\Pumas\shared-resources\models", windows=True),
            r"C:\Pumas\shared-resources\models",
        )
        self.assertEqual(
            ordinary(r"\\?\UNC\server\share\models", windows=True), r"\\server\share\models"
        )
        self.assertEqual(ordinary("//?/C:/models", windows=True), r"C:\models")
        self.assertEqual(ordinary(r"C:\models", windows=True), r"C:\models")
        # Elsewhere a path is never rewritten.
        self.assertEqual(ordinary(r"\\?\C:\models", windows=False), r"\\?\C:\models")

    def test_a_root_ending_in_a_space_admits_its_models(self):
        if os.name == "nt":
            self.skipTest("Windows file names cannot end in a space")
        validation = importlib.import_module("validation")
        with tempfile.TemporaryDirectory() as parent:
            root = Path(parent) / "models "
            model = root / "bundle"
            model.mkdir(parents=True)
            os.environ["PUMAS_TORCH_MODEL_ROOTS"] = str(root)
            try:
                self.assertEqual(validation.validate_model_path(str(model)), str(model.resolve()))
            finally:
                os.environ.pop("PUMAS_TORCH_MODEL_ROOTS", None)

    def test_load_request_rejects_path_outside_approved_roots(self):
        with tempfile.TemporaryDirectory() as approved_root:
            with tempfile.TemporaryDirectory() as external_root:
                os.environ["PUMAS_TORCH_MODEL_ROOTS"] = approved_root

                with self.assertRaises(ValueError):
                    self.control_api.LoadModelRequest(
                        model_path=external_root,
                        model_name="external-model",
                    )

    def test_configure_rejects_lan_without_explicit_policy(self):
        with self.assertRaises(ValueError):
            self.control_api.ConfigureRequest(host="0.0.0.0", lan_access=True)

    def test_configure_rejects_lan_without_api_token(self):
        os.environ["PUMAS_TORCH_ALLOW_LAN"] = "1"

        with self.assertRaises(ValueError):
            self.control_api.ConfigureRequest(host="0.0.0.0", lan_access=True)

    def test_configure_accepts_localhost_without_lan_policy(self):
        request = self.control_api.ConfigureRequest(host="localhost")

        self.assertEqual(request.host, "localhost")

    def test_configure_accepts_lan_with_explicit_policy(self):
        os.environ["PUMAS_TORCH_ALLOW_LAN"] = "1"
        os.environ["PUMAS_TORCH_API_TOKEN"] = "test-token"

        request = self.control_api.ConfigureRequest(host="0.0.0.0", lan_access=True)

        self.assertEqual(request.host, "0.0.0.0")
        self.assertTrue(request.lan_access)

    def test_create_app_rejects_lan_without_api_token(self):
        os.environ["PUMAS_TORCH_ALLOW_LAN"] = "1"

        with self.assertRaises(ValueError):
            self.serve.create_app(host="0.0.0.0")

    def test_create_app_installs_token_auth_when_token_configured(self):
        os.environ["PUMAS_TORCH_API_TOKEN"] = "test-token"

        app = self.serve.create_app()

        installed = getattr(app, "user_middleware", None) or app.middleware_handlers
        self.assertEqual(
            [middleware[0] for middleware in map(tuple, installed)], [self.serve.TokenAuth]
        )

    def test_token_helpers_accept_header_and_bearer_tokens(self):
        validation = importlib.import_module("validation")

        self.assertEqual(validation.extract_bearer_token("Bearer test-token"), "test-token")
        self.assertIsNone(validation.extract_bearer_token("Basic test-token"))
        self.assertTrue(validation.token_matches("test-token", "test-token"))
        self.assertFalse(validation.token_matches("wrong-token", "test-token"))

    def test_create_app_returns_fresh_app_instances_without_duplicate_routes(self):
        first = self.serve.create_app()
        second = self.serve.create_app()

        first_paths = [route.path for route in mounted_routes(first)]
        second_paths = [route.path for route in mounted_routes(second)]

        self.assertIsNot(first, second)
        self.assertIsNot(first.state.model_manager, second.state.model_manager)
        self.assertIn("/health", first_paths)
        self.assertEqual(len(first_paths), len(set(first_paths)))
        self.assertEqual(first_paths, second_paths)

    def test_configure_does_not_partially_mutate_config_on_limit_rejection(self):
        class RejectingManager:
            async def set_max_loaded_models(self, max_loaded_models):
                raise RuntimeError("limit too low")

        config = {
            "host": "127.0.0.1",
            "api_port": 8400,
            "max_loaded_models": 4,
            "lan_access": False,
        }
        fake_request = types.SimpleNamespace(
            app=types.SimpleNamespace(
                state=types.SimpleNamespace(
                    config=config,
                    model_manager=RejectingManager(),
                )
            )
        )
        request = self.control_api.ConfigureRequest(host="localhost", max_loaded_models=1)

        with self.assertRaises(self.control_api.HTTPException):
            asyncio.run(self.control_api.configure(request, fake_request))

        self.assertEqual(
            config,
            {
                "host": "127.0.0.1",
                "api_port": 8400,
                "max_loaded_models": 4,
                "lan_access": False,
            },
        )

    def chat(self, **fields):
        fields = {"messages": [{"role": "user", "content": "Hello"}]} | fields
        return self.openai_api.ChatCompletionRequest(model="local-chat", **fields)

    def completion(self, **fields):
        fields = {"model": "local-text", "prompt": "Hello"} | fields
        return self.openai_api.CompletionRequest(**fields)

    def test_openai_text_requests_take_what_the_runtime_applies(self):
        chat = self.chat(
            messages=[
                {"role": "system", "content": ""},
                {"role": "user", "content": "Hello", "name": "caller"},
                {"role": "assistant", "content": "Hi", "reasoning_content": "Greet."},
            ]
            * 1000,
            max_completion_tokens=9,
        ).text_request()
        self.assertEqual(chat.max_tokens, 9)
        self.assertEqual(chat.messages[2]["reasoning_content"], "Greet.")

        sampling = {
            "temperature": 0.0,
            "top_p": 0.5,
            "top_k": -1,
            "min_p": 0.1,
            "repetition_penalty": 1.1,
            "presence_penalty": -2.0,
            "frequency_penalty": 2.0,
            "seed": 42,
            "max_tokens": 4096,
        }
        # A library ID, which names a repository, its files and a revision.
        text = self.completion(model="m" * 4096, prompt=["p" * 2_000_000], stop="", **sampling)
        request = text.text_request()
        self.assertEqual({name: getattr(request, name) for name in sampling}, sampling)
        self.assertEqual(request.stop, ())

    def test_what_asks_for_nothing_is_taken_and_what_asks_for_more_is_refused(self):
        self.chat(
            n=1,
            tools=[],
            tool_choice="auto",
            response_format={"type": "text"},
            logprobs=False,
            user="somebody",
            stream=None,
            stop=None,
        )
        for name, value in {
            "n": 2,
            "tools": [{"type": "function"}],
            "tool_choice": "required",
            "response_format": {"type": "json_object"},
            "logprobs": True,
            "logit_bias": {"1": 5},
        }.items():
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, f"{name}: the Torch"):
                self.chat(**{name: value})
        # 0 asks a completion for the probabilities of its own tokens.
        with self.assertRaisesRegex(ValueError, "logprobs: the Torch"):
            self.completion(logprobs=0)

    def test_openai_chat_response_allows_empty_assistant_output(self):
        response = self.openai_api.ChatCompletionResponse(
            id="chatcmpl-test",
            created=1,
            model="local-chat",
            choices=[
                self.openai_api.ChatChoice(
                    message=self.openai_api.AssistantMessage(
                        role="assistant",
                        content="",
                    ),
                    finish_reason="stop",
                )
            ],
            usage=self.openai_api.UsageInfo(prompt_tokens=3, completion_tokens=1, total_tokens=4),
        )

        self.assertEqual(response.choices[0].message.content, "")
        self.assertEqual(response.choices[0].message.role, "assistant")

    def test_openai_text_requests_refuse_unknown_fields_roles_and_values(self):
        for fields in (
            {"messages": []},
            {"messages": [{"role": "tool", "content": "result"}]},
            {"messages": [{"role": "user", "content": None}]},
            {"messages": [{"role": "user", "content": [{"type": "image_url"}]}]},
            {"messages": [{"role": "user", "content": "Hello", "audio": "x"}]},
            {"temperature": -0.1},
            {"temperature": 2.1},
            {"top_p": 0.0},
            {"top_p": 1.1},
            {"max_tokens": 0},
            {"max_tokens": "12"},
            {"max_tokens": 4, "max_completion_tokens": 5},
            {"stop": ["END", ""]},
            {"mirostat": 1},
        ):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                self.chat(**fields)
        for fields in (
            {"model": ""},
            {"model": "   "},
            {"prompt": ["a", "b"]},
            {"prompt": [1, 2]},
            {"reasoning_effort": "low"},
        ):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                self.completion(**fields)

    @unittest.skipUnless(hasattr(sys.modules["fastapi"], "__version__"), "requires FastAPI")
    def test_a_refusal_has_openais_error_and_names_the_field(self):
        cases = (
            ({"model": "m", "prompt": "p", "mirostat": 1}, 400, "invalid_request", "mirostat: "),
            ({"model": "m", "prompt": "p", "n": 3}, 400, "invalid_request", "n: the Torch"),
            ({"model": "m", "prompt": "p"}, 404, "model_unavailable", "not loaded"),
        )
        for body, status, code, reason in cases:
            with self.subTest(body=body):
                sent = asyncio.run(self.post("/v1/completions", body))
                answer = json.loads(sent[1]["body"])
                self.assertEqual(sent[0]["status"], status)
                self.assertEqual(answer["error"]["code"], code)
                self.assertTrue(reason in answer["error"]["message"], answer)
                self.assertEqual(answer["detail"]["message"], answer["error"]["message"])

    async def post(self, path, body):
        sent, received = [], [{"type": "http.request", "body": json.dumps(body).encode()}]

        async def receive():
            if received:
                return received.pop()
            await asyncio.Event().wait()

        async def send(message):
            sent.append(message)

        scope = {
            "type": "http",
            "method": "POST",
            "path": path,
            "query_string": b"",
            "headers": [(b"content-type", b"application/json")],
        }
        await self.serve.create_app()(scope, receive, send)
        return sent


if __name__ == "__main__":
    unittest.main()
