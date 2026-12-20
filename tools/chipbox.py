#!/usr/bin/env python3
"""Plays the same register writes into a sound chip in MAME and into forge's, and compares the two.

    chipbox.py TEST.json --mame "mame" --roms FOLDER [--work FOLDER] [--only NAME] [--keep]

It treats MAME as a closed box: it runs a game that has the chip, keeps the game's own writes away
from it, makes writes of its own from MAME's Lua, and listens to the WAV file that MAME records. No
source of a chip is read. For each test it prints how loud MAME's chip and forge's are, the gain
between them, and how far they are apart sample by sample when they are lined up.

A test file is JSON:

    {"chip": "k054539",                 one of `forge-chipbox`'s names
     "rate": 48000,                     the chip's samples a second, which MAME records at
     "host": {"game": "xmen",           a game with the chip, and how its CPU reaches it
              "cpu": ":audiocpu", "space": "program",
              "registers": 57344,       the address of register 0, or
              "ports": [[0, 1], [2, 3]] an address and a data port for each bank of registers,
              "size": 560,              how many registers the game is kept away from
              "start": 20,              the frame of the first test, when the game has set itself up
              "mute": [[a, b, value]],  addresses a to b that get only this value: other chips
                                        (with a CPU and a space ahead, another CPU's)
              "setup": [[cpu, space, address, value]]},      writes made once, before the tests
     "rom": {"region": ":k054539", "at": 4096, "bytes": [..], "repeat": 1},   sample memory to play
     "all": [[bank, register, value]],  writes ahead of every test, such as key off
     "tests": [{"name": "loud", "frames": 14, "writes": [[bank, register, value]],
                "later": [[frame, bank, register, value]]}]}

Write samples of your own into the sample memory (`rom`), not a game's: forge's chip then gets the
same. The examples are in `crates/forge-chipbox/tests`. `--mame` may be a whole command, such as one
that runs MAME in a container; `{work}` and `{roms}` in it are the two folders, and `--mame-work` and
`--mame-roms` say what MAME calls them when that differs.

It needs only Python and a built `forge-chipbox` (`--play`, or cargo builds it). `python3 -m unittest
discover -s tools` tests it without MAME.
"""

import argparse
import array
import json
import math
import os
import shlex
import subprocess
import sys
import tempfile
import wave

LUA = """local function space(cpu, name) return manager.machine.devices[cpu].spaces[name] end
local sp = space(%(cpu)s, %(space)s)
local mine = false
taps = {}
local function keep(s, from, to, value)
  taps[#taps + 1] = s:install_write_tap(from, to, "chipbox" .. #taps, function()
    if not mine then return value end
  end)
end
%(keep)s
local function w(s, address, value) mine = true; s:write_u8(address, value); mine = false end
%(rom)s
local setup = function() %(setup)s end
local events = {%(events)s}
local times = io.open(%(work)s .. "/times", "w")
local frame = -1
emu.register_frame_done(function()
  frame = frame + 1
  if frame == %(before)d then setup() end
  local e = events[frame]
  if e then
    times:write(string.format("%%d %%.12f\\n", frame, manager.machine.time:as_double()))
    for i = 1, #e, 2 do w(sp, e[i], e[i + 1]) end
  end
  if frame >= %(last)d then times:close(); manager.machine:exit() end
end)
"""


def schedule(test):
    """The frame of each test and every frame's writes."""
    frame = test["host"].get("start", 20)
    frames, starts = {}, []
    for t in test["tests"]:
        starts.append(frame)
        frames.setdefault(frame, []).extend(test.get("all", []) + t["writes"])
        for at, *write in t.get("later", []):
            frames.setdefault(frame + at, []).append(write)
        frame += t["frames"]
    return starts, dict(sorted(frames.items())), frame


def on_the_bus(host, write):
    """A register write as the game's CPU would make it: addresses and values."""
    bank, register, value = write
    if "ports" in host:
        address, data = host["ports"][bank]
        return [address, register, data, value]
    return [host["registers"] + register, value]


