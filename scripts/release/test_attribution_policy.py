"""The attribution generator refuses dependencies the release cannot ship."""

import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "generate_notices", Path(__file__).with_name("generate-notices.py")
)
notices = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notices)

ALLOWED = frozenset({"MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "Unicode-3.0"})


def record(license_declared, scope="Rust normal/build dependency", texts=True):
    return {
        "name": "example",
        "version": "1.0.0",
        "license_declared": license_declared,
        "scope": scope,
        "texts": [{"path": "LICENSE", "sha256": "0" * 64}] if texts else [],
    }


class LicenseExpressionTests(unittest.TestCase):
    def test_declared_forms_in_the_locked_closure_are_evaluated(self):
        for expression in (
            "MIT",
            "MIT OR Apache-2.0",
            "MIT/Apache-2.0",
            "Apache-2.0 / MIT",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "Apache-2.0 WITH LLVM-exception OR GPL-3.0-only",
            "GPL-3.0-only OR MIT",
        ):
            self.assertTrue(notices.license_satisfied(expression, ALLOWED), expression)

    def test_disallowed_and_unknown_forms_fail(self):
        for expression in (
            None,
            "",
            "GPL-3.0-only",
            "MIT AND GPL-3.0-only",
            "(MIT OR Apache-2.0) AND GPL-3.0-only",
            "GPL-2.0 WITH LLVM-exception",
            "SEE LICENSE IN LICENSE.md",
            "UNLICENSED",
            "(MIT",
            "MIT OR",
            "MIT Apache-2.0",
            "MIT; Apache-2.0",
        ):
            self.assertFalse(notices.license_satisfied(expression, ALLOWED), expression)

    def test_comma_list_requires_every_license(self):
        python = notices.MANAGED_PYTHON_LICENSES
        self.assertTrue(notices.license_satisfied("Python-2.0, CNRI-Python", python))
        self.assertFalse(notices.license_satisfied("Python-2.0, GPL-3.0-only", python))


class PolicyViolationTests(unittest.TestCase):
    def test_every_violation_is_reported_together(self):
        problems = notices.policy_violations(
            [
                record("MIT"),
                record(None),
                record("GPL-3.0-only"),
                record("MIT", texts=False),
            ],
            ["example@1.0.0: LICENSE is empty"],
            ALLOWED,
        )
        self.assertEqual(
            problems,
            [
                "example@1.0.0: no declared license",
                "example@1.0.0: license 'GPL-3.0-only' is not allowed by rust/deny.toml",
                "example@1.0.0: no license text",
                "example@1.0.0: LICENSE is empty",
            ],
        )

    def test_python_licenses_are_accepted_only_for_the_managed_cpython_archive(self):
        cpython = record(
            "Python-2.0, CNRI-Python",
            scope="Managed Python full-archive notice superset for x86_64-unknown-linux-gnu",
        )
        self.assertEqual(notices.policy_violations([cpython], [], ALLOWED), [])
        crate = record("Python-2.0")
        self.assertEqual(len(notices.policy_violations([crate], [], ALLOWED)), 1)

    def test_policy_comes_from_the_cargo_deny_allow_list(self):
        allowed = notices.allowed_licenses(notices.ROOT / notices.LICENSE_POLICY)
        self.assertIn("MIT", allowed)
        self.assertNotIn("GPL-3.0-only", allowed)


if __name__ == "__main__":
    unittest.main()
