"""A quantized package whose backend is missing is refused with its declared method."""

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_validation_and_app import (  # noqa: E402
    _install_optional_dependency_stubs as _install_dependency_stubs,
)

_install_dependency_stubs()

from loaders import text_encoder_loader as loader  # noqa: E402
from validation import ModelLoadRefusal  # noqa: E402

NVFP4 = {"quant_method": "compressed-tensors", "format": "nvfp4-pack-quantized"}


class QuantizationCheckTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.package = Path(self.tmp.name)
        self.seen = []

    def tearDown(self):
        self.tmp.cleanup()

    def write_config(self, quantization):
        config = {"architectures": ["Qwen3ForCausalLM"]}
        if quantization is not None:
            config["quantization_config"] = quantization
        (self.package / "config.json").write_text(json.dumps(config))

    def from_dict_raising(self, error):
        def from_dict(config):
            self.seen.append(config)
            raise error

        return from_dict

    def test_a_missing_backend_is_refused_naming_the_declared_method(self):
        self.write_config(NVFP4)
        missing = ImportError("compressed-tensors>=0.15.0 is required at /some/resolved/path")
        with self.assertRaises(ModelLoadRefusal) as refused:
            loader.check_quantization(self.package, self.from_dict_raising(missing))
        reason = str(refused.exception)
        self.assertIn("'compressed-tensors' (nvfp4-pack-quantized)", reason)
        # compressed-tensors is carried by every install now: only an older
        # runtime lacks it, and reinstalling adds it.
        self.assertIn("install this Torch version again", reason)
        # The library's own text, which can carry paths, stays out of the reason.
        self.assertNotIn("/some/resolved/path", reason)
        self.assertEqual(self.seen, [NVFP4])

    def test_a_backend_installs_do_not_carry_is_refused_as_missing(self):
        self.write_config({"quant_method": "bitsandbytes"})
        with self.assertRaises(ModelLoadRefusal) as refused:
            loader.check_quantization(
                self.package, self.from_dict_raising(ImportError("bitsandbytes missing"))
            )
        self.assertIn("does not include the package", str(refused.exception))

    def test_an_unknown_method_is_refused_as_unsupported(self):
        self.write_config({"quant_method": "future-quant"})
        with self.assertRaises(ModelLoadRefusal) as refused:
            loader.check_quantization(self.package, self.from_dict_raising(ValueError("unknown")))
        self.assertIn("'future-quant'", str(refused.exception))
        self.assertIn("does not support", str(refused.exception))

    def test_unquantized_and_supported_packages_load_unchanged(self):
        self.write_config(None)
        loader.check_quantization(self.package, self.from_dict_raising(AssertionError()))
        self.assertEqual(self.seen, [])

        self.write_config(NVFP4)
        loader.check_quantization(self.package, lambda config: self.seen.append(config))
        self.assertEqual(self.seen, [NVFP4])


if __name__ == "__main__":
    unittest.main()
