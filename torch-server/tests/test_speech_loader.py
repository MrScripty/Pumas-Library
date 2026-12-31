"""Speech recognition and synthesis with synthetic Transformers classes.

No model weights are loaded here; these tests pin the loader's task check
against Transformers' own architecture mappings, local-only loading,
request validation, cancellation, finish reasons and the audio it returns.
"""

import base64
import contextlib
import json
import sys
import tempfile
import threading
import types
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from loaders import speech_loader  # noqa: E402
from loaders.speech_loader import (  # noqa: E402
    MAX_AUDIO_SAMPLES,
    MAX_NEW_TOKENS,
    MAX_TEXT_BYTES,
    SPEECH_ANY,
    SPEECH_RECOGNITION,
    SPEECH_SYNTHESIS,
    SpeechCallRefused,
    SpeechCancelled,
    SpeechModel,
    SpeechModelFailed,
    SpeechRuntimeUnsupported,
    architecture_task,
    load_speech_model,
    synthesize,
    transcribe,
    transcription_call,
)
from validation import ModelLoadRefusal  # noqa: E402

EOS = 3
MAPPINGS = ({"whisper", "cohere_asr", "seamless_m4t"}, {"wav2vec2"}, {"vits", "seamless_m4t"})


class Inputs(dict):
    def __init__(self, **kwargs):
        super().__init__(kwargs)
        self.setdefault("audio_chunk_index", [(0, None)])
        self.setdefault("input_features", np.zeros((1, 2, 1), dtype=np.float32))

    def to(self, *args, **kwargs):
        return self


class StoppingCriteria:
    pass


fake_transformers = types.ModuleType("transformers")
fake_transformers.StoppingCriteria = StoppingCriteria
fake_transformers.StoppingCriteriaList = list
fake_torch = types.SimpleNamespace(
    inference_mode=contextlib.nullcontext,
    cuda=types.SimpleNamespace(synchronize=Mock()),
)


def fake_model(sequence, device="cpu", language_in_generate=False):
    model = types.SimpleNamespace()
    model.device = types.SimpleNamespace(type=device)
    model.dtype = "float32"
    model.config = types.SimpleNamespace()
    model.generation_config = types.SimpleNamespace(eos_token_id=EOS)
    generate = Mock(return_value=np.array([sequence]))

    def forward(input_features=None, attention_mask=None, decoder_input_ids=None, input_ids=None):
        raise AssertionError("seq2seq models generate")

    if language_in_generate:

        def generate_with_language(language=None, **kwargs):
            return generate(language=language, **kwargs)

        model.generate = generate_with_language
    else:

        def generate_plain(**kwargs):
            return generate(**kwargs)

        model.generate = generate_plain
    model.calls = generate
    model.forward = forward
    return model


class Processor:
    """A processor whose ``__call__`` may declare a ``language`` parameter."""

    def __init__(self, text="hello world", inputs=None):
        self.text = text
        self.calls = []
        self.inputs = inputs or Inputs()

    def batch_decode(self, output, skip_special_tokens):
        return [f" {self.text} "]


class LanguageProcessor(Processor):
    def __call__(self, audio, sampling_rate, return_tensors, language):
        self.calls.append({"language": language, "sampling_rate": sampling_rate})
        return self.inputs


class PlainProcessor(Processor):
    def __call__(self, audio, sampling_rate, return_tensors):
        self.calls.append({"sampling_rate": sampling_rate})
        return self.inputs


class PromptProcessor(Processor):
    """Takes text before the recording, as Qwen3-ASR's and Granite's do."""

    def __call__(self, text, audio, **kwargs):
        self.calls.append({"text": text, "samples": len(audio), **kwargs})
        return self.inputs


class RequestProcessor(PromptProcessor):
    """Prepares a transcription itself, prompt included, as Qwen3-ASR's does."""

    def apply_transcription_request(self, audio, language=None, prompt=None, **kwargs):
        self.calls.append({"language": language, "samples": len(audio), **kwargs})
        return self.inputs


class TemplateProcessor(PromptProcessor):
    """Has a recording marker and a chat template that takes messages as plain text."""

    audio_token = "<|audio|>"
    chat_template = "USER: {{ content }}"

    def apply_chat_template(self, messages, tokenize, add_generation_prompt):
        return f"USER: {messages[0]['content']} ASSISTANT:"


