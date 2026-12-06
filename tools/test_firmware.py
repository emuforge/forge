"""Tests for firmware.py, with a small program in place of an emulator's. `python3 -m unittest discover -s tools`"""

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import firmware

# A report as forge-firmware writes it. Game "a" changes play at $1FFD; "b" only in registers.
PROGRAM = """#!{python}
import json, sys
game = sys.argv[2]
assert sys.argv[1] == "compare" and "--firmware" in sys.argv
changed = game.endswith("a.rom") and {changed}
entry = {{"entry": "1FFD", "calls": 10, "same": 0 if changed else 10, "visible": 4 if changed else 0,
          "harmless": 0, "diverged": 1 if changed else 0, "cycles": 9, "ours": 9, "kinds": {{}}}}
print("calls 10")
print(json.dumps({{"firmware": {{"calls": 10, "same": 0, "first_call": 1, "entries": [entry]}}}}))
"""


class Firmware(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.cases = self.folder / "cases.json"
        cases = [{"name": name, "args": [str(self.folder / f"{name}.rom")]} for name in ("a", "b")]
        self.cases.write_text(json.dumps(cases), encoding="utf-8")
        (self.folder / "dump").write_bytes(b"")

    def build(self, changed):
        path = self.folder / f"build-{changed}"
        path.write_text(PROGRAM.format(python=sys.executable, changed=changed), encoding="utf-8")
        path.chmod(0o755)
        return str(path)

    def run_it(self, *arguments):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            status = firmware.main([str(argument) for argument in arguments])
        return status, out.getvalue()

    def test_routines_that_change_play_come_first_with_what_was_before(self):
        before, after = self.folder / "before", self.folder / "after"
        self.assertEqual(self.run_it("run", self.build(True), self.cases, before, "--firmware", self.folder / "dump")[0], 0)
        self.assertEqual(self.run_it("run", self.build(False), self.cases, after, "--firmware", self.folder / "dump")[0], 0)
        status, text = self.run_it("rank", before)
        self.assertEqual(status, 0)
        row = text.splitlines()[1].split()
        self.assertEqual(row[:2] + row[4:6], ["1FFD", "2", "4", "1"])
        _, text = self.run_it("rank", after, "--before", before)
        self.assertTrue(text.splitlines()[1].endswith("4, 1"), text)

    def test_reports_are_never_written_into_a_repository(self):
        (self.folder / ".git").mkdir()
        status, _ = self.run_it("run", self.build(True), self.cases, self.folder / "out", "--firmware", self.folder / "dump")
        self.assertEqual(status, 1)
        self.assertFalse((self.folder / "out").exists())


if __name__ == "__main__":
    unittest.main()
