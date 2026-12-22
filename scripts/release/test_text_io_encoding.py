"""Every text read and write in the release scripts names UTF-8.

Without it Python uses the platform encoding, so on a Windows runner a UTF-8
file (such as a notice with a ©) is read as Windows-1252 and comes out damaged.
"""

import ast
from pathlib import Path
import unittest

RELEASE = Path(__file__).resolve().parent
SUBPROCESS = {"run", "check_output", "Popen", "call", "check_call"}
# Receivers whose .open() is not a text file: URL openers and archive members.
NOT_FILES = {"http", "HTTP", "archive", "os", "tarfile", "zipfile", "webbrowser"}


def _keyword(call, name):
    return next((k.value for k in call.keywords if k.arg == name), None)


def _constant(node):
    return node.value if isinstance(node, ast.Constant) else ...


def _names_utf8(call):
    return _constant(_keyword(call, "encoding")) == "utf-8"


def _opens_text(call, method):
    mode = _keyword(call, "mode")
    position = 0 if method else 1
    if mode is None and len(call.args) > position:
        mode = call.args[position]
    value = "r" if mode is None else _constant(mode)
    return not (isinstance(value, str) and "b" in value)


def _decodes_output(call):
    for name in ("text", "universal_newlines", "encoding"):
        value = _keyword(call, name)
        if value is not None and _constant(value) not in (None, False):
            return True
    return False


def text_io_without_utf8(source):
    """Line numbers of text-mode I/O calls that do not name encoding="utf-8"."""
    return [call.lineno for call in text_io_calls_without_utf8(ast.parse(source))]


def text_io_calls_without_utf8(tree):
    """The text-mode I/O calls in a parsed module that do not name encoding="utf-8"."""
    found = []
    for call in ast.walk(tree):
        if not isinstance(call, ast.Call):
            continue
        func = call.func
        method = isinstance(func, ast.Attribute)
        name = func.attr if method else getattr(func, "id", None)
        receiver = func.value.id if method and isinstance(func.value, ast.Name) else None
        if name in ("read_text", "write_text") and method:
            textual = True
        elif name == "open" and receiver not in NOT_FILES:
            textual = _opens_text(call, method)
        elif name in SUBPROCESS and (receiver == "subprocess" or name == "check_output"):
            textual = _decodes_output(call)
        else:
            continue
        if textual and not _names_utf8(call):
            found.append(call)
    return found


class TextIoEncodingTests(unittest.TestCase):
    def test_the_guard_tells_text_io_from_binary_io(self):
        flagged = """
path.read_text()
path.write_text(text)
open(name)
open(name, "w")
path.open("x")
subprocess.run(command, text=True)
subprocess.check_output(command, universal_newlines=True)
subprocess.Popen(command, text=True, encoding="cp1252")
"""
        passing = """
path.read_text(encoding="utf-8")
path.read_bytes()
open(name, "rb")
open(name, mode="wb")
path.open("rb")
path.open("x", encoding="utf-8")
subprocess.run(command, capture_output=True)
subprocess.run(command, text=True, encoding="utf-8")
subprocess.check_output(command, encoding="utf-8")
http.open(url, timeout=10)
archive.open(member)
"""
        self.assertEqual(text_io_without_utf8(flagged), list(range(2, 10)))
        self.assertEqual(text_io_without_utf8(passing), [])

    def test_every_release_script_names_utf8(self):
        scripts = sorted(RELEASE.glob("*.py"))
        self.assertTrue(scripts)
        for script in scripts:
            with self.subTest(script=script.name):
                lines = text_io_without_utf8(script.read_text(encoding="utf-8"))
                self.assertEqual(lines, [], f"{script.name} lines {lines}")


if __name__ == "__main__":
    unittest.main()
