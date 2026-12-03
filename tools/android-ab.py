#!/usr/bin/env python3
"""Times builds of an emulator's Android app against each other on a phone, over adb.

    tools/android-ab.py OUT_DIR --package ID --game PATH LABEL=APK [LABEL=APK ...]
        [--thread NAME] [--arg ARG ...] [--label-arg LABEL=ARG ...] [--rounds N] [--start S]
        [--length S] [--cool C]

Each round installs each APK in turn (`adb install -r`, so the app's data and the game in its folder
stay), the order alternating from round to round. Before each run it waits until the phone's big
cores and skin are at most C degrees, then starts the game (`--esa args GAME,--log,debug,ARG...`)
and measures from S to S+LENGTH seconds after the start:

- frames shown and the frame rate, from forge-app's DEBUG line ("N FPS, M frames");
- the CPU time of every thread of the app, from /proc, in cores;
- with --thread, that thread's instructions and cycles in user mode per frame (simpleperf stat,
  which needs an APK built with ANDROID_PROFILEABLE=1). The counts vary far less from run to run
  than times do, because they do not depend on the clock speed.

Each run's results go to OUT_DIR/results.json as they come, and one line per run to stdout. The
APKs must share the package id, which is the app's own folder with the game in it; give each build
the same key, or `install -r` refuses. An APK of `-` is the app installed as it is, with no install
(each install can bring up the phone's app scan): with --label-arg, one build can be timed against
itself with a switch, such as an emulator's `--env NAME=VALUE`. The phone stays awake while it is plugged in with
`adb shell svc power stayon usb` (and `svc power stayon false` after).

Needs Python 3 and adb (ANDROID_HOME, or ~/Android/Sdk).
"""

import argparse
import json
import os
import re
import subprocess
import sys
import time

SDK = os.environ.get("ANDROID_HOME", os.path.expanduser("~/Android/Sdk"))
ADB = os.path.join(SDK, "platform-tools", "adb")
HZ = 100


def sh(cmd, check=True):
    r = subprocess.run([ADB, "shell", cmd], capture_output=True, text=True)
    if check and r.returncode != 0:
        sys.exit(f"adb shell {cmd!r}: {r.stderr.strip()}")
    return r.stdout


def temperatures():
    out = sh("dumpsys thermalservice")
    part = out.split("Current temperatures from HAL:")[1].split("Current cooling")[0]
    return {
        m.group(3): float(m.group(1))
        for m in re.finditer(r"mValue=([-\d.]+), mType=(-?\d+), mName=([\w-]+)", part)
    }


def wait_cool(limit):
    """Waits until the big cores and the skin are at most `limit` degrees."""
    while True:
        t = temperatures()
        big, skin = t.get("BIG", 0.0), t.get("VIRTUAL-SKIN", 0.0)
        if big <= limit and skin <= limit:
            return big, skin
        time.sleep(10)


def cpu_times(pid):
    """CPU seconds of each thread, by (tid, name)."""
    out = sh(f"for f in /proc/{pid}/task/*/stat; do cat $f; echo; done", check=False)
    times = {}
    for line in out.splitlines():
        m = re.match(r"(\d+) \((.*)\) (.*)", line)
        if m:
            f = m.group(3).split()
            times[(m.group(1), m.group(2))] = (int(f[11]) + int(f[12])) / HZ
    return times


