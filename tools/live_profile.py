#!/usr/bin/env python3
"""Profiles and A/B-benchmarks live, multi-threaded emuforge emulators.

Unlike `tools/builds.py` (which compares deterministic frame-stepped cores),
live GPU/APU emulators run asynchronously across multiple OS threads. This tool
knows no console and provides reusable building blocks for any live emulator:

    tools/live_profile.py attach (--pid PID | --pid-file PATH) [--seconds N]
        [--freq HZ] [--no-perf] [--threads NAME,...] [--log FILE]
        [--perf-out FILE] [--out-json FILE]
    tools/live_profile.py report PERF_DATA [--threads NAME,...] [--top N]
        [--annotate SYMBOL] [--out-json FILE]
    tools/live_profile.py ab OLD.json NEW.json

All inputs containing game paths, checkpoints, or raw captures belong outside
git (for example in a git-ignored `local/` folder).
"""

import argparse
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

_PERF_HEADER_SAMPLES = re.compile(r"#\s*Samples:\s*(\d+[KMG]?)\s+of\s+event", re.IGNORECASE)
_PERF_EVENT_COUNT = re.compile(r"#\s*Event count\s*\(approx\.\):\s*(\d+)")
_PERF_COMM_LINE = re.compile(r"^\s*([0-9]+(?:\.[0-9]+)?)%\s+(\d+)\s+(\S.*)$")
_PERF_SYM_LINE = re.compile(
    r"^\s*([0-9]+(?:\.[0-9]+)?)%\s+(\d+)\s+(\S+)\s+(\S+)\s+\[[^\]]+\]\s+(.*)$"
)
_CORE_STATS_LINE = re.compile(
    r"core:\s*per s:\s*"
    r"(?P<flips>[0-9.]+)\s+flips,\s*"
    r"(?P<presents>[0-9.]+)\s+presents,\s*"
    r"(?P<traps>\d+)\s+traps,\s*"
    r"(?P<cpu_exits>\d+)\s+cpu exits,\s*"
    r"(?P<mmio>\d+)\s+mmio,\s*"
    r"(?P<page_faults>\d+)\s+page faults\s*"
    r"\((?P<first_writes>\d+)\s+first writes,\s*(?P<stale>\d+)\s+stale,\s*(?P<title_faults>\d+)\s+the title's\),\s*"
    r"(?P<audio_frames>\d+)\s+audio frames"
    r".*?\|\s*holds\s+(?P<holds>\d+)"
    r".*?\|\s*guest CPU thread\s+(?P<guest_cpu_pct>[0-9.]+)%",
)


def parse_proc_stat_line(text):
    """Parses one `/proc/<pid>/task/<tid>/stat` line into `(comm, utime_ticks, stime_ticks)`.

    Handles thread names containing spaces or parentheses by splitting at the
    last `)` character, as Linux guarantees.
    """
    lparen = text.find("(")
    rparen = text.rfind(")")
    if lparen < 0 or rparen <= lparen:
        raise ValueError(f"malformed proc stat line: {text!r}")
    comm = text[lparen + 1 : rparen]
    rest = text[rparen + 2 :].split()
    if len(rest) < 13:
        raise ValueError(f"truncated proc stat fields: {text!r}")
    # After `(comm) `, field 0 is state (field 3 overall); utime is field 14 -> index 11,
    # stime is field 15 -> index 12.
    utime = int(rest[11])
    stime = int(rest[12])
    return comm, utime, stime


def sample_proc_threads(pid, proc_root="/proc"):
    """Snapshots `(comm, total_ticks)` for every live thread of `pid` on Linux.

    Returns `{tid: (comm, total_ticks)}`. Returns `{}` if `/proc` is unavailable.
    """
    task_dir = Path(proc_root) / str(pid) / "task"
    if not task_dir.is_dir():
        return {}
    snap = {}
    for entry in task_dir.iterdir():
        try:
            tid = int(entry.name)
            stat_text = (entry / "stat").read_text(encoding="utf-8", errors="replace")
            comm, utime, stime = parse_proc_stat_line(stat_text)
            comm_path = entry / "comm"
            if comm_path.is_file():
                comm = comm_path.read_text(encoding="utf-8", errors="replace").strip() or comm
            snap[tid] = (comm, utime + stime)
        except (OSError, ValueError):
            # Thread may exit between directory listing and reading stat.
            continue
    return snap