class PartsProcessor(TemplateProcessor):
    """The same with a template that takes messages as typed parts only."""

    def apply_chat_template(self, messages, tokenize, add_generation_prompt):
        content = messages[0]["content"]
        return "".join(
            part.get("text", f"<bos>{self.audio_token}<eos>") for part in content if part["type"]
        )


def recognizer(model, processor, limit=MAX_NEW_TOKENS):
    return SpeechModel(SPEECH_RECOGNITION, model, processor, limit, transcription_call(processor))


class ArchitectureTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch("loaders.speech_loader._mappings", return_value=MAPPINGS))
        self.model_class = self.enterContext(patch("loaders.speech_loader._seq2seq_class"))
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        (self.root / "model.safetensors").write_bytes(b"weights")

    def config(self, model_type):
        (self.root / "config.json").write_text(json.dumps({"model_type": model_type}))

    def test_task_comes_from_the_transformers_mappings(self):
        self.assertEqual(architecture_task("whisper", SPEECH_RECOGNITION), "seq2seq")
        self.assertEqual(architecture_task("wav2vec2", SPEECH_RECOGNITION), "ctc")
        self.assertEqual(architecture_task("vits", SPEECH_SYNTHESIS), "waveform")
        # An architecture that does both does the task the record declares.
        self.assertEqual(architecture_task("seamless_m4t", SPEECH_SYNTHESIS), "waveform")
        with self.assertRaisesRegex(SpeechRuntimeUnsupported, "text-to-waveform.*'whisper'"):
            architecture_task("whisper", SPEECH_SYNTHESIS)
        with self.assertRaisesRegex(SpeechRuntimeUnsupported, "speech recognition.*'vits'"):
            architecture_task("vits", SPEECH_RECOGNITION)

    def test_an_unstated_task_is_the_one_the_architecture_implements(self):
        self.assertEqual(architecture_task("whisper", SPEECH_ANY), "seq2seq")
        self.assertEqual(architecture_task("wav2vec2", SPEECH_ANY), "ctc")
        self.assertEqual(architecture_task("vits", SPEECH_ANY), "waveform")
        with self.assertRaisesRegex(ModelLoadRefusal, "both transcribes and speaks"):
            architecture_task("seamless_m4t", SPEECH_ANY)
        with self.assertRaisesRegex(SpeechRuntimeUnsupported, "no speech architecture"):
            architecture_task("llama", SPEECH_ANY)

    def test_package_refusals_are_caller_safe_reasons(self):
        self.config("whisper")
        (self.root / "model.safetensors").unlink()
        with self.assertRaisesRegex(ModelLoadRefusal, "safetensors"):
            load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)
        (self.root / "config.json").write_text("{}")
        with self.assertRaisesRegex(ModelLoadRefusal, "model_type"):
            load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)
        with self.assertRaisesRegex(SpeechRuntimeUnsupported, "CPU, CUDA or MPS"):
            load_speech_model(self.root, "xpu", SPEECH_RECOGNITION)

    def test_recognizers_load_from_local_files_without_repository_code(self):
        self.config("whisper")
        processor_class, seq2seq, ctc = Mock(), Mock(), Mock()
        processor_class.from_pretrained.return_value = PlainProcessor()
        model = seq2seq.from_pretrained.return_value
        model.config = types.SimpleNamespace(max_target_positions=448)
        module = types.ModuleType("transformers")
        module.AutoProcessor = processor_class
        module.AutoModelForSpeechSeq2Seq = seq2seq
        module.AutoModelForCTC = ctc
        with patch.dict(sys.modules, {"transformers": module}):
            loaded = load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)
        self.assertEqual(loaded.task, SPEECH_RECOGNITION)
        # The model's declared decoder positions lower Pumas' bound.
        self.assertEqual(loaded.max_new_tokens, 448 - 32)
        processor_class.from_pretrained.assert_called_once_with(
            str(self.root), local_files_only=True, trust_remote_code=False
        )
        seq2seq.from_pretrained.assert_called_once_with(
            str(self.root),
            local_files_only=True,
            trust_remote_code=False,
            use_safetensors=True,
            dtype="auto",
            device_map="cpu",
        )
        ctc.from_pretrained.assert_not_called()
        model.eval.assert_called_once()

        self.config("wav2vec2")
        with patch.dict(sys.modules, {"transformers": module}):
            loaded = load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)
        self.assertIsNone(loaded.max_new_tokens)
        ctc.from_pretrained.assert_called_once()

    def test_a_processor_pumas_cannot_call_is_refused_before_its_weights_load(self):
        self.config("whisper")
        module = types.ModuleType("transformers")
        module.AutoProcessor = Mock()
        module.AutoProcessor.from_pretrained.return_value = PromptProcessor()
        module.AutoModelForSpeechSeq2Seq = module.AutoModelForCTC = weights = Mock()
        with patch.dict(sys.modules, {"transformers": module}):
            with self.assertRaisesRegex(ModelLoadRefusal, "PromptProcessor needs text"):
                load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)
        weights.from_pretrained.assert_not_called()

    def test_a_package_without_recording_settings_is_refused_by_the_missing_files(self):
        module = types.ModuleType("transformers")
        failing = Mock(side_effect=OSError("no file in /private/path"))
        module.AutoProcessor = types.SimpleNamespace(from_pretrained=failing)
        module.AutoModelForSpeechSeq2Seq = module.AutoModelForCTC = Mock()
        module.pipeline = failing

        def refusal(task=SPEECH_RECOGNITION):
            with patch.dict(sys.modules, {"transformers": module}):
                with self.assertRaises(ModelLoadRefusal) as refused:
                    load_speech_model(self.root, "cpu", task)
            self.assertNotIn("/private/path", str(refused.exception))
            return str(refused.exception)

        neither = "neither preprocessor_config.json nor processor_config.json"
        for model_type in ("whisper", "wav2vec2"):
            self.config(model_type)
            self.assertIn(neither, refusal())
        combined = self.root / "processor_config.json"
        combined.write_text(json.dumps({"processor_class": "GraniteSpeechProcessor"}))
        self.assertIn("no preprocessor_config.json, and no recording settings", refusal())

        # With the settings there, something else is wrong, and no file is blamed.
        for section in ("feature_extractor", "audio_processor"):
            combined.write_text(json.dumps({section: {}}))
            self.assertNotIn("_config.json", refusal())
        combined.unlink()
        preprocessor = self.root / "preprocessor_config.json"
        preprocessor.write_text("{}")
        self.assertNotIn("_config.json", refusal())
        preprocessor.unlink()
        # Text-to-speech packages load without them.
        self.config("vits")
        self.assertNotIn("_config.json", refusal(SPEECH_SYNTHESIS))

    def test_a_package_whose_drive_went_away_is_not_called_incomplete(self):
        self.config("whisper")
        module = types.ModuleType("transformers")

        def gone(*args, **kwargs):
            (self.root / "config.json").unlink()
            raise OSError("no such device")

        module.AutoProcessor = types.SimpleNamespace(from_pretrained=gone)
        module.AutoModelForSpeechSeq2Seq = module.AutoModelForCTC = Mock()
        with patch.dict(sys.modules, {"transformers": module}):
            with self.assertRaisesRegex(ModelLoadRefusal, "could not read"):
                load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)

    def test_a_model_that_takes_the_language_under_another_name_is_refused(self):
        class TranslationModel:
            def generate(self, input_features=None, tgt_lang=None, **kwargs):
                raise AssertionError("refused at load")

        self.config("seamless_m4t")
        module = types.ModuleType("transformers")
        module.AutoProcessor = Mock()
        module.AutoProcessor.from_pretrained.return_value = PlainProcessor()
        module.AutoModelForSpeechSeq2Seq = module.AutoModelForCTC = weights = Mock()
        self.model_class.return_value = TranslationModel
        with patch.dict(sys.modules, {"transformers": module}):
            with self.assertRaisesRegex(ModelLoadRefusal, "TranslationModel needs tgt_lang"):
                load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)
        self.model_class.assert_called_once_with("seamless_m4t")
        weights.from_pretrained.assert_not_called()

    def test_synthesizers_load_through_the_text_to_audio_pipeline(self):
        self.config("vits")
        module = types.ModuleType("transformers")
        module.pipeline = Mock()
        with patch.dict(sys.modules, {"transformers": module}):
            loaded = load_speech_model(self.root, "cpu", SPEECH_SYNTHESIS)
        self.assertEqual(loaded.task, SPEECH_SYNTHESIS)
        module.pipeline.assert_called_once_with(
            "text-to-audio",
            model=str(self.root),
            device="cpu",
            dtype="auto",
            trust_remote_code=False,
            model_kwargs={"use_safetensors": True},
        )

    def test_a_reinstall_is_advised_only_where_it_helps(self):
        def refused(package, installation):
            record = self.root / "runtime.json"
            record.write_text(json.dumps(installation), encoding="utf-8")
            with patch.object(sys, "prefix", str(self.root / "venv")):
                return speech_loader._missing_package(package)

        older = {"modalities": ["text", "audio"], "omitted_packages": {}}
        reason = "No official torchaudio wheel for Torch 2.14.1+cu130 matches this Python"
        left_out = {"modalities": ["text", "audio"], "omitted_packages": {"torchaudio": reason}}
        # An install made before the package was part of every install.
        for package in ("torchaudio", "mistral-common", "mistral_common", "librosa"):
            self.assertIn("reinstall the runtime", refused(package, older))
        self.assertIn("reinstall the runtime", refused("mistral-common", left_out))
        # The install left it out, so another would too.
        message = refused("torchaudio", left_out)
        self.assertIn(reason, message)
        self.assertNotIn("reinstall", message)
        message = refused("librosa", {"omitted_modalities": {"audio": "No wheel for llvmlite"}})
        self.assertIn("No wheel for llvmlite", message)
        without_image = {"omitted_modalities": {"image": "No wheel for diffusers"}}
        for package in ("Torchvision", "sdnq"):
            self.assertIn("No wheel for diffusers", refused(package, without_image))
        for package in ("protobuf", "google.protobuf", "torchvision"):
            self.assertIn("reinstall the runtime", refused(package, older))
        # Speech brings these too, whatever happened to image support.
        for package in ("accelerate", "protobuf"):
            self.assertIn("reinstall the runtime", refused(package, without_image))
        self.assertIn(reason, refused("torchaudio.transforms", left_out))
        self.assertIn("may not bring", refused("phonemizer", older))
        self.assertIn("details are in the Torch runtime log", refused(None, older))
        with patch.object(sys, "prefix", str(self.root / "elsewhere" / "venv")):
            self.assertIn("reinstall", speech_loader._missing_package("torchaudio"))

    def test_a_missing_runtime_package_is_named(self):
        self.config("cohere_asr")
        module = types.ModuleType("transformers")

        class AutoProcessor:
            @staticmethod
            def from_pretrained(*args, **kwargs):
                raise ImportError("requires librosa", name="librosa")

        module.AutoProcessor = AutoProcessor
        module.AutoModelForSpeechSeq2Seq = module.AutoModelForCTC = Mock()
        with patch.dict(sys.modules, {"transformers": module}):
            with self.assertRaisesRegex(SpeechRuntimeUnsupported, "needs librosa.*reinstall"):
                load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)

        # Transformers' own requirement errors name the package only in text
        # (observed live with Cohere ASR on a runtime without librosa).
        def unnamed(*args, **kwargs):
            raise ImportError(
                "CohereAsrFeatureExtractor requires the librosa library. But that was not "
                "found in your environment at /private/path"
            )

        AutoProcessor.from_pretrained = staticmethod(unnamed)
        with patch.dict(sys.modules, {"transformers": module}):
            with self.assertRaises(SpeechRuntimeUnsupported) as refused:
                load_speech_model(self.root, "cpu", SPEECH_RECOGNITION)
        self.assertIn("needs librosa", str(refused.exception))
        self.assertNotIn("/private/path", str(refused.exception))


