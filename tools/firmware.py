#!/usr/bin/env python3
"""Runs an emulator's comparison of a console's own program with ours (forge-firmware) over many games,
and ranks the routines by how many games ours changes. It knows no console.

    tools/firmware.py run BUILD CASES OUT --firmware DUMP [--jobs N] [-- ARGS...]
    tools/firmware.py rank OUT [--before OLD] [--top N]

CASES is a list as `builds.py cases` makes it. A build is the emulator's developer program, built with
its `firmware` feature, and is started as

    BUILD compare GAME ARGS... --firmware DUMP

It prints forge-firmware's report, whose last line is JSON. DUMP is a dump of the developer's own
console, and is only read. OUT gets one report for each game. Reports name games and say what the
original does, so OUT has to be outside of every repository: `run` refuses one inside a git
repository. Games are only read.

`rank` sums the reports by address: how many games call it, how many of their calls are the same, in
how many games a call differed in more than registers, and in how many what ours leaves changed how
the game went on (followed). Those come first. With --before, the same from an earlier OUT is beside
it, to see what a change did.
"""

import argparse
import json
import os
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def in_repository(path):
    """Whether a folder is inside a git repository's work tree."""
    path = path.resolve()
    for folder in [path, *path.parents]:
        if (folder / ".git").exists():
            return True
    return False


def run(options, extra):
    """Writes a report for each case. True when each build ran."""
    if in_repository(options.out):
        print(f"{options.out} is inside a git repository: reports name games, keep them outside", file=sys.stderr)
        return False
    options.out.mkdir(parents=True, exist_ok=True)
    cases = json.loads(options.cases.read_text(encoding="utf-8"))

    def one(case):
        line = ["nice", "-n", "19", options.build, "compare", *case["args"], *extra]
        line += ["--firmware", str(options.firmware)]
        result = subprocess.run(line, capture_output=True, text=True, check=False)
        (options.out / f"{case['name']}.txt").write_text(result.stdout, encoding="utf-8")
        return case["name"], result.returncode, result.stderr.strip()[-300:]

    failed = 0
    with ThreadPoolExecutor(options.jobs) as pool:
        for name, status, said in pool.map(one, cases):
            if status not in (0, 3):
                failed += 1
                print(f"{name}: status {status}: {said}", file=sys.stderr)
    print(f"{len(cases)} games, {failed} failed")
    return failed == 0


def summary(text):
    """The JSON line at the end of a report, or None."""
    for line in reversed(text.splitlines()):
        if line.startswith('{"firmware"'):
            return json.loads(line)["firmware"]
    return None


def totals(out):
    """For each address: games, calls, same, games with visible differences, followed games."""
    found = {}
    for report in sorted(out.glob("*.txt")):
        firmware = summary(report.read_text(encoding="utf-8"))
        if firmware is None:
            continue
        for entry in firmware["entries"]:
            t = found.setdefault(entry["entry"], {"games": 0, "calls": 0, "same": 0, "visible": 0, "effect": 0, "diverged": 0, "harmless": 0})
            t["games"] += 1
            t["calls"] += entry["calls"]
            t["same"] += entry["same"]
            t["effect"] += entry["visible"]
            t["visible"] += entry["visible"] > 0
            t["diverged"] += entry["diverged"] > 0
            t["harmless"] += entry["diverged"] == 0 and entry["harmless"] > 0
    return found


def rank(options):
    """Prints the addresses, those that change the most games first."""
    now = totals(options.out)
    before = totals(options.before) if options.before else {}
    head = f"{'entry':>8} {'games':>5} {'calls':>9} {'same%':>6} {'with an effect':>14} {'changes play':>12} {'only harmless':>13}"
    print(head + ("  before: with an effect, changes play" if before else ""))
    order = sorted(now.items(), key=lambda item: (-item[1]["diverged"], -item[1]["games"], item[0]))
    for address, t in order[: options.top]:
        same = 100 * t["same"] / max(1, t["calls"])
        line = f"{address:>8} {t['games']:5} {t['calls']:9} {same:6.1f} {t['effect']:14} {t['diverged']:12} {t['harmless']:13}"
        if before:
            b = before.get(address, {"effect": 0, "diverged": 0})
            line += f"  {b['effect']}, {b['diverged']}"
        print(line)
    return bool(now)


def main(arguments):
    """Runs a command. Its status is 0 only when nothing is wrong."""
    arguments, extra = (
        (arguments[: arguments.index("--")], arguments[arguments.index("--") + 1 :])
        if "--" in arguments
        else (arguments, [])
    )
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    start = commands.add_parser("run")
    start.add_argument("build")
    start.add_argument("cases", type=Path)
    start.add_argument("out", type=Path)
    start.add_argument("--firmware", type=Path, required=True)
    start.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2) // 2))
    order = commands.add_parser("rank")
    order.add_argument("out", type=Path)
    order.add_argument("--before", type=Path)
    order.add_argument("--top", type=int, default=60)
    options = parser.parse_args(arguments)
    if options.command == "run":
        return 0 if run(options, extra) else 1
    return 0 if rank(options) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
