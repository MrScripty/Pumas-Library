"""Optional adapter diagnostics and core probe status stay separate."""

import importlib.util
import hashlib
import json
import sys
import tempfile
import types
from pathlib import Path
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "probe_runtime", Path(__file__).resolve().parents[1] / "probe_runtime.py"
)
probe_runtime = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe_runtime)


class SvdquantPrecisionProbeTests(TestCase):
    def test_the_backend_decides_the_precision_per_nvidia_gpu(self):
        utils = types.ModuleType("nunchaku.utils")
        utils.get_precision = lambda precision, device: {"cuda:0": "fp4", "cuda:1": "int4"}[device]
        hardware = {"cuda": "13.4", "hip": None, "devices": [{}, {}]}
        modules = {"nunchaku": types.ModuleType("nunchaku"), "nunchaku.utils": utils}
        with patch.dict(sys.modules, modules):
            result = probe_runtime.svdquant_precision_probe(hardware, ["nunchaku"])
        self.assertEqual(result["status"], "passed")
        self.assertEqual(result["precisions"], ["fp4", "int4"])

    def test_rocm_and_absent_gpus_are_not_reported_as_svdq_capable(self):
        # A ROCm gfx12 GPU reports compute capability 12.0 too.
        rocm = {"cuda": None, "hip": "6.4", "devices": [{"capability": [12, 0]}]}
        result = probe_runtime.svdquant_precision_probe(rocm, ["nunchaku"])
        self.assertEqual(result["status"], "unavailable")
        self.assertIn("ROCm", result["reason"])
        none = probe_runtime.svdquant_precision_probe({"cuda": "13.4", "devices": []}, ["nunchaku"])
        self.assertEqual(none["status"], "unavailable")
        self.assertEqual(probe_runtime.svdquant_precision_probe(rocm, [])["status"], "not selected")


