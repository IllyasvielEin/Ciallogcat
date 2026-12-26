"""Deterministic stream and keyboard tests, without launching the native GUI."""
import ast
import contextlib
import ctypes
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import scenario_adb as adb


class StreamTests(unittest.TestCase):
    def test_disconnect_between_polls_ends_the_current_stream(self):
        for disconnect, recovery in (("offline", "online"), ("stop", "recover")):
            with (self.subTest(disconnect=disconnect), tempfile.TemporaryDirectory() as tmp,
                  patch.object(adb, "LAB", Path(tmp)), patch.object(adb, "write_all") as write,
                  contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO())):
                adb.control("init")
                writes_before = None

                def between_polls(_):
                    nonlocal writes_before
                    if writes_before is not None:
                        self.fail(f"stream continued polling after {disconnect} then {recovery}")
                    writes_before = write.call_count
                    adb.control(disconnect)
                    adb.control(recovery)

                with patch.object(adb.time, "sleep", between_polls):
                    self.assertEqual(adb.stream(), 17)
                self.assertEqual(writes_before, write.call_count)


class KeyboardTests(unittest.TestCase):
    def test_printable_ascii_produces_the_requested_us_key(self):
        # Importing the script would start Xvfb and the app. Execute the actual
        # text encoder in isolation, capturing its calls at the stroke boundary.
        path = Path(__file__).with_name("native_session.py")
        tree = ast.parse(path.read_text(encoding="utf-8"))
        encoder = next(node for node in ast.walk(tree)
                       if isinstance(node, ast.FunctionDef) and node.name == "text")
        strokes = []
        namespace = {"stroke": lambda key, mods=(): strokes.append((key, mods))}
        exec(compile(ast.Module([encoder], []), str(path), "exec"), namespace)
        printable = "".join(map(chr, range(32, 127)))
        namespace["text"](printable)
        self.assertEqual(len(strokes), len(printable))

        # XStringToKeysym needs symbolic names for punctuation. A shifted
        # keysym still resolves to the same physical key on a US keyboard.
        keysym = ctypes.CDLL("libX11.so.6").XStringToKeysym
        keysym.argtypes = [ctypes.c_char_p]
        keysym.restype = ctypes.c_ulong
        plain = "`1234567890-=[]\\;',./abcdefghijklmnopqrstuvwxyz "
        shifted = '~!@#$%^&*()_+{}|:"<>?ABCDEFGHIJKLMNOPQRSTUVWXYZ '
        wrong = []
        for char, (name, mods) in zip(printable, strokes):
            symbol = chr(keysym(name.encode("ascii")))
            layout = plain if symbol in plain else shifted
            output = shifted if "Shift_L" in mods else plain
            if symbol not in layout or output[layout.index(symbol)] != char:
                wrong.append(char)
        self.assertEqual("".join(wrong), "", "untypable printable ASCII")


if __name__ == "__main__":
    unittest.main()
