"""Tests of chipbox.py without MAME."""

import json
import math
import unittest
from pathlib import Path

import chipbox

TESTS = Path(__file__).parent.parent / "crates" / "forge-chipbox" / "tests"


class Schedule(unittest.TestCase):
    def test_tests_follow_each_other_and_later_writes_are_in_their_frame(self):
        test = {
            "host": {"start": 10},
            "all": [[0, 1, 1]],
            "tests": [
                {"name": "a", "frames": 5, "writes": [[0, 2, 2]], "later": [[3, 0, 4, 4]]},
                {"name": "b", "frames": 6, "writes": [[0, 3, 3]]},
            ],
        }
        starts, frames, last = chipbox.schedule(test)
        self.assertEqual((starts, last), ([10, 15], 21))
        self.assertEqual(frames, {10: [[0, 1, 1], [0, 2, 2]], 13: [[0, 4, 4]], 15: [[0, 1, 1], [0, 3, 3]]})


class Bus(unittest.TestCase):
    def test_a_register_is_an_address_or_goes_through_two_ports(self):
        self.assertEqual(chipbox.on_the_bus({"registers": 0x100}, [0, 5, 9]), [0x105, 9])
        self.assertEqual(chipbox.on_the_bus({"ports": [[0, 1], [2, 3]]}, [1, 5, 9]), [2, 5, 3, 9])


class LineUp(unittest.TestCase):
    def test_it_finds_the_delay_and_the_gain(self):
        ours = [round(8_000 * math.sin(i / 9) + 3_000 * math.sin(i / 2.3)) for i in range(4_000)]
        mame = [0] * 137 + [v // 2 for v in ours] + [0] * 100
        lag, gain, apart, _ = chipbox.line_up(mame, ours[:3_000], 100)
        self.assertEqual(lag, 37)
        self.assertAlmostEqual(gain, 0.5, places=3)
        self.assertLess(apart, 1)

    def test_silence_has_nothing_to_line_up(self):
        self.assertIsNone(chipbox.line_up([0] * 500, [0] * 300, 100))


class Files(unittest.TestCase):
    def test_every_test_file_makes_a_script(self):
        files = sorted(TESTS.glob("*.json"))
        self.assertTrue(files)
        for f in files:
            with self.subTest(f.name):
                test = json.loads(f.read_text())
                script = chipbox.lua(test, "/work")
                self.assertIn("emu.register_frame_done", script)
                self.assertEqual(len({t["name"] for t in test["tests"]}), len(test["tests"]))
                self.assertTrue(all(0 <= b < 256 for b in chipbox.sample_memory(test)))


if __name__ == "__main__":
    unittest.main()
