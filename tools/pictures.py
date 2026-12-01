#!/usr/bin/env python3
"""Takes pictures of many games, says where to look, compares two builds' pictures, and puts them
on sheets to look at. It knows no console: a build is the emulator's own developer program.

    tools/pictures.py run BUILD CASES OUT --frames N [--every N] [--jobs N] [--limit SECONDS]
    tools/pictures.py compare OLD NEW
    tools/pictures.py sheet OUT SHEET.png [NAME...] [--frames N,N...] [--new NEW]

CASES is a list as `builds.py cases` makes it: {"name": NAME, "args": [GAME, ARGS...]}. **Run games
without any buttons too,** as buttons skip intros. A build is started as

    BUILD shot GAME ARGS... --at N,N... --out PREFIX

and writes a picture after each of those frames to PREFIX-NNNNNN.ppm (six digits, P6, 255). It ends
with status 3 when its core refuses a game. Games are only read. OUT gets small pictures, and
results.json with a hash of each whole picture. They have names of games in them, so keep OUT
outside of every repository.

`run` lists games with only plain pictures (all of one colour), with a plain one at the end, and
with the same one at the end several times. That is only where to look: many games wait at a title.
It does not find scrambled graphics. `compare` takes two OUTs and says in which games a picture
differs. A build that starts a little later shows the same scenes at other times, so look at them.
Neither says anything about sound, or about what is between the pictures.

`sheet` has a row for each game, and prints which row is which. With --new, each game has a second
row, from that OUT. Without NAMEs it has all games, or all that differ. Without --frames it has up
to eight pictures of each, and with --new those that differ.
"""

import argparse
import hashlib
import json
import os
import struct
import subprocess
import sys
import tempfile
import zlib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

REFUSED = 3
WIDTH, HEIGHT = 160, 112
COLUMNS = 8


def read_ppm(data):
    """The width, the height and the dots of a picture."""
    fields, at = [], 0
    while len(fields) < 4:
        end = at
        while not data[end : end + 1].isspace():
            end += 1
            if end >= len(data):
                raise ValueError("no picture")
        fields.append(data[at:end])
        at = end + 1
    kind, width, height, most = fields[0], *map(int, fields[1:])
    dots = data[at:]
    if kind != b"P6" or most != 255 or not dots or len(dots) != width * height * 3:
        raise ValueError("not a P6 picture with 255 levels")
    return width, height, dots


def small(width, height, dots):
    """The picture with WIDTH by HEIGHT dots, each of which is one of its own."""
    rows = []
    for y in range(HEIGHT):
        start = y * height // HEIGHT * width * 3
        row = (start + x * width // WIDTH * 3 for x in range(WIDTH))
        rows.append(b"".join(dots[at : at + 3] for at in row))
    return rows


def write_png(path, rows):
    """Writes rows of RGB dots as a PNG."""

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", len(rows[0]) // 3, len(rows), 8, 2, 0, 0, 0)
    body = zlib.compress(b"".join(b"\0" + row for row in rows))
    png = chunk(b"IHDR", header) + chunk(b"IDAT", body) + chunk(b"IEND", b"")
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + png)


def read_png(path):
    """The rows of a small picture that `write_png` wrote."""
    data, at, body = path.read_bytes(), 8, b""
    while at < len(data):
        size = struct.unpack(">I", data[at : at + 4])[0]
        if data[at + 4 : at + 8] == b"IDAT":
            body += data[at + 8 : at + 8 + size]
        at += size + 12
    body, size = zlib.decompress(body), WIDTH * 3 + 1
    return [body[at + 1 : at + size] for at in range(0, len(body), size)]


def picture_path(out, number, frame):
    return out / f"{number:04}-{frame:06}.png"


def take(build, number, case, frames, out, limit):
    """Takes a game's pictures, and says what they are."""
    found = {"number": number, "name": case["name"], "status": 0, "frames": [], "hashes": [], "plain": []}
    with tempfile.TemporaryDirectory(dir=out) as folder:
        at = ["--at", ",".join(map(str, frames)), "--out", f"{folder}/p"]
        line = ["nice", "-n", "19", build, "shot", *case["args"], *at]
        try:
            done = subprocess.run(line, capture_output=True, text=True, timeout=limit, check=False)
            found["status"] = done.returncode
            if done.returncode not in (0, REFUSED):
                found["error"] = done.stderr.strip()[-300:]
        except subprocess.TimeoutExpired:
            found["status"] = "too long"
        for frame in frames:
            path = Path(f"{folder}/p-{frame:06}.ppm")
            if not path.exists():
                continue
            try:
                width, height, dots = read_ppm(path.read_bytes())
            except ValueError as error:
                # A build that was stopped can leave half of one
                found["status"] = found["status"] or "bad picture"
                found["error"] = f"frame {frame}: {error}"
                break
            size = f"{width} {height} ".encode()
            found["frames"].append(frame)
            found["hashes"].append(hashlib.sha256(size + dots).hexdigest())
            if dots == dots[:3] * (width * height):
                found["plain"].append(frame)
            write_png(picture_path(out, number, frame), small(width, height, dots))
            path.unlink()
    return found


def same_at_end(found):
    """How many pictures at the end are the same."""
    hashes = found["hashes"]
    return next((n for n, seen in enumerate(reversed(hashes)) if seen != hashes[-1]), len(hashes))