def run(o, apk, extra):
    files = f"/sdcard/Android/data/{o.package}/files"
    if apk != "-":
        subprocess.run([ADB, "install", "-r", apk], check=True, capture_output=True)
    sh(f"am force-stop {o.package}")
    big, skin = wait_cool(o.cool)
    sh(f"rm -f {files}/log.txt")
    args = ",".join([o.game, "--log", "debug", *o.arg, *extra])
    sh(f"am start -n {o.package}/org.emuforge.app.ForgeActivity --esa args {args}")
    t0 = time.time()
    pid = ""
    while not pid and time.time() - t0 < 10:
        pid = sh(f"pidof {o.package}", check=False).strip()
        time.sleep(0.2)
    if not pid:
        sys.exit("the app did not start")
    time.sleep(max(0.0, o.start - (time.time() - t0)))
    stat = None
    if o.thread:
        sh("rm -f /data/local/tmp/android-ab.csv", check=False)
        stat = subprocess.Popen(
            [ADB, "shell", f"simpleperf stat --app {o.package} --per-thread --csv "
             f"-e instructions:u,cpu-cycles:u --duration {int(o.length)} "
             "-o /data/local/tmp/android-ab.csv"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    before = cpu_times(pid)
    time.sleep(o.length)
    after = cpu_times(pid)
    counters = {}
    if stat:
        try:
            stat.wait(timeout=30)
        except subprocess.TimeoutExpired:
            stat.kill()
        for line in sh("cat /data/local/tmp/android-ab.csv", check=False).splitlines():
            f = [x.strip() for x in line.split(",")]
            # thread name, pid, tid, count, event, ...
            if len(f) >= 5 and f[0] == o.thread:
                event = f[4].split(":")[0]
                try:
                    counters[event] = counters.get(event, 0) + int(f[3])
                except ValueError:
                    pass
    log = sh(f"cat {files}/log.txt", check=False)
    sh(f"am force-stop {o.package}")
    marks = [(float(m.group(1)), int(m.group(2))) for m in
             re.finditer(r"\[\s*([\d.]+)\] DEBUG video: \d+ FPS, (\d+) frames", log)]

    def frames_at(t):
        seen = [m for m in marks if m[0] <= t]
        return seen[-1] if seen else (0.0, 0)

    (ta, na), (tb, nb) = frames_at(o.start), frames_at(o.start + o.length)
    frames = nb - na
    threads = {}
    for key, t in after.items():
        threads[key[1]] = threads.get(key[1], 0.0) + t - before.get(key, 0.0)
    return {
        "frames": frames,
        "fps": frames / (tb - ta) if tb > ta else 0.0,
        "app_cores": sum(threads.values()) / o.length,
        "threads": {k: round(v / o.length, 3) for k, v in
                    sorted(threads.items(), key=lambda x: -x[1]) if v > 0.2},
        "instructions_per_frame": counters.get("instructions", 0) / max(1, frames),
        "cycles_per_frame": counters.get("cpu-cycles", 0) / max(1, frames),
        "temperatures_at_start": [big, skin],
        "errors": [line for line in log.splitlines() if " ERROR " in line][:5],
    }


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("out")
    p.add_argument("builds", nargs="+", metavar="LABEL=APK")
    p.add_argument("--package", required=True, help="the app's id")
    p.add_argument("--game", required=True, help="the game's path on the phone")
    p.add_argument("--arg", action="append", default=[], help="another argument for the app")
    p.add_argument("--label-arg", action="append", default=[], metavar="LABEL=ARG",
                   help="another argument for one label's runs")
    p.add_argument("--thread", help="a thread to count instructions and cycles of")
    p.add_argument("--rounds", type=int, default=2)
    p.add_argument("--start", type=float, default=25.0)
    p.add_argument("--length", type=float, default=60.0)
    p.add_argument("--cool", type=float, default=33.0)
    o = p.parse_args()
    builds = [b.split("=", 1) for b in o.builds]
    os.makedirs(o.out, exist_ok=True)
    results = []
    for r in range(o.rounds):
        for label, apk in builds if r % 2 == 0 else builds[::-1]:
            extra = [a.split("=", 1)[1] for a in o.label_arg if a.split("=", 1)[0] == label]
            res = run(o, apk, extra)
            res.update(label=label, round=r)
            results.append(res)
            line = (f"{label} round {r}: {res['fps']:.1f} fps, app {res['app_cores']:.2f} cores")
            if o.thread:
                line += (f", {o.thread} {res['threads'].get(o.thread, 0):.3f} cores, "
                         f"{res['instructions_per_frame'] / 1e6:.2f} M instructions and "
                         f"{res['cycles_per_frame'] / 1e6:.2f} M cycles a frame")
            print(line + f", started at {res['temperatures_at_start']} degrees", flush=True)
            with open(os.path.join(o.out, "results.json"), "w") as f:
                json.dump(results, f, indent=1)


if __name__ == "__main__":
    main()