def diff_proc_threads(before, after, elapsed_s, clk_tck=None):
    """Computes per-thread-name CPU ms and % of one host core between two snapshots."""
    if clk_tck is None:
        clk_tck = os.sysconf("SC_CLK_TCK") if hasattr(os, "sysconf") else 100
    elapsed_s = max(float(elapsed_s), 1e-9)
    ticks_by_comm = {}
    for tid, (comm, ticks_after) in after.items():
        ticks_before = before[tid][1] if tid in before else 0
        delta = max(0, ticks_after - ticks_before)
        ticks_by_comm[comm] = ticks_by_comm.get(comm, 0) + delta

    threads = []
    total_ticks = 0
    for comm, ticks in ticks_by_comm.items():
        total_ticks += ticks
        cpu_s = ticks / float(clk_tck)
        threads.append(
            {
                "comm": comm,
                "cpu_ms": round(cpu_s * 1000.0, 2),
                "cpu_pct": round((cpu_s / elapsed_s) * 100.0, 2),
            }
        )
    threads.sort(key=lambda item: (-item["cpu_ms"], item["comm"]))
    total_s = total_ticks / float(clk_tck)
    return {
        "elapsed_s": round(elapsed_s, 3),
        "total_cpu_ms": round(total_s * 1000.0, 2),
        "total_cpu_pct": round((total_s / elapsed_s) * 100.0, 2),
        "threads": threads,
    }


def check_perf_available(paranoid_path="/proc/sys/kernel/perf_event_paranoid"):
    """Checks whether `perf record` can run on this host without failing cryptically."""
    if shutil.which("perf") is None:
        return (
            False,
            "perf is not installed on PATH; install linux-perf or re-run with --no-perf",
        )
    path = Path(paranoid_path)
    if path.is_file():
        try:
            level = int(path.read_text(encoding="ascii").strip())
        except (OSError, ValueError):
            level = None
        if level is not None and level > 1:
            return (
                False,
                f"perf_event_paranoid is {level} (must be <= 1 for user-space sampling); "
                "run `sudo sysctl kernel.perf_event_paranoid=1` (or -1) or pass --no-perf",
            )
    return True, "ok"


def _parse_sample_count(token):
    token = token.strip().upper()
    mult = 1
    if token.endswith("K"):
        mult = 1_000
        token = token[:-1]
    elif token.endswith("M"):
        mult = 1_000_000
        token = token[:-1]
    elif token.endswith("G"):
        mult = 1_000_000_000
        token = token[:-1]
    return int(float(token) * mult)


def parse_perf_comm_report(text):
    """Parses `perf report --stdio --sort comm --no-children -n` output."""
    total_samples = 0
    event_count = 0
    threads = []
    for line in text.splitlines():
        m = _PERF_HEADER_SAMPLES.search(line)
        if m:
            total_samples = _parse_sample_count(m.group(1))
            continue
        m = _PERF_EVENT_COUNT.search(line)
        if m:
            event_count = int(m.group(1))
            continue
        if not line or line.lstrip().startswith("#"):
            continue
        m = _PERF_COMM_LINE.match(line)
        if m:
            threads.append(
                {
                    "comm": m.group(3).strip(),
                    "pct": float(m.group(1)),
                    "samples": int(m.group(2)),
                }
            )
    if total_samples == 0 and threads:
        total_samples = sum(t["samples"] for t in threads)
    return {
        "samples": total_samples,
        "event_count": event_count,
        "threads": threads,
    }


def parse_perf_symbol_report(text, limit=15):
    """Parses `perf report --stdio --no-children -n` symbol rows."""
    symbols = []
    for line in text.splitlines():
        if not line or line.lstrip().startswith("#"):
            continue
        m = _PERF_SYM_LINE.match(line)
        if m:
            symbols.append(
                {
                    "pct": float(m.group(1)),
                    "samples": int(m.group(2)),
                    "comm": m.group(3),
                    "dso": m.group(4),
                    "symbol": m.group(5).strip(),
                }
            )
            if len(symbols) >= limit:
                break
    return symbols


def parse_core_stats_lines(text):
    """Extracts structured `core: per s:` telemetry records and averages from log text."""
    samples = []
    for line in text.splitlines():
        m = _CORE_STATS_LINE.search(line)
        if not m:
            continue
        samples.append(
            {
                "flips": float(m.group("flips")),
                "presents": float(m.group("presents")),
                "traps": int(m.group("traps")),
                "cpu_exits": int(m.group("cpu_exits")),
                "mmio": int(m.group("mmio")),
                "page_faults": int(m.group("page_faults")),
                "first_writes": int(m.group("first_writes")),
                "stale": int(m.group("stale")),
                "title_faults": int(m.group("title_faults")),
                "audio_frames": int(m.group("audio_frames")),
                "holds": int(m.group("holds")),
                "guest_cpu_pct": float(m.group("guest_cpu_pct")),
            }
        )
    if not samples:
        return {"count": 0, "samples": [], "mean": {}}
    mean = {}
    for key in samples[0]:
        vals = [row[key] for row in samples]
        mean[key] = round(sum(vals) / len(vals), 2)
    return {"count": len(samples), "samples": samples, "mean": mean}


