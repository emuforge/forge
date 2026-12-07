#!/usr/bin/env python3
"""Compares two builds of an emulator's core frame by frame, or times them, for a change that must
not change what games do. It knows no console: each build is the emulator's own developer program.

    tools/builds.py cases OUT.json --games FOLDER --end .zip [--every N] [-- ARGS...]
    tools/builds.py compare OLD NEW CASES --out RESULTS.jsonl [--jobs N] [--headless] [--skip PART]
    tools/builds.py reload NEW CASES [--jobs N]
    tools/builds.py times OLD NEW CASES [--cpu N] [--rounds N] [--quiet]

CASES is a list of {"name": NAME, "args": [GAME, ARGS...]} as JSON. `cases` makes one from a folder
of games, with the same arguments for each. A list of movies can be made in the same form.

A build is a program that is started as BUILD COMMAND GAME ARGS..., with these commands:
    verify --out FILE    for each frame, 8 bytes each of hashes: memory, picture, sound, state
    core --out FILE      8 bytes for each frame: all that a program can see, without what --headless
                         leaves out, so that it is the same with it
    reload               fails unless games go on the same after states are loaded in the middle
    run                  ends with a line of JSON: "us", the CPU time of a frame in microseconds,
                         and "ram", a hash of what is left in memory
It ends with status 3 when its core refuses a game. Games are only read. What it writes has names
of games in it, so keep it outside of every repository.

`compare` depends only on what the builds do, so it can run while the computer does other work.
`times` runs the builds in turns on one CPU, and the lowest of --rounds counts. With --quiet it
throws away a run when other work used 2.5 CPUs or more, or 8% or more of the other thread of this
core (Linux only), and it stops if that does not end. **Without --quiet, a difference of less than
10% means nothing.** With it, time a copy of a build against that build first: their difference is noise.
"""

import argparse
import json
import math
import os
import resource
import statistics
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

PARTS = ["memory", "picture", "sound", "state"]
REFUSED = 3


def start(build, command, args, low=True):
    """Runs a build's command. With `low`, other work on the computer comes first."""
    line = ["nice", "-n", "19"] if low else []
    line += [build, command, *args]
    return subprocess.run(line, capture_output=True, text=True, check=False)


def said(result):
    """The end of what it wrote, for a report."""
    return (result.stderr.strip() or result.stdout.strip())[-300:] or f"status {result.returncode}"


def difference(old, new, parts, skip=()):
    """The first frame that differs, what differs in it, and how many frames do. None if none. The
    parts in `skip` are not compared."""
    size = 8 * len(parts)
    if old == new and old:
        return None
    frames = min(len(old), len(new)) // size
    kept = [i for i, p in enumerate(parts) if p not in skip]
    frame = lambda data, f: [data[f * size + 8 * i :][:8] for i in kept]
    bad = [f for f in range(frames) if frame(old, f) != frame(new, f)]
    if not bad:
        if len(old) == len(new):
            return None
        return {"frame": frames, "parts": ["length"], "frames": 0, "of": frames}
    at = bad[0] * size
    changed = [p for i, p in enumerate(parts) if p not in skip and old[at + 8 * i :][:8] != new[at + 8 * i :][:8]]
    return {"frame": bad[0], "parts": changed, "frames": len(bad), "of": frames}


def compare_one(old, new, case, headless, skip=()):
    """Compares a case. Only `same` and `refused` mean that nothing is wrong."""
    runs = [("verify", PARTS, [])] + ([("core", ["core"], ["--headless"])] if headless else [])
    with tempfile.TemporaryDirectory() as folder:
        for command, parts, extra in runs:
            files = [Path(folder) / name for name in ("old", "new")]
            args = case["args"]
            before = start(old, command, [*args, "--out", str(files[0])])
            after = start(new, command, [*args, *extra, "--out", str(files[1])])
            if before.returncode == REFUSED:
                # What the older build does not run has nothing to be compared with.
                kind = "refused" if after.returncode == REFUSED else "new"
                return {"result": kind if after.returncode in (0, REFUSED) else "failed", "why": said(after)}
            if before.returncode or after.returncode:
                failed = before if before.returncode else after
                return {"result": "failed", "command": command, "why": said(failed)}
            found = difference(files[0].read_bytes(), files[1].read_bytes(), parts, skip)
            if found:
                return {"result": "differs", "command": command, **found}
    return {"result": "same"}


def all_cases(cases, jobs, work):
    """Does `work` for each case, and gives each case with its result as soon as it is there."""
    with ThreadPoolExecutor(jobs) as pool:
        waiting = {pool.submit(work, case): case for case in cases}
        for done in as_completed(waiting):
            yield waiting[done], done.result()


def busy(sibling):
    """Seconds that all CPUs, and one of them, were busy for."""
    seconds = {}
    for line in Path("/proc/stat").read_text(encoding="ascii").splitlines():
        if line.startswith("cpu"):
            name, *values = line.split()
            values = [int(value) for value in values[:8]]
            seconds[name] = (sum(values) - values[3] - values[4]) / os.sysconf("SC_CLK_TCK")
    return seconds["cpu"], seconds.get(f"cpu{sibling}", 0.0)


def sibling_of(cpu):
    """The other thread of this CPU's core, if there is one."""
    path = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")
    together = path.read_text(encoding="ascii").strip().replace("-", ",").split(",")
    return next((other for other in together if other != str(cpu)), None)