def lua(test, work):
    """MAME's script for a test file."""
    host = test["host"]
    _, frames, last = schedule(test)
    quote = json.dumps
    keep = []
    if "ports" in host:
        keep += [(p, p, 0) for pair in host["ports"] for p in pair]
    else:
        keep.append((host["registers"], host["registers"] + host.get("size", 256) - 1, 0))
    keep += host.get("mute", [])
    rom = ""
    if "rom" in test:
        r = test["rom"]
        rom = (
            "local R = manager.machine.memory.regions[%s]\nlocal B = {%s}\n"
            "for i = 0, #B * %d - 1 do R:write_u8(%d + i, B[i %% #B + 1]) end"
            % (quote(r["region"]), ",".join(map(str, r["bytes"])), r.get("repeat", 1), r.get("at", 0))
        )
    return LUA % {
        "cpu": quote(host["cpu"]),
        "space": quote(host["space"]),
        "keep": "\n".join(
            "keep(%s, %d, %d, %d)"
            % ("space(%s, %s)" % (quote(k[0]), quote(k[1])) if len(k) == 5 else "sp", *k[-3:])
            for k in keep
        ),
        "rom": rom,
        "setup": " ".join(
            "w(space(%s, %s), %d, %d)" % (quote(c), quote(s), a, v) for c, s, a, v in host.get("setup", [])
        ),
        "events": ",".join(
            "[%d]={%s}" % (f, ",".join(str(x) for w in ws for x in on_the_bus(host, w)))
            for f, ws in frames.items()
        ),
        "work": quote(work),
        "before": host.get("start", 20) - 1,
        "last": last + 1,
    }


def sample_memory(test):
    """What forge's chip gets as its sample memory."""
    if "rom" not in test:
        return b""
    r = test["rom"]
    return bytes(r.get("at", 0)) + bytes(r["bytes"]) * r.get("repeat", 1)


def rms(x):
    """The root mean square of `x` about its mean."""
    if not x:
        return 0.0
    mean = sum(x) / len(x)
    return math.sqrt(sum((v - mean) ** 2 for v in x) / len(x))