class AdapterImportProbeTests(TestCase):
    def test_missing_adapter_is_scoped_to_its_feature(self):
        with patch.object(
            probe_runtime.importlib, "import_module", side_effect=ImportError("nunchaku missing")
        ):
            result = probe_runtime.adapter_import_probe(("nunchaku",), ())
        self.assertEqual(result["status"], "unavailable")
        self.assertEqual(result["scope"], "adapter imports")
        self.assertIn("nunchaku missing", result["error"])

    def test_imports_do_not_claim_model_execution(self):
        with (
            patch.object(
                probe_runtime.importlib,
                "import_module",
                return_value=SimpleNamespace(ZImagePipeline=object()),
            ),
            patch.object(probe_runtime.importlib.metadata, "version", return_value="0.37.0"),
        ):
            result = probe_runtime.adapter_import_probe(
                ("diffusers",), (("diffusers", "ZImagePipeline"),)
            )
        self.assertEqual(result["status"], "inconclusive")
        self.assertEqual(result["versions"]["diffusers"], "0.37.0")

    def test_core_failure_is_reported_even_if_optional_adapter_unavailable(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "resolution.json").write_text(
                json.dumps({"torch": "2.10.0+cpu", "adapter": "none", "artifacts": []})
            )
            (root / "serve.py").write_text("# fixture\n")

            async def health():
                return {"status": "ok", "protocol": 3}

            app = SimpleNamespace(
                routes=[SimpleNamespace(), SimpleNamespace(path="/health", endpoint=health)]
            )
            fake_serve = SimpleNamespace(create_app=lambda: app)
            with (
                patch.dict("sys.modules", {"serve": fake_serve}),
                patch.object(
                    probe_runtime.importlib,
                    "import_module",
                    side_effect=ImportError("torch missing"),
                ),
            ):
                result = probe_runtime.probe(root, root)
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["capabilities"]["torch_import"]["status"], "failed")
        self.assertEqual(result["capabilities"]["sidecar_app"]["status"], "passed")
        self.assertRegex(result["recorded_at"], r"^\d{4}-\d{2}-\d{2}T")
        self.assertEqual(len(result["context"]["hardware_fingerprint"]), 64)
        canonical_hardware = {
            "cuda": None,
            "hip": None,
            "device_count": 0,
            "devices": [],
            "mps_available": False,
        }
        self.assertEqual(
            result["context"]["hardware_fingerprint"],
            hashlib.sha256(
                json.dumps(canonical_hardware, sort_keys=True, separators=(",", ":")).encode()
            ).hexdigest(),
        )
        self.assertEqual(len(result["context"]["interpreter_sha256"]), 64)
        self.assertEqual(len(result["context"]["distributions_sha256"]), 64)
        self.assertIn("serve.py", result["context"]["runtime_files_sha256"])
        # An extra is probed only on request; no model family is probed.
        self.assertNotIn("flux2_klein", result["capabilities"])
        self.assertEqual(result["capabilities"]["svdquant"]["status"], "not selected")
        self.assertEqual(result["capabilities"]["text_modality"]["status"], "unavailable")

    def test_missing_modality_packages_are_partial_with_passing_core(self):
        class Tensor:
            def __matmul__(self, _other):
                return self

            def tolist(self):
                return [[2.0, 2.0], [2.0, 2.0]]

        fake_torch = SimpleNamespace(
            __version__="2.10.0+cpu",
            ones=lambda *_: Tensor(),
            backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda: True)),
        )

        async def health():
            return {"status": "ok", "protocol": 3}

        app = SimpleNamespace(routes=[SimpleNamespace(path="/health", endpoint=health)])
        fake_serve = SimpleNamespace(create_app=lambda: app)

        def import_module(name):
            if name == "torch":
                return fake_torch
            raise ImportError(f"{name} missing")

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "resolution.json").write_text(
                json.dumps({"torch": "2.10.0+cpu", "extras": [], "artifacts": []})
            )
            (root / "serve.py").write_text("# fixture\n")
            with (
                patch.dict("sys.modules", {"serve": fake_serve}),
                patch.object(probe_runtime.importlib, "import_module", side_effect=import_module),
                patch.object(
                    probe_runtime,
                    "device_probe",
                    return_value=(
                        {"cuda": None, "hip": None, "devices": []},
                        {"status": "unavailable", "scope": "CUDA tensor operation"},
                    ),
                ),
            ):
                result = probe_runtime.probe(root, root)
        self.assertEqual(result["core_status"], "passed")
        # No extra was requested; missing modality packages are reported.
        self.assertEqual(result["adapter_status"], "not selected")
        self.assertEqual(result["status"], "partial")
        for modality in ("text", "image", "audio"):
            capability = result["capabilities"][f"{modality}_modality"]
            self.assertEqual(capability["status"], "unavailable")
            self.assertIn("missing", capability["error"])
        canonical_hardware = {
            "cuda": None,
            "hip": None,
            "device_count": 0,
            "devices": [],
            "mps_available": True,
        }
        expected_fingerprint = hashlib.sha256(
            json.dumps(canonical_hardware, sort_keys=True, separators=(",", ":")).encode()
        ).hexdigest()
        self.assertEqual(result["context"]["hardware_fingerprint"], expected_fingerprint)

    def test_cohere_asr_probe_checks_imports_and_floors_without_a_model(self):
        symbols = {
            name: object()
            for name in (
                "AutoProcessor",
                "CohereAsrForConditionalGeneration",
                "StoppingCriteria",
                "StoppingCriteriaList",
            )
        }
        versions = {"torch": "2.10.0+cpu", "transformers": "5.4.0", "accelerate": "1.12.0"}

        def probe(overrides=None, available=symbols):
            current = {**versions, **(overrides or {})}
            with (
                patch.object(
                    probe_runtime.importlib,
                    "import_module",
                    return_value=SimpleNamespace(**available),
                ) as imported,
                patch.object(
                    probe_runtime.importlib.metadata,
                    "version",
                    side_effect=lambda name: current.get(name, "1.0.0"),
                ),
            ):
                return probe_runtime.cohere_asr_import_probe(), imported

        result, imported = probe()
        self.assertEqual(result["status"], "inconclusive")
        self.assertEqual(result["profile"], "cohere-asr")
        self.assertIn("no model loaded", result["scope"])
        self.assertIn("librosa", [call.args[0] for call in imported.call_args_list])
        for name, current in (("transformers", "5.12.0"), ("transformers", "6.0.0.dev0")):
            with self.subTest(name=name, current=current):
                self.assertEqual(probe({name: current})[0]["status"], "inconclusive")
        for name, wrong in (
            ("torch", "2.3.1+cpu"),
            ("transformers", "4.57.6"),
            ("accelerate", "1.0.0"),
        ):
            with self.subTest(name=name, wrong=wrong):
                self.assertEqual(probe({name: wrong})[0]["status"], "unavailable")
        missing = {k: v for k, v in symbols.items() if k != "CohereAsrForConditionalGeneration"}
        self.assertEqual(probe(available=missing)[0]["status"], "unavailable")

    def test_every_install_probes_modalities_and_families_without_a_selection(self):
        class Tensor:
            def __matmul__(self, _other):
                return self

            def tolist(self):
                return [[2.0, 2.0], [2.0, 2.0]]

        torch = SimpleNamespace(__version__="2.10.0+cpu", ones=lambda *_: Tensor())

        async def health():
            return {"status": "ok", "protocol": 3}

        serve = SimpleNamespace(
            create_app=lambda: SimpleNamespace(
                routes=[SimpleNamespace(path="/health", endpoint=health)]
            )
        )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "serve.py").write_text("# fixture")
            for extras in ([], ["nunchaku"]):
                (root / "resolution.json").write_text(
                    json.dumps(
                        {
                            "torch": torch.__version__,
                            "extras": extras,
                            "omitted_modalities": {"image": "No compatible wheel for torchvision"},
                            "artifacts": [],
                        }
                    )
                )
                with (
                    patch.dict("sys.modules", {"serve": serve}),
                    patch.object(probe_runtime.importlib, "import_module", return_value=torch),
                    patch.object(
                        probe_runtime,
                        "device_probe",
                        return_value=(
                            {"cuda": None, "hip": None, "devices": []},
                            {"status": "unavailable"},
                        ),
                    ),
                    patch.object(
                        probe_runtime,
                        "adapter_import_probe",
                        return_value={"status": "inconclusive"},
                    ) as imports,
                    patch.object(
                        probe_runtime,
                        "cohere_asr_import_probe",
                        return_value={"status": "inconclusive"},
                    ) as asr,
                ):
                    result = probe_runtime.probe(root, root)
                capabilities = result["capabilities"]
                # Cohere ASR is probed on every install.
                self.assertEqual(asr.call_count, 1)
                self.assertEqual(capabilities["cohere_asr"]["status"], "inconclusive")
                self.assertEqual(result["core_status"], "passed")
                self.assertEqual(capabilities["audio_transcription"]["status"], "not tested")
                self.assertEqual(capabilities["text_modality"]["status"], "inconclusive")
                # A modality the resolver left out reports its reason.
                self.assertEqual(capabilities["image_modality"]["status"], "unavailable")
                self.assertIn("torchvision", capabilities["image_modality"]["reason"])
                self.assertEqual(result["status"], "partial")
                probed = [call.args[0] for call in imports.call_args_list]
                if extras:
                    self.assertIn(probe_runtime.ADAPTER_IMPORTS["nunchaku"][0], probed)
                    # The extra's backend imports; the device FP4 checkpoints
                    # need is reported on its own.
                    self.assertEqual(result["adapter_status"], "inconclusive")
                    self.assertEqual(capabilities["svdquant_precision"]["status"], "unavailable")
                else:
                    self.assertNotIn(probe_runtime.ADAPTER_IMPORTS["nunchaku"][0], probed)
                    self.assertEqual(capabilities["svdquant"]["status"], "not selected")
                    self.assertEqual(result["adapter_status"], "not selected")

    def test_only_a_requested_extra_that_does_not_import_refuses_publication(self):
        for extras, nunchaku, asr, fails in (
            (["nunchaku"], "unavailable", "inconclusive", True),
            (["nunchaku"], "inconclusive", "unavailable", False),
            ([], "not selected", "unavailable", False),
        ):
            with (
                tempfile.TemporaryDirectory() as directory,
                patch.object(probe_runtime, "__file__", str(Path(directory) / "sidecar.py")),
                patch.object(
                    probe_runtime,
                    "probe",
                    return_value={
                        "core_status": "passed",
                        "adapter_status": "inconclusive",
                        "environment": {"extras": extras},
                        "capabilities": {
                            "svdquant": {"status": nunchaku},
                            "cohere_asr": {"status": asr},
                        },
                    },
                ),
                patch("builtins.print"),
            ):
                runtime = Path(directory) / "runtime"
                runtime.mkdir()
                if fails:
                    with self.assertRaises(SystemExit):
                        probe_runtime.main(["--runtime", str(runtime)])
                else:
                    probe_runtime.main(["--runtime", str(runtime)])
                # Results belong to the runtime; the shared sidecar stays unwritten.
                self.assertTrue((runtime / "probe-results.json").is_file())
                self.assertEqual(sorted(Path(directory).iterdir()), [runtime])

    def test_device_failure_is_scoped(self):
        fake_torch = SimpleNamespace(
            version=SimpleNamespace(cuda="13.0", hip=None),
            cuda=SimpleNamespace(
                is_available=lambda: True,
                device_count=lambda: 1,
                get_device_name=lambda _: "GPU",
                get_device_capability=lambda _: (12, 0),
            ),
            ones=lambda *_args, **_kwargs: (_ for _ in ()).throw(RuntimeError("allocation failed")),
        )
        hardware, capability = probe_runtime.device_probe(fake_torch)
        self.assertEqual(capability["status"], "failed")
        self.assertIn("allocation failed", hardware["error"])

    def test_a_component_reports_its_own_reason_without_its_modality(self):
        left_out = probe_runtime.component_probe(
            "av", "av", {"av": "No compatible binary wheel for av"}, None
        )
        self.assertEqual(left_out["status"], "unavailable")
        self.assertIn("No compatible binary wheel for av", left_out["reason"])
        with_modality = probe_runtime.component_probe("sdnq", "sdnq", {}, "image left out")
        self.assertEqual(with_modality["reason"], "image left out")
        with patch.object(probe_runtime.importlib, "import_module", return_value=object()):
            present = probe_runtime.component_probe("sdnq", "sdnq", {}, None)
        self.assertEqual(present["status"], "inconclusive")
        # The names and modalities resolve_runtime.COMPONENTS gives them; that
        # script needs pip, which an installed runtime does not have.
        self.assertEqual(
            {name: owner for name, (_, _, owner) in probe_runtime.COMPONENT_CAPABILITIES.items()},
            {"sdnq": "image", "av": "image", "torchaudio": "audio", "mistral-common": "audio"},
        )
        self.assertIn("compressed_tensors", probe_runtime.TEXT_IMPORTS)

    def test_mps_is_a_runtime_capability_with_a_reason(self):
        absent = SimpleNamespace()
        self.assertEqual(probe_runtime.mps_probe(absent)["status"], "unavailable")
        self.assertTrue(probe_runtime.mps_probe(absent)["reason"])

        class Product:
            def __matmul__(self, _other):
                return self

            def cpu(self):
                return self

            def tolist(self):
                return [[2.0, 2.0], [2.0, 2.0]]

        devices = []

        def ones(*_args, device=None):
            devices.append(device)
            return Product()

        available = SimpleNamespace(
            backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda: True)),
            ones=ones,
        )
        self.assertEqual(probe_runtime.mps_probe(available)["status"], "passed")
        self.assertEqual(devices, ["mps"])
        failing = SimpleNamespace(
            backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda: True)),
            ones=lambda *_args, **_kwargs: (_ for _ in ()).throw(RuntimeError("no Metal")),
        )
        result = probe_runtime.mps_probe(failing)
        self.assertEqual(result["status"], "failed")
        self.assertIn("no Metal", result["error"])

    def test_runtime_hashes_track_files_and_skip_venv_and_symlinks(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "serve.py").write_bytes(b"first")
            (root / "loaders").mkdir()
            (root / "loaders" / "module.py").write_bytes(b"second")
            (root / "nested").mkdir()
            (root / "nested" / "not_shipped.py").write_bytes(b"other")
            (root / "venv").mkdir()
            (root / "venv" / "ignored.py").write_bytes(b"ignored")
            (root / "venv" / "lib").mkdir()
            (root / "venv" / "lib" / "package.py").write_bytes(b"package")
            try:
                (root / "linked.py").symlink_to(root / "serve.py")
            except OSError as error:
                # Windows hosted runners may lack symlink privilege; keep the
                # file-hash assertions useful without weakening link coverage
                # on systems that can create the fixture.
                if getattr(error, "winerror", None) != 1314:
                    raise
            hashes = probe_runtime.runtime_file_hashes(root)
        self.assertEqual(
            hashes,
            {
                "loaders/module.py": hashlib.sha256(b"second").hexdigest(),
                "serve.py": hashlib.sha256(b"first").hexdigest(),
            },
        )

    def test_driver_query_is_bounded_and_normalized(self):
        with patch.object(
            probe_runtime.subprocess,
            "run",
            return_value=SimpleNamespace(returncode=0, stdout="580.82.07\n580.82.07\n"),
        ) as run:
            self.assertEqual(probe_runtime.driver_versions(), ["580.82.07"])
        self.assertEqual(run.call_args.kwargs["timeout"], 5)

    def test_all_distribution_versions_include_packages_outside_lock(self):
        distributions = [
            SimpleNamespace(metadata={"Name": "Extra_Package"}, version="1.2.3"),
            SimpleNamespace(metadata={"Name": "torch"}, version="2.10.0+cpu"),
        ]
        with patch.object(
            probe_runtime.importlib.metadata,
            "distributions",
            return_value=distributions,
        ):
            self.assertEqual(
                probe_runtime.all_distribution_versions(),
                {"extra-package": "1.2.3", "torch": "2.10.0+cpu"},
            )