def where_to_look(results):
    """Names of games, for each reason to look at them."""
    reasons = {"did not end well": [], "only plain pictures": [], "plain at the end": [], "the same at the end": []}
    for found in results:
        frames, plain = found["frames"], found["plain"]
        if found["status"] == REFUSED:
            continue
        if found["status"] != 0 or not frames:
            reasons["did not end well"].append(found["name"])
        elif len(plain) == len(frames):
            reasons["only plain pictures"].append(found["name"])
        elif same_at_end(found) >= 3:
            reason = "plain at the end" if frames[-1] in plain else "the same at the end"
            # A game that only stands still for a while is usually at a title
            if frames[-1] in plain or same_at_end(found) * 3 >= len(frames):
                reasons[reason].append(found["name"])
    return reasons


def run(options):
    """Takes the pictures of all cases, and says whether all of them ended well."""
    cases = json.loads(options.cases.read_text(encoding="utf-8"))
    frames = list(range(options.every, options.frames, options.every))
    if not cases or not frames:
        sys.exit("there are no cases, or --every is not below --frames")
    options.out.mkdir(parents=True)
    work = lambda item: take(options.build, *item, frames, options.out, options.limit)
    with ThreadPoolExecutor(options.jobs) as pool:
        results = list(pool.map(work, enumerate(cases)))
    (options.out / "results.json").write_text(json.dumps(results), encoding="utf-8")
    refused = sum(found["status"] == REFUSED for found in results)
    print(f"{len(results)} cases, {refused} refused")
    reasons = where_to_look(results)
    for reason, names in reasons.items():
        print(f"{reason}: {len(names)}")
        for name in names:
            print(f"  {name}")
    return not reasons["did not end well"]


def load(out):
    """What `run` found, by name."""
    results = json.loads((out / "results.json").read_text(encoding="utf-8"))
    by_name = {found["name"]: found for found in results}
    if len(by_name) != len(results):
        sys.exit(f"{out}: two cases have the same name")
    return by_name


def differing(old, new):
    """The frames whose pictures are not the same in both."""
    a = dict(zip(old["frames"], old["hashes"]))
    b = dict(zip(new["frames"], new["hashes"]))
    return sorted(frame for frame in a.keys() | b.keys() if a.get(frame) != b.get(frame))


def load_both(old, new):
    old, new = load(old), load(new)
    if old.keys() != new.keys():
        sys.exit("they do not have the same cases")
    return old, new


def compare(options):
    """Says in which games a picture differs, and whether none does."""
    old, new = load_both(options.old, options.new)
    same = 0
    for name, a in old.items():
        b = new[name]
        frames = differing(a, b)
        if not frames and a["status"] == b["status"]:
            same += 1
            continue
        first = f", the first after frame {frames[0]}" if frames else ""
        plain = f"plain {len(a['plain'])} -> {len(b['plain'])}"
        print(f"{name}: {len(frames)} differ{first}, {plain}, status {a['status']} -> {b['status']}")
    print(f"{same} of {len(old)} are the same")
    return same == len(old)


def spread(frames, most):
    """At most so many of the frames, from the first to the last."""
    if len(frames) <= most:
        return frames
    return [frames[n * (len(frames) - 1) // (most - 1)] for n in range(most)]


def sheet(options):
    """Puts pictures on a sheet, and says which row is which."""
    old, new = load_both(options.out, options.new) if options.new else (load(options.out), None)
    missing = [name for name in options.names if name not in old]
    if missing:
        sys.exit(f"not there: {', '.join(missing)}")
    names = options.names or [name for name in old if new is None or differing(old[name], new[name])]
    if not names:
        sys.exit("there is nothing to show")
    chosen = [int(frame) for frame in options.frames.split(",")] if options.frames else None
    columns = len(chosen) if chosen else COLUMNS
    empty, rows, row = [bytes(WIDTH * 3)] * HEIGHT, [], 0
    for name in names:
        frames = chosen or spread((new and differing(old[name], new[name])) or old[name]["frames"], COLUMNS)
        print(f"{name}: frames {', '.join(map(str, frames))}")
        for out, results in ((options.out, old), (options.new, new)):
            if results is None:
                continue
            row += 1
            print(f"  row {row}: {out}")
            found = results[name]
            paths = [picture_path(out, found["number"], frame) for frame in frames]
            pictures = [read_png(path) if path.exists() else empty for path in paths]
            pictures += [empty] * (columns - len(pictures))
            rows += [b"".join(line) for line in zip(*pictures)]
        # A line below each game
        rows += [b"\x46\x00\x5a" * (WIDTH * columns)] * 4
    write_png(options.sheet, rows)
    return True


def main(arguments):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    take_them = commands.add_parser("run")
    take_them.add_argument("build")
    take_them.add_argument("cases", type=Path)
    take_them.add_argument("out", type=Path)
    take_them.add_argument("--frames", type=int, required=True)
    take_them.add_argument("--every", type=int, default=300)
    take_them.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2) // 2))
    take_them.add_argument("--limit", type=float, default=600, help="seconds for each game")
    take_them.set_defaults(work=run)
    both = commands.add_parser("compare")
    both.add_argument("old", type=Path)
    both.add_argument("new", type=Path)
    both.set_defaults(work=compare)
    show = commands.add_parser("sheet")
    show.add_argument("out", type=Path)
    show.add_argument("sheet", type=Path)
    show.add_argument("names", nargs="*")
    show.add_argument("--frames")
    show.add_argument("--new", type=Path)
    show.set_defaults(work=sheet)
    options = parser.parse_args(arguments)
    if options.command == "run" and (options.every < 1 or options.jobs < 1):
        parser.error("--every and --jobs are at least 1")
    return options.work(options)


if __name__ == "__main__":
    sys.exit(0 if main(sys.argv[1:]) else 1)