def record_perf(pid, seconds, out_path, freq=250):
    """Runs `perf record` against `pid` for `seconds`."""
    cmd = [
        "perf",
        "record",
        "-F",
        str(freq),
        "-p",
        str(pid),
        "-o",
        str(out_path),
        "--",
        "sleep",
        str(seconds),
    ]
    res = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        err = (res.stderr or res.stdout).strip()
        raise RuntimeError(f"perf record failed (exit {res.returncode}): {err}")


def summarize_perf(perf_data, threads=(), top=15):
    """Runs `perf report --stdio` to build a compact per-thread and top-symbol summary."""
    perf_data = str(perf_data)
    comm_res = subprocess.run(
        ["perf", "report", "-i", perf_data, "--stdio", "--sort", "comm", "--no-children", "-n"],
        capture_output=True,
        text=True,
        check=False,
    )
    if comm_res.returncode != 0:
        raise RuntimeError(f"perf report (comm) failed: {comm_res.stderr.strip()}")
    summary = parse_perf_comm_report(comm_res.stdout)

    sym_res = subprocess.run(
        [
            "perf",
            "report",
            "-i",
            perf_data,
            "--stdio",
            "--no-children",
            "-n",
            "--percent-limit",
            "0.5",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    summary["top_symbols"] = parse_perf_symbol_report(sym_res.stdout, limit=top) if sym_res.returncode == 0 else []

    by_thread = {}
    for comm in threads:
        t_res = subprocess.run(
            [
                "perf",
                "report",
                "-i",
                perf_data,
                "--stdio",
                f"--comms={comm}",
                "--no-children",
                "-n",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        if t_res.returncode == 0:
            by_thread[comm] = parse_perf_symbol_report(t_res.stdout, limit=top)
    if by_thread:
        summary["by_thread"] = by_thread
    return summary


def annotate_perf_symbol(perf_data, symbol, max_lines=60):
    """Returns hot assembly lines from `perf annotate --stdio` for `symbol`."""
    res = subprocess.run(
        ["perf", "annotate", "-i", str(perf_data), "--stdio", "-s", symbol, "--no-source"],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"perf annotate failed: {res.stderr.strip()}")
    lines = [
        line
        for line in res.stdout.splitlines()
        if re.match(r"^\s+[0-9]+\.[0-9]+", line) or ":" in line
    ]
    return lines[:max_lines]


def _delta_pct(old_val, new_val):
    if old_val is None or new_val is None or old_val == 0:
        return None
    return round(((new_val - old_val) / old_val) * 100.0, 2)


def _extract_metrics(run):
    """Extracts a uniform `{metric: float}` map from a capture dict."""
    out = {}
    proc = run.get("proc") or {}
    if "total_cpu_pct" in proc:
        out["total_cpu_pct"] = float(proc["total_cpu_pct"])
    for item in proc.get("threads", []):
        out[f"thread:{item['comm']}"] = float(item["cpu_pct"])
    if "flips_per_s" in run and run["flips_per_s"] is not None:
        out["flips_per_s"] = float(run["flips_per_s"])
    if "guest_cpu_pct" in run and run["guest_cpu_pct"] is not None:
        out["guest_cpu_pct"] = float(run["guest_cpu_pct"])
    log_mean = (run.get("log_stats") or {}).get("mean") or {}
    if "flips" in log_mean and "flips_per_s" not in out:
        out["flips_per_s"] = float(log_mean["flips"])
    if "guest_cpu_pct" in log_mean and "guest_cpu_pct" not in out:
        out["guest_cpu_pct"] = float(log_mean["guest_cpu_pct"])
    perf = run.get("perf") or {}
    if "samples" in perf and perf["samples"]:
        out["perf_samples"] = float(perf["samples"])
    return out


def compare_ab(old_runs, new_runs):
    """Compares medians across OLD and NEW capture dicts, returning per-metric deltas."""
    old_maps = [_extract_metrics(r) for r in old_runs]
    new_maps = [_extract_metrics(r) for r in new_runs]
    keys = sorted(set().union(*(m.keys() for m in old_maps), *(m.keys() for m in new_maps)))
    rows = []
    for key in keys:
        old_vals = [m[key] for m in old_maps if key in m]
        new_vals = [m[key] for m in new_maps if key in m]
        old_med = round(statistics.median(old_vals), 2) if old_vals else None
        new_med = round(statistics.median(new_vals), 2) if new_vals else None
        rows.append(
            {
                "metric": key,
                "old": old_med,
                "new": new_med,
                "delta_pct": _delta_pct(old_med, new_med),
            }
        )
    return {
        "old_runs": len(old_runs),
        "new_runs": len(new_runs),
        "metrics": rows,
    }


def format_ab_table(comparison):
    """Formats a `compare_ab` result as a compact aligned text table."""
    lines = [
        f"A/B comparison ({comparison['old_runs']} old vs {comparison['new_runs']} new runs, medians):",
        f"{'Metric':<28} {'Old':>10} {'New':>10} {'Delta':>10}",
        "-" * 61,
    ]
    for row in comparison["metrics"]:
        old_s = "-" if row["old"] is None else f"{row['old']:.2f}"
        new_s = "-" if row["new"] is None else f"{row['new']:.2f}"
        delta_s = "-" if row["delta_pct"] is None else f"{row['delta_pct']:+.2f}%"
        lines.append(f"{row['metric']:<28} {old_s:>10} {new_s:>10} {delta_s:>10}")
    return "\n".join(lines)


def format_capture(result):
    """Formats a single capture dict into a concise human-readable report."""
    lines = []
    proc = result.get("proc") or {}
    if proc:
        lines.append(
            f"Process CPU ({proc.get('elapsed_s', 0):.2f}s): "
            f"{proc.get('total_cpu_pct', 0):.1f}% total ({proc.get('total_cpu_ms', 0):.0f} ms)"
        )
        for t in proc.get("threads", [])[:12]:
            if t["cpu_pct"] >= 0.2:
                lines.append(f"  {t['comm']:<18} {t['cpu_pct']:6.1f}%  ({t['cpu_ms']:7.1f} ms)")
    log_mean = (result.get("log_stats") or {}).get("mean") or {}
    if log_mean:
        lines.append(
            "Log stats (mean): "
            f"flips={log_mean.get('flips', 0):.1f}/s, "
            f"traps={log_mean.get('traps', 0):.0f}/s, "
            f"mmio={log_mean.get('mmio', 0):.0f}/s, "
            f"faults={log_mean.get('page_faults', 0):.0f}/s, "
            f"guest_cpu={log_mean.get('guest_cpu_pct', 0):.1f}%"
        )
    perf = result.get("perf")
    if perf:
        lines.append(f"Perf samples: {perf.get('samples', 0)}")
        for t in perf.get("threads", [])[:10]:
            lines.append(f"  {t['comm']:<18} {t['pct']:5.1f}%  ({t['samples']} samples)")
        for comm, syms in (perf.get("by_thread") or {}).items():
            if not syms:
                continue
            lines.append(f"Top symbols ({comm}):")
            for sym in syms[:10]:
                lines.append(f"  {sym['pct']:5.1f}%  {sym['symbol']}  [{sym['dso']}]")
    return "\n".join(lines)


def attach_and_sample(
    pid,
    seconds=7.0,
    freq=250,
    use_perf=True,
    threads=(),
    log_path=None,
    perf_out=None,
    top=15,
):
    """Samples a live process over `seconds` using `/proc`, optional `perf`, and optional log tail."""
    if use_perf:
        ok, why = check_perf_available()
        if not ok:
            raise RuntimeError(why)

    log_offset = 0
    if log_path and Path(log_path).is_file():
        log_offset = Path(log_path).stat().st_size

    before = sample_proc_threads(pid)
    t0 = time.monotonic()

    perf_summary = None
    if use_perf:
        if perf_out:
            record_perf(pid, seconds, perf_out, freq=freq)
            elapsed = time.monotonic() - t0
            after = sample_proc_threads(pid)
            perf_summary = summarize_perf(perf_out, threads=threads, top=top)
        else:
            with tempfile.TemporaryDirectory(prefix="forge-live-prof-") as tmp:
                tmp_perf = Path(tmp) / "capture.perf.data"
                record_perf(pid, seconds, tmp_perf, freq=freq)
                elapsed = time.monotonic() - t0
                after = sample_proc_threads(pid)
                perf_summary = summarize_perf(tmp_perf, threads=threads, top=top)
    else:
        time.sleep(seconds)
        elapsed = time.monotonic() - t0
        after = sample_proc_threads(pid)

    result = {
        "pid": pid,
        "proc": diff_proc_threads(before, after, elapsed),
    }
    if perf_summary is not None:
        result["perf"] = perf_summary
    if log_path and Path(log_path).is_file():
        with Path(log_path).open("r", encoding="utf-8", errors="replace") as f:
            f.seek(log_offset)
            result["log_stats"] = parse_core_stats_lines(f.read())
    return result


def _parse_threads(value):
    if not value:
        return ()
    return tuple(part.strip() for part in value.split(",") if part.strip())


def main(argv=None):
    parser = argparse.ArgumentParser(description="Profile live multi-threaded emuforge emulators.")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_attach = sub.add_parser("attach", help="Sample an already-running process")
    pid_group = p_attach.add_mutually_exclusive_group(required=True)
    pid_group.add_argument("--pid", type=int, help="Target process PID")
    pid_group.add_argument("--pid-file", type=Path, help="File containing the target PID")
    p_attach.add_argument("--seconds", type=float, default=7.0, help="Sampling window in seconds")
    p_attach.add_argument("--freq", type=int, default=250, help="perf sampling frequency (Hz)")
    p_attach.add_argument("--no-perf", action="store_true", help="Use /proc and logs only (skip perf)")
    p_attach.add_argument("--threads", default="", help="Comma-separated thread names for per-thread symbol lists")
    p_attach.add_argument("--log", type=Path, help="Optional debug log file to tail during sampling")
    p_attach.add_argument("--perf-out", type=Path, help="Keep raw perf.data at this path")
    p_attach.add_argument("--top", type=int, default=15, help="Top symbols to keep per section")
    p_attach.add_argument("--out-json", type=Path, help="Write structured JSON result to this file")

    p_rep = sub.add_parser("report", help="Summarize an existing perf.data file")
    p_rep.add_argument("perf_data", type=Path, help="Path to perf.data")
    p_rep.add_argument("--threads", default="", help="Comma-separated thread names")
    p_rep.add_argument("--top", type=int, default=15, help="Top symbols per section")
    p_rep.add_argument("--annotate", help="Optional symbol name to run perf annotate on")
    p_rep.add_argument("--out-json", type=Path, help="Write structured JSON result to this file")

    p_ab = sub.add_parser("ab", help="Compare two JSON capture files (single dict or list of dicts)")
    p_ab.add_argument("old_json", type=Path)
    p_ab.add_argument("new_json", type=Path)
    p_ab.add_argument("--out-json", type=Path, help="Write comparison JSON to this file")

    args = parser.parse_args(argv)
    try:
        if args.cmd == "attach":
            pid = args.pid
            if args.pid_file is not None:
                pid = int(args.pid_file.read_text(encoding="ascii").strip())
            res = attach_and_sample(
                pid=pid,
                seconds=args.seconds,
                freq=args.freq,
                use_perf=not args.no_perf,
                threads=_parse_threads(args.threads),
                log_path=args.log,
                perf_out=args.perf_out,
                top=args.top,
            )
            if args.out_json:
                args.out_json.write_text(json.dumps(res, indent=2) + "\n", encoding="utf-8")
            print(format_capture(res))
        elif args.cmd == "report":
            summary = summarize_perf(args.perf_data, threads=_parse_threads(args.threads), top=args.top)
            res = {"perf": summary}
            if args.annotate:
                res["annotate"] = annotate_perf_symbol(args.perf_data, args.annotate)
            if args.out_json:
                args.out_json.write_text(json.dumps(res, indent=2) + "\n", encoding="utf-8")
            print(format_capture(res))
            if args.annotate:
                print(f"\nAnnotate ({args.annotate}):")
                for line in res["annotate"]:
                    print(line)
        elif args.cmd == "ab":
            old_data = json.loads(args.old_json.read_text(encoding="utf-8"))
            new_data = json.loads(args.new_json.read_text(encoding="utf-8"))
            old_runs = old_data if isinstance(old_data, list) else [old_data]
            new_runs = new_data if isinstance(new_data, list) else [new_data]
            comp = compare_ab(old_runs, new_runs)
            if args.out_json:
                args.out_json.write_text(json.dumps(comp, indent=2) + "\n", encoding="utf-8")
            print(format_ab_table(comp))
    except Exception as exc:
        print(f"live_profile.py: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