def time_once(build, case, cpu, quiet):
    """A run's result, as `run` says it. With `quiet`, other work may not have disturbed it."""
    sibling = sibling_of(cpu) if quiet else None
    for attempt in range(40):
        line = ["taskset", "-c", str(cpu), build, "run", *case["args"]]
        before = busy(sibling) if quiet else None
        used = resource.getrusage(resource.RUSAGE_CHILDREN)
        begin = time.monotonic()
        result = subprocess.run(line, capture_output=True, text=True, check=False)
        passed = max(time.monotonic() - begin, 1e-9)
        if result.returncode:
            sys.exit(f"{case['name']}: {said(result)}")
        if quiet:
            after, now = busy(sibling), resource.getrusage(resource.RUSAGE_CHILDREN)
            own = now.ru_utime + now.ru_stime - used.ru_utime - used.ru_stime
            others = (after[0] - before[0] - own) / passed
            if others >= 2.5 or (after[1] - before[1]) / passed >= 0.08:
                if attempt > 2:
                    time.sleep(15)
                continue
        return json.loads(result.stdout.strip().splitlines()[-1])
    return None


def make_cases(options):
    """Writes a case for each game of a folder."""
    # A file or folder whose name has "[BIOS]" is never opened (the harness's rules).
    games = sorted(
        path
        for path in options.games.rglob("*")
        if path.name.endswith(options.end) and "[BIOS]" not in str(path.relative_to(options.games))
    )
    cases = [
        {"name": game.name[: -len(options.end)], "args": [str(game), *options.args]}
        for game in games[:: options.every]
    ]
    options.out.write_text(json.dumps(cases, indent=1), encoding="utf-8")
    print(f"{len(cases)} cases")
    return bool(cases)


def compare(options):
    """Compares all cases, and says whether nothing is wrong."""
    cases = json.loads(options.cases.read_text(encoding="utf-8"))
    begin, counts = time.monotonic(), {}
    with open(options.out, "w", encoding="utf-8") as out:
        work = lambda case: compare_one(options.old, options.new, case, options.headless, options.skip)
        for done, (case, found) in enumerate(all_cases(cases, options.jobs, work), 1):
            out.write(json.dumps({"name": case["name"], **found}) + "\n")
            counts[found["result"]] = counts.get(found["result"], 0) + 1
            if found["result"] in ("differs", "failed"):
                print("WRONG:", case["name"], json.dumps(found), flush=True)
            if done % 200 == 0:
                print(f"{done} of {len(cases)}, {time.monotonic() - begin:.0f} s", flush=True)
    print(f"{len(cases)} cases in {time.monotonic() - begin:.0f} s:", counts)
    return bool(cases) and not counts.get("differs") and not counts.get("failed")


def reload(options):
    """Checks states in all cases, and says whether nothing is wrong."""
    cases = json.loads(options.cases.read_text(encoding="utf-8"))
    wrong = 0
    work = lambda case: start(options.new, "reload", case["args"])
    for case, result in all_cases(cases, options.jobs, work):
        if result.returncode not in (0, REFUSED):
            wrong += 1
            print("WRONG:", case["name"], said(result), flush=True)
    print(f"{len(cases)} cases, {wrong} wrong")
    return bool(cases) and not wrong


def times(options):
    """Times both builds in turns, and says whether all memory was the same at the end."""
    cases = json.loads(options.cases.read_text(encoding="utf-8"))
    ratios, same = [], True
    for case in cases:
        best, left = {}, set()
        for turn in range(options.rounds):
            builds = [options.old, options.new]
            for place, build in enumerate(builds if turn % 2 == 0 else builds[::-1]):
                which = place if turn % 2 == 0 else 1 - place
                result = time_once(build, case, options.cpu, options.quiet)
                if result is None:
                    print(f"stopped: it was never quiet. {len(ratios)} of {len(cases)} are done")
                    return False
                best[which] = min(best.get(which, math.inf), result["us"])
                left.add(result["ram"])
        ratios.append(best[1] / best[0])
        same = same and len(left) == 1
        name, note = case["name"][:40], "" if len(left) == 1 else "  MEMORY DIFFERS"
        print(f"{name:40} {best[0]:9.1f} -> {best[1]:9.1f} us  {ratios[-1]:.3f}{note}", flush=True)
    if ratios:
        mean = math.exp(statistics.mean(math.log(ratio) for ratio in ratios))
        print(f"geometric mean of {len(ratios)}: {mean:.3f} of the old build's time")
    return bool(ratios) and same


def main(arguments):
    """Runs a command. Its status is 0 only when nothing is wrong."""
    arguments, extra = (
        (arguments[: arguments.index("--")], arguments[arguments.index("--") + 1 :])
        if "--" in arguments
        else (arguments, [])
    )
    form = argparse.RawDescriptionHelpFormatter
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=form)
    commands = parser.add_subparsers(dest="command", required=True)
    jobs = max(1, (os.cpu_count() or 2) // 2)

    make = commands.add_parser("cases")
    make.add_argument("out", type=Path)
    make.add_argument("--games", type=Path, required=True)
    make.add_argument("--end", required=True)
    make.add_argument("--every", type=int, default=1)
    for name in ("compare", "reload", "times"):
        command = commands.add_parser(name)
        if name != "reload":
            command.add_argument("old")
        command.add_argument("new")
        command.add_argument("cases", type=Path)
        if name == "compare":
            command.add_argument("--out", type=Path, required=True)
            command.add_argument("--headless", action="store_true")
            # A part that is known to differ, such as states that name the code of a console's
            # own program when that changed
            command.add_argument("--skip", action="append", default=[], choices=PARTS)
        if name == "times":
            command.add_argument("--cpu", type=int, default=4)
            command.add_argument("--rounds", type=int, default=3)
            command.add_argument("--quiet", action="store_true")
        else:
            command.add_argument("--jobs", type=int, default=jobs)
    options = parser.parse_args(arguments)
    options.args = extra
    run = {"cases": make_cases, "compare": compare, "reload": reload, "times": times}
    return 0 if run[options.command](options) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