def line_up(mame, ours, reach):
    """By how many samples `ours` starts before `mame`, at most `reach` either way, and how far apart
    they then are: the root mean square and the largest difference, after forge's is brought to MAME's
    level. Both are lists of samples; `mame` begins `reach` samples early."""
    n = min(len(ours), len(mame) - 2 * reach)
    part = ours[:n]
    power = sum(v * v for v in part)
    if n <= 0 or power == 0:
        return None
    some = range(0, n, max(1, n // 2_000))

    def at(lag, where):
        pairs = [(mame[lag + i], part[i]) for i in where]
        gain = sum(m * o for m, o in pairs) / (sum(o * o for _, o in pairs) or 1)
        return gain, pairs

    def apart(lag, where):
        gain, pairs = at(lag, where)
        return math.sqrt(sum((m - gain * o) ** 2 for m, o in pairs) / len(pairs))

    def missed(lag, where):
        """What forge's does not explain of MAME's, less what it does: silence explains nothing."""
        gain, pairs = at(lag, where)
        if gain <= 0:
            return math.inf
        return sum((m - gain * o) ** 2 - (gain * o) ** 2 for m, o in pairs)

    best = sorted(range(2 * reach + 1), key=lambda lag: missed(lag, some))[:5]
    near = {lag + d for lag in best for d in (-1, 0, 1) if 0 <= lag + d <= 2 * reach}
    lag = min(sorted(near), key=lambda lag: missed(lag, range(n)))
    gain, pairs = at(lag, range(n))
    return lag - reach, gain, apart(lag, range(n)), max(abs(m - gain * o) for m, o in pairs)


def sides(data, channels=2):
    """The left and the right of interleaved samples."""
    return [list(data[i::channels]) for i in (0, 1 if channels > 1 else 0)]


def main(argv):
    """Runs a test file."""
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("test")
    p.add_argument("--mame", default="mame", help="MAME, or a command that runs it")
    p.add_argument("--roms", required=True, help="the folder with the host game")
    p.add_argument("--work", help="a folder for what MAME writes (default: a new one, removed after)")
    p.add_argument("--mame-work", help="what MAME calls the work folder")
    p.add_argument("--mame-roms", help="what MAME calls the folder with the games")
    p.add_argument("--play", help="a built forge-chipbox")
    p.add_argument("--only", help="only tests with this in their name")
    p.add_argument("--json", help="write the figures here too")
    a = p.parse_args(argv)
    with open(a.test, encoding="utf-8") as f:
        test = json.load(f)
    if a.only:
        test["tests"] = [t for t in test["tests"] if a.only in t["name"]]
    if not test["tests"]:
        sys.exit("no such test")
    with tempfile.TemporaryDirectory() as new:
        work = os.path.abspath(a.work or new)
        os.makedirs(work, exist_ok=True)
        rows = run(test, a, work)
    print("%-16s %14s %14s %7s %6s %9s %8s" % ("test", "MAME", "forge", "gain", "lag", "apart", "most"))
    for r in rows:
        fit = r["fit"]
        print(
            "%-16s %6.0f %7.0f %6.0f %7.0f %s"
            % (r["name"], *r["mame"], *r["forge"], "%7.3f %6d %9.1f %8.1f" % (fit[1], fit[0], *fit[2:]) if fit else "-")
        )
    if a.json:
        with open(a.json, "w", encoding="utf-8") as f:
            json.dump(rows, f, indent=1)


def run(test, a, work):
    """Plays a test file into both chips and measures each test."""
    there = a.mame_work or work
    rate = test["rate"]
    with open(os.path.join(work, "chipbox.lua"), "w", encoding="utf-8") as f:
        f.write(lua(test, there))
    command = [c.replace("{work}", work).replace("{roms}", os.path.abspath(a.roms)) for c in shlex.split(a.mame)]
    command += [test["host"]["game"], "-rompath", a.mame_roms or os.path.abspath(a.roms)]
    command += ["-homepath", there, "-cfg_directory", there, "-nvram_directory", there]
    command += ["-noreadconfig", "-skip_gameinfo", "-nothrottle", "-video", "none", "-sound", "none"]
    command += ["-samplerate", str(rate), "-wavwrite", there + "/mame.wav"]
    command += ["-autoboot_delay", "0", "-autoboot_script", there + "/chipbox.lua"]
    done = subprocess.run(command, capture_output=True, text=True, check=False)
    if not os.path.exists(os.path.join(work, "times")):
        sys.exit("MAME did not run the test:\n" + done.stdout[-2000:] + done.stderr[-2000:])
    with wave.open(os.path.join(work, "mame.wav")) as w:
        if w.getframerate() != rate or w.getsampwidth() != 2:
            sys.exit("MAME did not record at %d samples a second" % rate)
        channels = w.getnchannels()
        recorded = array.array("h", w.readframes(w.getnframes()))
    with open(os.path.join(work, "times"), encoding="utf-8") as f:
        times = {int(n): math.ceil(float(t) * rate) for n, t in map(str.split, f)}
    starts, frames, last = schedule(test)
    log = os.path.join(work, "log")
    with open(log, "w", encoding="utf-8") as f:
        for frame, ws in frames.items():
            f.writelines("%d %x %x %x\n" % (times[frame], *w) for w in ws)
    rom = os.path.join(work, "rom")
    with open(rom, "wb") as f:
        f.write(sample_memory(test))
    play = [a.play] if a.play else ["cargo", "run", "-q", "--release", "-p", "forge-chipbox", "--"]
    here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    out = os.path.join(work, "forge.raw")
    subprocess.run([*play, test["chip"], log, rom, out, str(len(recorded) // channels)], check=True, cwd=here)
    with open(out, "rb") as f:
        forge = array.array("h", f.read())
    mame, ours = sides(recorded, channels), sides(forge)
    reach = rate // 50
    rows = []
    for t, frame in zip(test["tests"], starts):
        a0 = times[frame]
        heard = min([t["frames"]] + [at for at, *_ in t.get("later", [])])
        length = heard * (max(times.values()) - times[starts[0]]) // max(max(times) - starts[0], 1)
        length = (length or heard * rate // 60) - 3 * reach
        part = [s[max(a0 - reach, 0) : a0 + length + reach] for s in mame]
        own = [s[a0 : a0 + length] for s in ours]
        loud = max((0, 1), key=lambda i: rms(own[i]))
        fit = line_up(part[loud], own[loud], reach)
        start = reach + (fit[0] if fit else 0)
        rows.append(
            {
                "name": t["name"],
                "mame": [rms(s[start : start + length]) for s in part],
                "forge": [rms(s) for s in own],
                "fit": fit,
            }
        )
    return rows


if __name__ == "__main__":
    main(sys.argv[1:])