class TranscriptionCallTests(unittest.TestCase):
    def test_a_transcription_request_is_preferred_and_writes_the_prompt(self):
        processor = RequestProcessor()
        transcription_call(processor).prepare([0.0, 0.0], "de")
        self.assertEqual(
            processor.calls, [{"language": "de", "samples": 2, "return_tensors": "pt"}]
        )

    def test_a_recording_goes_by_name_wherever_the_signature_puts_it(self):
        class AudioLast(Processor):
            def __call__(self, images=None, text=None, audio=None, **kwargs):
                self.calls.append((images, text, audio, kwargs))

        class Undeclared(Processor):
            """Reads ``audio`` from its keywords only, as SpeechT5's does."""

            def __call__(self, *args, **kwargs):
                self.calls.append((args, kwargs))

        options = {"return_tensors": "pt", "sampling_rate": 16000}
        for processor, expected in (
            (AudioLast(), (None, None, "pcm", options)),
            (Undeclared(), ((), {"audio": "pcm", **options})),
        ):
            with self.subTest(processor=type(processor).__name__):
                transcription_call(processor).prepare("pcm", "en")
                self.assertEqual(processor.calls, [expected])

    def test_the_language_of_the_recording_is_found_under_its_declared_name(self):
        class Translator(Processor):
            def apply_transcription_request(
                self, audio, source_language="en", target_language=None, **kwargs
            ):
                self.calls.append((source_language, target_language))

        processor = Translator()
        transcription_call(processor).prepare("pcm", "fr")
        self.assertEqual(processor.calls, [("fr", None)])

    def test_required_text_is_the_models_own_template_around_the_recording(self):
        for processor, start, end in (
            (TemplateProcessor(), "USER: <|audio|>Transcribe", " ASSISTANT:"),
            (PartsProcessor(), "<bos><|audio|><eos>Transcribe", "capitalization."),
        ):
            with self.subTest(processor=type(processor).__name__):
                transcription_call(processor).prepare([0.0], "en")
                text = processor.calls[0]["text"]
                self.assertTrue(text.startswith(start) and text.endswith(end), text)

    def test_a_template_that_drops_the_recording_is_not_used(self):
        class Dropping(TemplateProcessor):
            def apply_chat_template(self, messages, tokenize, add_generation_prompt):
                return "USER: hello"

        with self.assertRaisesRegex(ModelLoadRefusal, "Dropping needs text.*no chat template"):
            transcription_call(Dropping())

    def test_what_pumas_cannot_provide_is_named(self):
        class NeedsModelId(Processor):
            def apply_transcription_request(self, audio, model_id, language=None):
                raise AssertionError("refused before the call")

        class TextOnly(Processor):
            def __call__(self, text, **kwargs):
                raise AssertionError("refused before the call")

        class OtherRate(PlainProcessor):
            feature_extractor = types.SimpleNamespace(sampling_rate=24000)

        for processor, reason in (
            (NeedsModelId(), "NeedsModelId needs model_id"),
            (TextOnly(), "TextOnly declares no parameter for a recording"),
            (OtherRate(), "OtherRate takes audio at 24000 Hz.*16000 Hz"),
        ):
            with self.subTest(reason=reason), self.assertRaisesRegex(ModelLoadRefusal, reason):
                transcription_call(processor)


class TranscriptionTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(
            patch.dict(sys.modules, {"torch": fake_torch, "transformers": fake_transformers})
        )
        self.pcm = np.zeros(1600, dtype="<i2").tobytes()

    def test_language_goes_to_the_processor_that_declares_it(self):
        model, processor = fake_model([0, 7, 8, EOS]), LanguageProcessor()
        self.assertEqual(
            transcribe(recognizer(model, processor), self.pcm, "en", threading.Event()),
            ("hello world", "stop"),
        )
        kwargs = model.calls.call_args.kwargs
        # Processor metadata the model's forward pass does not take is dropped.
        self.assertNotIn("audio_chunk_index", kwargs)
        self.assertNotIn("language", kwargs)
        self.assertEqual(kwargs["max_new_tokens"], MAX_NEW_TOKENS)
        self.assertEqual(processor.calls, [{"language": "en", "sampling_rate": 16000}])

    def test_language_goes_to_generate_when_the_processor_has_none(self):
        model = fake_model([0, 7, EOS], language_in_generate=True)
        transcribe(recognizer(model, PlainProcessor()), self.pcm, "de", threading.Event())
        self.assertEqual(model.calls.call_args.kwargs["language"], "de")
        # A model that takes no language transcribes as trained.
        model = fake_model([0, 7, EOS])
        transcribe(recognizer(model, PlainProcessor()), self.pcm, "de", threading.Event())
        self.assertNotIn("language", model.calls.call_args.kwargs)

    def test_an_english_only_model_is_told_no_language_and_refuses_others(self):
        # Such a Whisper model refuses to be told any language, even "en".
        model = fake_model([0, 7, EOS], language_in_generate=True)
        model.generation_config.is_multilingual = False
        transcribe(recognizer(model, PlainProcessor()), self.pcm, "en", threading.Event())
        self.assertIsNone(model.calls.call_args.kwargs["language"])
        with self.assertRaisesRegex(ValueError, "English only, not language 'fr'"):
            transcribe(recognizer(model, PlainProcessor()), self.pcm, "fr", threading.Event())
        model.calls.assert_called_once()

    def test_ending_before_the_bound_is_stop_even_without_a_returned_eos(self):
        # Whisper's generate strips the end-of-sequence token it stopped on.
        model = fake_model([0, 7, 8])
        result = transcribe(recognizer(model, PlainProcessor()), self.pcm, "en", threading.Event())
        self.assertEqual(result[1], "stop")

    def test_reports_length_when_the_token_bound_is_reached(self):
        model = fake_model([0, *([7] * 40)])
        result = transcribe(
            recognizer(model, PlainProcessor(), 40), self.pcm, "en", threading.Event()
        )
        self.assertEqual(result[1], "length")
        self.assertEqual(model.calls.call_args.kwargs["max_new_tokens"], 40)
        model = fake_model([0, *([7] * (MAX_NEW_TOKENS - 1)), EOS])
        self.assertEqual(
            transcribe(recognizer(model, PlainProcessor()), self.pcm, "en", threading.Event())[1],
            "length",
        )
        # The decoder prompt is not generated output.
        processor = PlainProcessor(inputs=Inputs(decoder_input_ids=np.array([[0, 5, 6]])))
        model = fake_model([0, 5, 6, *([7] * (MAX_NEW_TOKENS - 2)), EOS])
        self.assertEqual(
            transcribe(recognizer(model, processor), self.pcm, "en", threading.Event())[1], "stop"
        )

    def test_a_prompt_the_model_repeats_is_not_part_of_the_transcript(self):
        class Decoding(RequestProcessor):
            def batch_decode(self, output, skip_special_tokens):
                return [" ".join(str(int(token)) for token in row) for row in output]

        prompt = Inputs(input_ids=np.array([[4, 5, 6]]))
        # Returned with its prompt, and with the new tokens only.
        for sequence in ([4, 5, 6, 7, 8], [7, 8]):
            with self.subTest(sequence=sequence):
                loaded = recognizer(fake_model(sequence), Decoding(inputs=prompt), 3)
                self.assertEqual(
                    transcribe(loaded, self.pcm, "en", threading.Event()), ("7 8", "stop")
                )
        loaded = recognizer(fake_model([4, 5, 6, 7, 8]), Decoding(inputs=prompt), 2)
        self.assertEqual(transcribe(loaded, self.pcm, "en", threading.Event()), ("7 8", "length"))

    def test_a_processor_that_takes_the_words_out_of_its_output_does(self):
        class Tagged(RequestProcessor):
            def extract_transcription(self, texts):
                return [text.split("<asr_text>")[1] for text in texts]

        processor = Tagged("language English<asr_text>hello", inputs=Inputs())
        self.assertEqual(
            transcribe(
                recognizer(fake_model([0, 7]), processor), self.pcm, "en", threading.Event()
            )[0],
            "hello",
        )

    def test_a_refused_call_gives_a_reason_without_the_librarys_text(self):
        def raising(error):
            def raises(*args, **kwargs):
                raise error

            return raises

        def attempt(owner, error, language="en"):
            model = fake_model([0, EOS])
            processor = LanguageProcessor()
            if owner == "processor":
                call = transcription_call(processor)
                call = type(call)(raising(error), call.language, call.fixed)
                loaded = SpeechModel(SPEECH_RECOGNITION, model, processor, 8, call)
            elif owner == "decoding":
                processor.batch_decode = raising(error)
                loaded = recognizer(model, processor)
            else:
                model.calls.side_effect = error
                loaded = recognizer(model, processor)
            with self.assertLogs("loaders.speech_loader", "WARNING") as logged:
                with self.assertRaises(
                    (SpeechCallRefused, SpeechModelFailed, ValueError)
                ) as refused:
                    transcribe(loaded, self.pcm, language, threading.Event())
            # The library's own text is in the log and never in the answer.
            self.assertIn("/private/path", "".join(logged.output))
            self.assertNotIn("/private/path", str(refused.exception))
            return refused.exception

        refused = attempt("processor", TypeError("missing 'audio' in /private/path"))
        self.assertIsInstance(refused, SpeechCallRefused)
        self.assertRegex(str(refused), r"LanguageProcessor could not process.*\(TypeError\)")
        refused = attempt("processor", ValueError("unknown language in /private/path"), "el")
        self.assertIsInstance(refused, ValueError)
        self.assertRegex(str(refused), "language 'el'")
        # The language went to the processor, so a later failure is not about it.
        for owner in ("generate", "decoding"):
            refused = attempt(owner, ValueError("unused model_kwargs in /private/path"))
            self.assertIsInstance(refused, SpeechModelFailed)
        missing = ImportError("X requires the librosa library, not found in /private/path")
        self.assertRegex(str(attempt("processor", missing)), "needs librosa")

    def test_ctc_models_decode_in_one_pass(self):
        logits = Mock()
        logits.argmax.return_value = "ids"

        class CTCModel:
            device = types.SimpleNamespace(type="cpu")
            dtype = "float32"

            def forward(self, input_features=None):
                raise AssertionError("called through __call__")

            def __call__(self, **inputs):
                self.inputs = inputs
                return types.SimpleNamespace(logits=logits)

        model = CTCModel()
        loaded = recognizer(model, PlainProcessor(), None)
        self.assertEqual(
            transcribe(loaded, self.pcm, "en", threading.Event()), ("hello world", "stop")
        )
        logits.argmax.assert_called_once_with(dim=-1)
        self.assertEqual(set(model.inputs), {"input_features"})

    def test_cuda_work_is_synchronized_when_generation_fails_or_is_cancelled(self):
        for failing in (True, False):
            fake_torch.cuda.synchronize.reset_mock()
            cancel = threading.Event()
            model = fake_model([0, EOS], device="cuda")
            if failing:
                model.calls.side_effect = RuntimeError("kernel failure")
            else:
                model.calls.side_effect = lambda **_: cancel.set() or np.array([[0, EOS]])
            with self.assertRaises(RuntimeError if failing else SpeechCancelled):
                transcribe(recognizer(model, PlainProcessor()), self.pcm, "en", cancel)
            fake_torch.cuda.synchronize.assert_called_once()
        # A synchronize failure never replaces the original error.
        fake_torch.cuda.synchronize.side_effect = RuntimeError("sync")
        try:
            model = fake_model([0, EOS], device="cuda")
            model.calls.side_effect = RuntimeError("original")
            with self.assertRaisesRegex(RuntimeError, "original"):
                transcribe(recognizer(model, PlainProcessor()), self.pcm, "en", threading.Event())
        finally:
            fake_torch.cuda.synchronize.side_effect = None

    def test_invalid_audio_language_and_task_are_refused_before_the_processor(self):
        processor = PlainProcessor()
        loaded = recognizer(fake_model([0, EOS]), processor)
        for pcm in (b"", b"\x00", b"\x00" * (MAX_AUDIO_SAMPLES * 2 + 2), "text"):
            with self.subTest(pcm=type(pcm)), self.assertRaises(ValueError):
                transcribe(loaded, pcm, "en", threading.Event())
        with self.assertRaisesRegex(ValueError, "language must be one of"):
            transcribe(loaded, self.pcm, "xx", threading.Event())
        synthesis = SpeechModel(SPEECH_SYNTHESIS, Mock(), None)
        with self.assertRaisesRegex(ValueError, "does not support audio transcription"):
            transcribe(synthesis, self.pcm, "en", threading.Event())
        self.assertEqual(processor.calls, [])

    def test_cancellation_before_generation_discards_the_result(self):
        cancel = threading.Event()
        cancel.set()
        processor = PlainProcessor()
        with self.assertRaises(SpeechCancelled):
            transcribe(recognizer(fake_model([0, EOS]), processor), self.pcm, "en", cancel)
        self.assertEqual(processor.calls, [])

    def test_oversized_text_is_refused(self):
        processor = PlainProcessor("x" * (MAX_TEXT_BYTES + 1))
        with self.assertRaisesRegex(ValueError, "oversized"):
            transcribe(
                recognizer(fake_model([0, EOS]), processor), self.pcm, "en", threading.Event()
            )


class SynthesisTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(
            patch.dict(sys.modules, {"torch": fake_torch, "transformers": fake_transformers})
        )

    def synthesizer(self, audio, rate=16000, generates=False):
        pipeline = Mock(return_value={"audio": audio, "sampling_rate": rate})
        pipeline.device = types.SimpleNamespace(type="cpu")
        pipeline.model = types.SimpleNamespace(can_generate=lambda: generates)
        return SpeechModel(SPEECH_SYNTHESIS, pipeline, None)

    def decode(self, result):
        return np.frombuffer(base64.b64decode(result["data_base64"]), dtype="<f4")

    def test_returns_float_pcm_at_the_model_sample_rate(self):
        loaded = self.synthesizer(np.array([[0.5, -2.0, 0.25]], dtype=np.float32), rate=22050)
        result = synthesize(loaded, "hello", None, threading.Event())
        self.assertEqual(
            {
                key: result[key]
                for key in ("encoding", "sample_rate_hz", "channels", "sample_count")
            },
            {"encoding": "pcm_f32le", "sample_rate_hz": 22050, "channels": 1, "sample_count": 3},
        )
        # Samples are clipped into [-1, 1].
        self.assertEqual(self.decode(result).tolist(), [0.5, -1.0, 0.25])
        loaded.model.assert_called_once_with("hello")

    def test_a_declared_speaker_reaches_a_multi_speaker_forward_pass(self):
        loaded = self.synthesizer(np.zeros(4, dtype=np.float32))

        def forward(input_ids=None, speaker_id=None):
            raise AssertionError("called through the pipeline")

        loaded.model.model = types.SimpleNamespace(can_generate=lambda: False, forward=forward)
        synthesize(loaded, "hi", 3, threading.Event())
        loaded.model.assert_called_once_with("hi", forward_params={"speaker_id": 3})
        # A model without speakers refuses one rather than ignoring it.
        single = self.synthesizer(np.zeros(4, dtype=np.float32))
        single.model.model = types.SimpleNamespace(
            can_generate=lambda: False, forward=lambda input_ids=None: None
        )
        with self.assertRaisesRegex(ValueError, "takes no speaker id"):
            synthesize(single, "hi", 3, threading.Event())
        single.model.assert_not_called()

    def test_stereo_is_interleaved_by_frame(self):
        audio = np.array([[0.1, 0.2], [0.3, 0.4]], dtype=np.float32)
        result = synthesize(self.synthesizer(audio), "hi", None, threading.Event())
        self.assertEqual(result["channels"], 2)
        self.assertEqual(result["sample_count"], 2)
        np.testing.assert_allclose(self.decode(result), [0.1, 0.3, 0.2, 0.4], rtol=1e-6)

    def test_generative_models_receive_a_cancellation_criterion(self):
        loaded = self.synthesizer(np.zeros(4, dtype=np.float32), generates=True)
        synthesize(loaded, "hi", None, threading.Event())
        options = loaded.model.call_args.kwargs["generate_kwargs"]
        self.assertEqual(len(options["stopping_criteria"]), 1)

    def test_a_model_that_fails_on_the_text_answers_without_the_library_text(self):
        class SomeModel:
            can_generate = staticmethod(lambda: False)

            def forward(self, input_ids=None, speaker_id=None):
                raise AssertionError("called through the pipeline")

        def attempt(error, speaker_id=None):
            loaded = self.synthesizer(np.zeros(4, dtype=np.float32))
            loaded.model.model = SomeModel()
            loaded.model.side_effect = error
            with (
                self.assertLogs("loaders.speech_loader", "WARNING") as logged,
                self.assertRaises((SpeechModelFailed, SpeechCallRefused, ValueError)) as refused,
            ):
                synthesize(loaded, "hi", speaker_id, threading.Event())
            self.assertNotIn("/private/path", str(refused.exception))
            # The log keeps what the answer leaves out.
            self.assertIn("/private/path", "".join(logged.output))
            return refused.exception

        failed = attempt(ValueError("bad vocabulary in /private/path"))
        self.assertIsInstance(failed, SpeechModelFailed)
        self.assertRegex(str(failed), r"SomeModel could not process the text \(ValueError\)")
        failed = attempt(KeyError("/private/path"), speaker_id=3)
        self.assertIsInstance(failed, SpeechModelFailed)
        # The speaker is the caller's choice, so it may be what to change.
        failed = attempt(ValueError("speaker out of range, see /private/path"), speaker_id=99)
        self.assertIsInstance(failed, ValueError)
        self.assertIn("speaker_id 99", str(failed))
        failed = attempt(ImportError("no /private/path", name="phonemizer"))
        self.assertIsInstance(failed, SpeechCallRefused)
        self.assertIn("SomeModel needs phonemizer", str(failed))

    def test_unusable_outputs_and_inputs_are_refused(self):
        cases = (
            (self.synthesizer(np.zeros(4, dtype=np.float32), rate=None), "sample rate"),
            (self.synthesizer(np.array([np.nan], dtype=np.float32)), "non-finite"),
            (self.synthesizer(np.zeros((3, 3, 3), dtype=np.float32)), "shape"),
        )
        for loaded, reason in cases:
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                synthesize(loaded, "hi", None, threading.Event())
        with self.assertRaisesRegex(ValueError, "blank"):
            synthesize(self.synthesizer(np.zeros(4)), "  ", None, threading.Event())
        with self.assertRaisesRegex(ValueError, "does not generate speech"):
            synthesize(recognizer(Mock(), Mock()), "hi", None, threading.Event())
        cancel = threading.Event()
        cancel.set()
        with self.assertRaises(SpeechCancelled):
            synthesize(self.synthesizer(np.zeros(4)), "hi", None, cancel)


if __name__ == "__main__":
    unittest.main()
