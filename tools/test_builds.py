"""Tests for builds.py, with small programs in place of an emulator's. `python3 -m unittest discover -s tools`"""

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import builds

# Eight bytes for each part of three frames. In `changed` builds, the sound of frame 1 is another.
PROGRAM = """#!{python}
import json, sys
command, game, *args = sys.argv[1:]
if game.endswith("refused.nes") and {refuses}:
    sys.exit(3)
if command == "reload":
    sys.exit({broken})
if command == "run":
    us = {us}
    ram = "0000000000000002" if {changed} else "0000000000000001"
    print(json.dumps({{"frames": 3, "us": us, "ram": ram}}))
    sys.exit(0)
if command in ("verify", "core"):
    size = 4 if command == "verify" else 1
    frames = [[bytes([frame + part]) * 8 for part in range(size)] for frame in range(3)]
    if {changed} and command == "verify":
        frames[1][2] = b"x" * 8
    open(args[args.index("--out") + 1], "wb").write(b"".join(b"".join(frame) for frame in frames))
"""


class Builds(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.cases = self.folder / "cases.json"
        (self.folder / "games").mkdir()
        for name in ("a", "b", "refused"):
            (self.folder / "games" / f"{name}.nes").touch()
        # Never opened: it is no game.
        (self.folder / "games" / "[BIOS] Console (World).nes").touch()

    def build(self, name, changed=False, refuses=True, broken=0, us=100.0):
        path = self.folder / name
        text = PROGRAM.format(
            python=sys.executable, changed=changed, refuses=refuses, broken=broken, us=us
        )
        path.write_text(text, encoding="utf-8")
        path.chmod(0o755)
        return str(path)

    def run_it(self, *arguments):
        with contextlib.redirect_stdout(io.StringIO()):
            return builds.main([str(argument) for argument in arguments])

    def compare(self, old, new, *more):
        self.run_it("cases", self.cases, "--games", self.folder / "games", "--end", ".nes")
        out = self.folder / "out.jsonl"
        status = self.run_it("compare", old, new, self.cases, "--out", out, "--headless", *more)
        lines = out.read_text(encoding="utf-8").splitlines()
        return status, {line["name"]: line for line in map(json.loads, lines)}

    def test_a_list_of_games_has_their_arguments(self):
        args = ["cases", self.cases, "--games", self.folder / "games", "--end", ".nes"]
        self.assertEqual(self.run_it(*args, "--every", 2, "--", "--random", 60), 0)
        cases = json.loads(self.cases.read_text(encoding="utf-8"))
        self.assertEqual([case["name"] for case in cases], ["a", "refused"])
        self.assertEqual(cases[0]["args"][1:], ["--random", "60"])

    def test_the_same_build_agrees_with_itself(self):
        status, results = self.compare(self.build("old"), self.build("new"))
        kinds = {name: result["result"] for name, result in results.items()}
        self.assertEqual((status, kinds), (0, {"a": "same", "b": "same", "refused": "refused"}))

    def test_the_first_frame_that_differs_is_found_with_its_part(self):
        status, results = self.compare(self.build("old"), self.build("new", changed=True))
        found = {key: results["a"][key] for key in ("result", "frame", "parts", "frames", "of")}
        wanted = {"result": "differs", "frame": 1, "parts": ["sound"], "frames": 1, "of": 3}
        self.assertEqual((status, found), (1, wanted))

    def test_a_part_that_is_skipped_is_not_compared(self):
        status, results = self.compare(self.build("old"), self.build("new", changed=True), "--skip", "sound")
        self.assertEqual((status, results["a"]["result"]), (0, "same"))

    def test_a_game_that_only_the_new_build_runs_is_new_and_one_it_lost_is_wrong(self):
        status, results = self.compare(self.build("old"), self.build("new", refuses=False))
        self.assertEqual((status, results["refused"]["result"]), (0, "new"))
        status, results = self.compare(self.build("old", refuses=False), self.build("new"))
        self.assertEqual((status, results["refused"]["result"]), (1, "failed"))

    def test_states_that_do_not_go_on_the_same_are_wrong(self):
        self.compare(self.build("old"), self.build("new"))
        self.assertEqual(self.run_it("reload", self.folder / "new", self.cases), 0)
        broken = self.build("broken", broken=1)
        self.assertEqual(self.run_it("reload", broken, self.cases), 1)

    def test_no_games_is_not_a_result(self):
        self.cases.write_text("[]", encoding="utf-8")
        out, build = self.folder / "out.jsonl", self.build("old")
        self.assertEqual(self.run_it("compare", build, build, self.cases, "--out", out), 1)
        self.assertEqual(self.run_it("sweep", build, build, self.cases, "--out", out), 1)

    def test_cases_accepts_multiple_folders(self):
        more = self.folder / "more"
        more.mkdir()
        (more / "c.nes").touch()
        args = ["cases", self.cases, "--games", self.folder / "games", more, "--end", ".nes"]
        self.assertEqual(self.run_it(*args), 0)
        cases = json.loads(self.cases.read_text(encoding="utf-8"))
        self.assertEqual([case["name"] for case in cases], ["a", "b", "refused", "c"])

    def test_cases_count_picks_evenly_stratified_sample(self):
        strat = self.folder / "strat"
        strat.mkdir()
        for idx in range(10):
            (strat / f"g{idx:02}.nes").touch()
        args = ["cases", self.cases, "--games", strat, "--end", ".nes", "--count", 4]
        self.assertEqual(self.run_it(*args), 0)
        names = [case["name"] for case in json.loads(self.cases.read_text(encoding="utf-8"))]
        self.assertEqual(len(names), 4)
        self.assertEqual((names[0], names[-1]), ("g00", "g09"))

    def test_sweep_records_ratios_and_catches_ram_differences(self):
        self.run_it("cases", self.cases, "--games", self.folder / "games", "--end", ".nes")
        out = self.folder / "sweep.jsonl"
        old = self.build("old", us=100.0)
        new = self.build("new", us=80.0)
        status = self.run_it("sweep", old, new, self.cases, "--out", out, "--jobs", 2, "--top", 2)
        rows = {row["name"]: row for row in map(json.loads, out.read_text(encoding="utf-8").splitlines())}
        self.assertEqual(status, 0)
        self.assertEqual(rows["refused"]["result"], "refused")
        self.assertEqual(rows["a"]["result"], "same")
        self.assertAlmostEqual(rows["a"]["ratio"], 0.8)

        bad = self.build("bad", changed=True, us=90.0)
        status = self.run_it("sweep", old, bad, self.cases, "--out", out, "--jobs", 2)
        rows = {row["name"]: row for row in map(json.loads, out.read_text(encoding="utf-8").splitlines())}
        self.assertEqual(status, 1)
        self.assertEqual(rows["a"]["result"], "differs")

        added = self.build("added", refuses=False, us=100.0)
        status = self.run_it("sweep", old, added, self.cases, "--out", out, "--jobs", 2)
        rows = {row["name"]: row for row in map(json.loads, out.read_text(encoding="utf-8").splitlines())}
        self.assertEqual(status, 0)
        self.assertEqual(rows["refused"]["result"], "new")


if __name__ == "__main__":
    unittest.main()
