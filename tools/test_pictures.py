"""Tests for pictures.py, with a small program in place of an emulator's. `python3 -m unittest discover -s tools`"""

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import pictures

# A picture of 4 by 2 dots. "moves" always changes, "stuck" is plain from frame 30 on, "title" is the same
# from there on, and "black" is always plain. In `late` builds, "moves" is a frame late.
PROGRAM = """#!{python}
import sys
command, game, *args = sys.argv[1:]
assert command == "shot"
name = game.split("/")[-1]
if name == "refused":
    sys.exit(3)
if name == "fails":
    sys.exit("it went wrong")
out = args[args.index("--out") + 1]
for frame in map(int, args[args.index("--at") + 1].split(",")):
    dots = [[0, 0, 0] for _ in range(8)]
    if name == "moves":
        dots[0] = [frame - {late}, 1, 2]
    elif name == "stuck" and frame < 30 or name == "title":
        dots[3] = [min(frame, 30), 200, 10]
    data = b"P6 4 2 255\\n" + bytes(value for dot in dots for value in dot)
    if name == "half":
        data = data[:-1]
    open(f"{{out}}-{{frame:06}}.ppm", "wb").write(data)
"""


class Pictures(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)

    def build(self, late=0):
        path = self.folder / f"build{late}"
        path.write_text(PROGRAM.format(python=sys.executable, late=late), encoding="utf-8")
        path.chmod(0o755)
        return str(path)

    def call(self, *arguments):
        said = io.StringIO()
        with contextlib.redirect_stdout(said):
            result = pictures.main([str(argument) for argument in arguments])
        return result, said.getvalue()

    def run_games(self, names, out, late=0):
        cases = self.folder / "cases.json"
        cases.write_text(json.dumps([{"name": name, "args": [f"/games/{name}", "--idle", "100"]} for name in names]))
        out = self.folder / out
        return out, *self.call("run", self.build(late), cases, out, "--frames", 91, "--every", 10, "--jobs", 2)

    def test_it_says_where_to_look(self):
        names = ["moves", "stuck", "title", "black", "refused"]
        out, well, said = self.run_games(names, "out")
        self.assertTrue(well)
        self.assertIn("5 cases, 1 refused\n", said)
        self.assertIn("only plain pictures: 1\n  black\nplain at the end: 1\n  stuck\n", said)
        self.assertIn("the same at the end: 1\n  title\n", said)
        self.assertNotIn("  moves", said)
        found = pictures.load(out)
        self.assertEqual(found["moves"]["frames"], list(range(10, 91, 10)))
        self.assertEqual(found["stuck"]["plain"], list(range(30, 91, 10)))
        self.assertEqual(pictures.same_at_end(found["title"]), 7)
        # Only small pictures and the results are left
        self.assertEqual(len(list(out.iterdir())), 4 * 9 + 1)

    def test_a_game_that_does_not_end_well_is_no_success(self):
        for name in ("fails", "half"):
            _, well, said = self.run_games([name, "moves"], name + "-out")
            self.assertFalse(well)
            self.assertIn(f"did not end well: 1\n  {name}\n", said)

    def test_only_games_that_differ_are_named(self):
        old, *_ = self.run_games(["moves", "title"], "old")
        same, *_ = self.run_games(["moves", "title"], "same")
        new, *_ = self.run_games(["moves", "title"], "new", late=1)
        self.assertEqual(self.call("compare", old, same), (True, "2 of 2 are the same\n"))
        well, said = self.call("compare", old, new)
        self.assertFalse(well)
        self.assertEqual(
            said,
            "moves: 9 differ, the first after frame 10, plain 0 -> 0, status 0 -> 0\n1 of 2 are the same\n",
        )

    def test_other_games_are_not_compared(self):
        old, *_ = self.run_games(["moves"], "old")
        new, *_ = self.run_games(["title"], "new")
        with self.assertRaises(SystemExit):
            self.call("compare", old, new)

    def test_what_differs_is_on_the_sheet_under_what_it_was(self):
        old, *_ = self.run_games(["title", "moves"], "old")
        new, *_ = self.run_games(["title", "moves"], "new", late=1)
        sheet = self.folder / "sheet.png"
        _, said = self.call("sheet", old, sheet, "--new", new)
        self.assertEqual(said, f"moves: frames 10, 20, 30, 40, 50, 60, 70, 90\n  row 1: {old}\n  row 2: {new}\n")
        _, said = self.call("sheet", old, sheet, "title", "--frames", "10,20")
        self.assertEqual(said, f"title: frames 10, 20\n  row 1: {old}\n")
        data = sheet.read_bytes()
        size = (int.from_bytes(data[16:20], "big"), int.from_bytes(data[20:24], "big"))
        self.assertEqual(size, (2 * pictures.WIDTH, pictures.HEIGHT + 4))
        with self.assertRaises(SystemExit):
            self.call("sheet", old, sheet, "not there")

    def test_a_small_picture_is_read_as_it_was_written(self):
        dots = bytes(range(256)) * 3 * 10
        width, height, read = pictures.read_ppm(b"P6 64 40 255\n" + dots)
        self.assertEqual((width, height, read), (64, 40, dots))
        rows = pictures.small(width, height, dots)
        path = self.folder / "small.png"
        pictures.write_png(path, rows)
        self.assertEqual(pictures.read_png(path), rows)
        # The first dot of the last row, from the last row of the picture
        self.assertEqual(rows[-1][:3], dots[39 * 64 * 3 :][:3])

    def test_what_is_no_picture_is_refused(self):
        for data in (b"", b"P6", b"P5 1 1 255\n\0\0\0", b"P6 1 1 255\n\0\0", b"P6 0 0 255\n"):
            with self.assertRaises(ValueError):
                pictures.read_ppm(data)


if __name__ == "__main__":
    unittest.main()
