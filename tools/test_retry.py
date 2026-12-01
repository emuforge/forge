"""Tests release/retry.sh."""

import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "release" / "retry.sh"


class Retry(unittest.TestCase):
    def run_until(self, works_on):
        """Runs a command that fails with 7 until its given try, and counts its tries."""
        with tempfile.TemporaryDirectory() as folder:
            count = Path(folder) / "count"
            script = f"""set -euo pipefail
            . '{SCRIPT}'
            fetch() {{
              echo x >>'{count}'
              if (($(wc -l <'{count}') >= {works_on})); then echo "got $1"; else return 7; fi
            }}
            retry fetch 'a file'
            echo after"""
            done = subprocess.run(
                ["bash", "-c", script],
                capture_output=True, text=True, env={"PATH": "/usr/bin:/bin", "RETRY_WAIT": "0"},
            )
            return done, len(count.read_text().split())

    def test_what_works_is_run_once(self):
        done, tries = self.run_until(1)
        self.assertEqual((done.returncode, done.stdout, done.stderr, tries), (0, "got a file\nafter\n", "", 1))

    def test_what_fails_at_first_is_run_again_and_says_so(self):
        done, tries = self.run_until(3)
        self.assertEqual((done.returncode, done.stdout, tries), (0, "got a file\nafter\n", 3))
        self.assertIn("fetch failed with 7 (try 2 of 5)", done.stderr)

    def test_what_always_fails_ends_with_its_own_failure(self):
        done, tries = self.run_until(99)
        self.assertEqual((done.returncode, done.stdout, tries), (7, "", 5))


if __name__ == "__main__":
    unittest.main()
