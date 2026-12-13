"""Unit tests for tools/live_profile.py."""

import tempfile
import unittest
from pathlib import Path
from unittest import mock

import live_profile


SAMPLE_PROC_STAT = (
    "12345 (hle.render (vk)) S 1 12345 12345 0 -1 4194304 10 0 0 0 150 25 0 0 20 0 8 0 1000 0 0"
)

SAMPLE_PERF_COMM = """# To display the perf.data header info, please use --header/--header-only options.
#
# Total Lost Samples: 0
#
# Samples: 2K of event 'cycles:P'
# Event count (approx.): 1234567890
#
# Overhead       Samples  Command
# ........  ............  ...............
#
    42.50%           850  guest-cpu
    24.00%           480  hle-pb
    18.50%           370  hle.render
    15.00%           300  apu.frame
"""

SAMPLE_PERF_SYMS = """#
# Overhead       Samples  Command    Shared Object  Symbol
# ........  ............  .........  .............  ...............................
#
    31.20%           150  hle-pb     xbemu-lab      [.] xb_gpu::pb::pusher::drain
    12.40%            60  hle-pb     xbemu-lab      [.] xb_gpu::tex::unswizzle_2d
"""

SAMPLE_CORE_LOG = """[    5.012] DEBUG core: per s: 30.0 flips, 30.0 presents, 698 traps, 2064 cpu exits, 2209 mmio, 33 page faults (3 first writes, 30 stale, 0 the title's), 48011 audio frames, 5 APU interrupt acks, 0 mailbox waits, 61 USB register reads | holds 0 (0.0 ms) | guest CPU thread 80.0% of a host core | irq pending 0000, guest time 5.0 s
[   10.014] DEBUG core: per s: 60.0 flips, 60.0 presents, 702 traps, 2000 cpu exits, 2201 mmio, 27 page faults (1 first writes, 26 stale, 0 the title's), 48000 audio frames, 4 APU interrupt acks, 0 mailbox waits, 59 USB register reads | holds 2 (1.5 ms) | guest CPU thread 60.0% of a host core | irq pending 0000, guest time 10.0 s
"""


class TestLiveProfile(unittest.TestCase):
    def test_parse_proc_stat_handles_spaces_and_parens(self):
        comm, utime, stime = live_profile.parse_proc_stat_line(SAMPLE_PROC_STAT)
        self.assertEqual(comm, "hle.render (vk)")
        self.assertEqual(utime, 150)
        self.assertEqual(stime, 25)

    def test_diff_proc_threads_aggregates_and_computes_pct(self):
        before = {
            1: ("guest-cpu", 100),
            2: ("pipe-worker", 10),
            3: ("pipe-worker", 20),
        }
        after = {
            1: ("guest-cpu", 300),      # +200 ticks = 2.0s over 4s = 50%
            2: ("pipe-worker", 60),     # +50 ticks
            3: ("pipe-worker", 70),     # +50 ticks -> combined 100 ticks = 1.0s = 25%
            4: ("hle.render", 40),      # new thread: +40 ticks = 0.4s = 10%
        }
        diff = live_profile.diff_proc_threads(before, after, elapsed_s=4.0, clk_tck=100)
        self.assertEqual(diff["total_cpu_pct"], 85.0)
        by_name = {t["comm"]: t["cpu_pct"] for t in diff["threads"]}
        self.assertEqual(by_name["guest-cpu"], 50.0)
        self.assertEqual(by_name["pipe-worker"], 25.0)
        self.assertEqual(by_name["hle.render"], 10.0)

    def test_check_perf_available_reports_paranoid_level(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "perf_event_paranoid"
            p.write_text("4\n", encoding="ascii")
            with mock.patch("shutil.which", return_value="/usr/bin/perf"):
                ok, why = live_profile.check_perf_available(paranoid_path=p)
            self.assertFalse(ok)
            self.assertIn("perf_event_paranoid is 4", why)

            p.write_text("1\n", encoding="ascii")
            with mock.patch("shutil.which", return_value="/usr/bin/perf"):
                ok, _ = live_profile.check_perf_available(paranoid_path=p)
            self.assertTrue(ok)

    def test_parse_perf_comm_and_symbols(self):
        comm = live_profile.parse_perf_comm_report(SAMPLE_PERF_COMM)
        self.assertEqual(comm["samples"], 2000)
        self.assertEqual(comm["event_count"], 1234567890)
        self.assertEqual(comm["threads"][0]["comm"], "guest-cpu")
        self.assertEqual(comm["threads"][0]["samples"], 850)

        syms = live_profile.parse_perf_symbol_report(SAMPLE_PERF_SYMS, limit=5)
        self.assertEqual(len(syms), 2)
        self.assertEqual(syms[0]["symbol"], "xb_gpu::pb::pusher::drain")
        self.assertEqual(syms[1]["pct"], 12.4)

    def test_parse_core_stats_lines(self):
        parsed = live_profile.parse_core_stats_lines(SAMPLE_CORE_LOG)
        self.assertEqual(parsed["count"], 2)
        self.assertEqual(parsed["mean"]["flips"], 45.0)
        self.assertEqual(parsed["mean"]["traps"], 700.0)
        self.assertEqual(parsed["mean"]["guest_cpu_pct"], 70.0)
        self.assertEqual(parsed["mean"]["holds"], 1.0)

    def test_compare_ab_computes_medians_and_deltas(self):
        old_runs = [
            {"proc": {"total_cpu_pct": 100.0, "threads": [{"comm": "guest-cpu", "cpu_pct": 80.0}]}},
            {"proc": {"total_cpu_pct": 120.0, "threads": [{"comm": "guest-cpu", "cpu_pct": 84.0}]}},
            {"proc": {"total_cpu_pct": 110.0, "threads": [{"comm": "guest-cpu", "cpu_pct": 82.0}]}},
        ]
        new_runs = [
            {"proc": {"total_cpu_pct": 88.0, "threads": [{"comm": "guest-cpu", "cpu_pct": 61.5}]}},
            {"proc": {"total_cpu_pct": 88.0, "threads": [{"comm": "guest-cpu", "cpu_pct": 61.5}]}},
        ]
        comp = live_profile.compare_ab(old_runs, new_runs)
        by_metric = {row["metric"]: row for row in comp["metrics"]}
        self.assertEqual(by_metric["total_cpu_pct"]["old"], 110.0)
        self.assertEqual(by_metric["total_cpu_pct"]["new"], 88.0)
        self.assertEqual(by_metric["total_cpu_pct"]["delta_pct"], -20.0)
        self.assertEqual(by_metric["thread:guest-cpu"]["delta_pct"], -25.0)
        table = live_profile.format_ab_table(comp)
        self.assertIn("total_cpu_pct", table)
        self.assertIn("-20.00%", table)


if __name__ == "__main__":
    unittest.main()
