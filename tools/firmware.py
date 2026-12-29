#!/usr/bin/env python3
"""Runs an emulator's comparison of a console's own program with ours (forge-firmware) over many games,
and ranks the routines by how many games ours changes. It knows no console.

    tools/firmware.py run BUILD CASES OUT --firmware DUMP [--jobs N] [--timeout SECONDS] [-- ARGS...]
    tools/firmware.py rank OUT [--before OLD] [--top N] [--kinds]
    tools/firmware.py drill OUT ENTRY [--top N]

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
it, to see what a change did. With --kinds, aggregated failure kinds (such as return, vram, ram,
regs, interrupt) are shown beside each entry.

`drill` lists the top games that called a specific hex ENTRY address (for example `E0DB` or `5F22`),
sorted by diverged calls, visible differences, and total calls, along with per-game failure kinds
and the first diff snippet from each report.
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
        try:
            result = subprocess.run(
                line,
                capture_output=True,
                text=True,
                check=False,
                timeout=options.timeout,
            )
        except subprocess.TimeoutExpired:
            (options.out / f"{case['name']}.txt").write_text(
                f"timeout after {options.timeout}s\n", encoding="utf-8"
            )
            return case["name"], "timeout", f"timed out after {options.timeout}s", False
        (options.out / f"{case['name']}.txt").write_text(result.stdout, encoding="utf-8")
        fw = summary(result.stdout)
        booted = fw is not None and fw.get("calls", 0) > 0
        return case["name"], result.returncode, result.stderr.strip()[-300:], booted

    failed = 0
    timed_out = 0
    booted = 0
    with ThreadPoolExecutor(options.jobs) as pool:
        for name, status, said, did_boot in pool.map(one, cases):
            if did_boot:
                booted += 1
            if status == "timeout":
                timed_out += 1
                print(f"{name}: {said}", file=sys.stderr)
            elif status not in (0, 3):
                failed += 1
                print(f"{name}: status {status}: {said}", file=sys.stderr)
    extra_msg = f", {timed_out} timed out" if timed_out else ""
    print(f"{len(cases)} games ({booted} with calls), {failed} failed{extra_msg}")
    return failed == 0 and timed_out == 0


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
            t = found.setdefault(
                entry["entry"],
                {"games": 0, "calls": 0, "same": 0, "visible": 0, "effect": 0, "diverged": 0, "harmless": 0, "kinds": {}},
            )
            t["games"] += 1
            t["calls"] += entry["calls"]
            t["same"] += entry["same"]
            t["effect"] += entry["visible"]
            t["visible"] += entry["visible"] > 0
            t["diverged"] += entry["diverged"] > 0
            t["harmless"] += entry["diverged"] == 0 and entry["harmless"] > 0
            for kind, count in entry.get("kinds", {}).items():
                t["kinds"][kind] = t["kinds"].get(kind, 0) + count
    return found


def format_kinds(kinds):
    """Formats failure kinds dict compactly, sorted by count descending."""
    return " ".join(f"{k}:{v}" for k, v in sorted(kinds.items(), key=lambda kv: (-kv[1], kv[0])))


def rank(options):
    """Prints the addresses, those that change the most games first."""
    now = totals(options.out)
    before = totals(options.before) if options.before else {}
    head = f"{'entry':>8} {'games':>5} {'calls':>9} {'same%':>6} {'with an effect':>14} {'changes play':>12} {'only harmless':>13}"
    if before:
        head += "  before: with an effect, changes play"
    if options.kinds:
        head += "  kinds"
    print(head)
    order = sorted(now.items(), key=lambda item: (-item[1]["diverged"], -item[1]["games"], item[0]))
    for address, t in order[: options.top]:
        same = 100 * t["same"] / max(1, t["calls"])
        line = f"{address:>8} {t['games']:5} {t['calls']:9} {same:6.1f} {t['effect']:14} {t['diverged']:12} {t['harmless']:13}"
        if before:
            b = before.get(address, {"effect": 0, "diverged": 0})
            line += f"  {b['effect']}, {b['diverged']}"
        if options.kinds and t["kinds"]:
            line += f"  {format_kinds(t['kinds'])}"
        print(line)
    return bool(now)


def first_diff_snippet(text, entry_hex):
    """Extracts the first detail line for `entry_hex` from a forge-firmware report."""
    lines = text.splitlines()
    marker = f"entry {entry_hex} "
    for idx, line in enumerate(lines):
        if line.startswith(marker):
            snippet = []
            for sub in lines[idx + 1 : idx + 6]:
                if sub.startswith(("entry ", '{"firmware"', "calls ")):
                    break
                if sub.strip():
                    snippet.append(sub.strip())
            return " | ".join(snippet)
    return ""


def drill(options):
    """Lists top games calling ENTRY, with failure kinds and first diff snippets."""
    target = options.entry.upper().lstrip("$")
    if target.startswith("0X"):
        target = target[2:]
    rows = []
    for report in sorted(options.out.glob("*.txt")):
        text = report.read_text(encoding="utf-8")
        firmware = summary(text)
        if firmware is None:
            continue
        for entry in firmware["entries"]:
            if entry["entry"].upper() == target:
                rows.append((report.stem, entry, first_diff_snippet(text, entry["entry"])))
                break
    rows.sort(key=lambda item: (-item[1]["diverged"], -item[1]["visible"], -item[1]["calls"], item[0]))
    print(f"entry {target}: {len(rows)} games")
    for name, entry, snippet in rows[: options.top]:
        kinds = format_kinds(entry.get("kinds", {}))
        print(
            f"  {name}: calls={entry['calls']} same={entry['same']} visible={entry['visible']} "
            f"diverged={entry['diverged']} harmless={entry['harmless']}"
            + (f" [{kinds}]" if kinds else "")
        )
        if snippet:
            print(f"    {snippet[:220]}")
    return bool(rows)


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
    start.add_argument("--timeout", type=int, default=None)
    order = commands.add_parser("rank")
    order.add_argument("out", type=Path)
    order.add_argument("--before", type=Path)
    order.add_argument("--top", type=int, default=60)
    order.add_argument("--kinds", action="store_true")
    inspect = commands.add_parser("drill")
    inspect.add_argument("out", type=Path)
    inspect.add_argument("entry")
    inspect.add_argument("--top", type=int, default=20)
    options = parser.parse_args(arguments)
    if options.command == "run":
        return 0 if run(options, extra) else 1
    if options.command == "drill":
        return 0 if drill(options) else 1
    return 0 if rank(options) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
