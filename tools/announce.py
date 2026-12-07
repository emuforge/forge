#!/usr/bin/env python3
"""Reports what CI did, and tells Discord. build-report.yml and database-announce.yml run it.

    announce.py build REPOSITORY RUN OUT     read a finished run: OUT/report.json, report.md, message.json
    announce.py attach REPOSITORY OUT        put the report on the run's release, when there is one
    announce.py pull REPOSITORY NUMBER OUT   read a database's pull request: OUT/message.json
    announce.py checked REPOSITORY RUN OUT   the same, after the first check of a pull request ended:
                                             RUN is the check's run, and the message says how it went
    announce.py post OUT                     send OUT/message.json to $DISCORD_WEBHOOK

Only `post` needs the webhook, and only `attach` changes anything on GitHub, so the others can be
tried on any machine where `gh` is signed in. It needs Python and `gh`, and nothing else.

Titles and commit messages are strangers' text. They are only ever shown as code, where Discord
makes no links and no mentions of them, and every mention is off as well.
"""

import json
import os
import re
import subprocess
import sys
import time
import unicodedata
import urllib.error
import urllib.request
from datetime import datetime
from pathlib import Path

# A stable version is bright, and a pre-release is dark.
GREEN, DARK_GREEN = 0x19A719, 0x3C6124
RED, DARK_RED = 0xFF0000, 0xC15253
GREY = 0x8B949E
BLUE = 0x5865F2

SCHEMA = 1
MARK = "<!-- ci-report -->"
FAILED = {"failure", "timed_out", "startup_failure"}
WORDS = {"success": "passed", "failure": "failed", "timed_out": "timed out", "skipped": "not run"}


class Missing(Exception):
    """GitHub has no such thing."""


def api(path):
    done = subprocess.run(["gh", "api", path], capture_output=True, text=True)
    if done.returncode == 0:
        return json.loads(done.stdout)
    if "HTTP 404" in done.stderr:
        raise Missing(path)
    raise SystemExit(f"gh api {path}: {done.stderr.strip()}")


def pages(path, key=None):
    found = []
    for page in range(1, 31):
        got = api(f"{path}{'&' if '?' in path else '?'}per_page=100&page={page}")
        got = got[key] if key else got
        found += got
        if len(got) < 100:
            break
    return found


def maybe(path):
    try:
        return api(path)
    except Missing:
        return None


def shown(text, limit):
    """A stranger's text on one line, as code: no links, mentions, formatting or hidden characters."""
    line = (text or "").strip().split("\n")[0]
    line = "".join(" " if c == "\t" else c for c in line if c == "\t" or unicodedata.category(c)[0] != "C")
    line = line.replace("`", "'").replace("|", "/").strip()
    if len(line) > limit:
        line = line[: limit - 1] + "…"
    return f"`{line}`" if line else "`(nothing)`"


def seconds(start, end):
    if not start or not end:
        return 0
    start, end = (datetime.fromisoformat(t.replace("Z", "+00:00")) for t in (start, end))
    return max(0, int((end - start).total_seconds()))


def length(secs):
    return f"{secs // 60}m {secs % 60:02}s" if secs >= 60 else f"{secs}s"


def kind_of(branch, default, is_tag):
    """What a run was for. Only main and version tags are built to be published."""
    if branch == default:
        return "pre-release"
    return "stable" if is_tag else None


def color(kind, conclusion, published):
    if conclusion in FAILED:
        return RED if kind == "stable" else DARK_RED
    # Green says that there is something to download.
    if conclusion != "success" or not published:
        return GREY
    return GREEN if kind == "stable" else DARK_GREEN


def verdict(kind, conclusion, published):
    if conclusion in FAILED:
        return f"{kind} published, but a job failed" if published else f"{kind} failed"
    if conclusion != "success":
        return f"{kind} {WORDS.get(conclusion, conclusion)}"
    return f"{kind} published" if published else "checks passed, nothing published"


def make_report(repository, run, jobs, kind, release):
    return {
        "schema": SCHEMA,
        "repository": repository,
        "kind": kind,
        "name": run["head_branch"] if kind == "stable" else run["head_sha"][:7],
        "commit": run["head_sha"],
        "run": run["html_url"],
        "attempt": run["run_attempt"],
        "conclusion": run["conclusion"],
        "started": run["run_started_at"],
        "finished": run["updated_at"],
        "release": release and release["html_url"],
        "jobs": [
            {
                "name": job["name"],
                "conclusion": job["conclusion"],
                "seconds": seconds(job["started_at"], job["completed_at"]),
                "url": job["html_url"],
                "steps": [
                    {"name": step["name"], "conclusion": step["conclusion"]} for step in job.get("steps") or []
                ],
            }
            for job in jobs
        ],
        "files": [
            {"name": f["name"], "bytes": f["size"], "digest": f.get("digest")}
            for f in (release or {}).get("assets", [])
            if not f["name"].startswith("ci-report")
        ],
    }


def failures(report):
    """Each job that failed, with the step it failed in."""
    for job in report["jobs"]:
        if job["conclusion"] in FAILED:
            step = next((s["name"] for s in job["steps"] if s["conclusion"] in FAILED), None)
            yield job, step


def markdown(report):
    mark = {"success": "✅", "skipped": "➖"}
    total = length(seconds(report["started"], report["finished"]))
    out = [
        "## CI report",
        "",
        f"**{verdict(report['kind'], report['conclusion'], report['release']).capitalize()}** from "
        f"[`{report['commit'][:7]}`](https://github.com/{report['repository']}/commit/{report['commit']}), "
        f"by [this run]({report['run']}/attempts/{report['attempt']}) in {total}.",
        "",
        "| Job | Result | Time |",
        "|---|---|---|",
    ]
    for job in report["jobs"]:
        word = WORDS.get(job["conclusion"], job["conclusion"])
        icon = mark.get(job["conclusion"], "❌" if job["conclusion"] in FAILED else "⚪")
        out.append(f"| [{shown(job['name'], 80)}]({job['url']}) | {icon} {word} | {length(job['seconds'])} |")
    for job, step in failures(report):
        out += ["", f"{shown(job['name'], 80)} failed in {shown(step, 120) if step else 'no step of its own'}."]
    if report["files"]:
        out += ["", "| File | Size | Digest |", "|---|---|---|"]
        for file in report["files"]:
            size = f"{file['bytes'] / 1e6:.1f} MB" if file["bytes"] >= 1e5 else f"{file['bytes']} bytes"
            out.append(f"| `{file['name']}` | {size} | `{file['digest'] or 'none'}` |")
    return "\n".join(out) + "\n"


def build_message(report, subject):
    repository, name = report["repository"], report["name"]
    published = report["release"]
    base = f"https://github.com/{repository}"
    lines = [shown(subject, 200), ""]
    for job in report["jobs"][:20]:
        icon = "✅" if job["conclusion"] == "success" else "❌" if job["conclusion"] in FAILED else "➖"
        lines.append(f"{icon} {shown(job['name'], 80)} {length(job['seconds'])}")
    for job, step in list(failures(report))[:5]:
        lines.append(f"[Where it failed]({job['url']}): {shown(step or job['name'], 100)}")
    links = [f"[CI run]({report['run']}/attempts/{report['attempt']})", f"[Commit]({base}/commit/{report['commit']})"]
    if published:
        links.insert(0, f"[Downloads and CI report]({published})")
    lines += ["", " · ".join(links)]
    return message(
        f"{repository.split('/')[-1]} {name}: {verdict(report['kind'], report['conclusion'], published)}",
        published or report["run"],
        "\n".join(lines),
        color(report["kind"], report["conclusion"], published),
    )


def pull_message(repository, pull, files, checked=None):
    added = [f for f in files if re.fullmatch(r"results/[^/]+\.json", f["filename"]) and f["status"] == "added"]
    what = "new compatibility report" if added else "database change"
    count = len(files)
    lines = [
        shown(pull["title"], 200),
        "",
        f"By {shown(pull['user']['login'], 40)}: {count} file{'' if count == 1 else 's'} changed, "
        f"{len(added)} new batch{'' if len(added) == 1 else 'es'} of results",
    ]
    lines += [shown(f["filename"].removeprefix("results/"), 120) for f in added[:5]]
    shade = BLUE
    if checked:
        passed = checked == "success"
        lines.append(f"{'✅' if passed else '❌'} The database's check {WORDS.get(checked, checked)}")
        shade = BLUE if passed else DARK_RED
    lines += ["", f"[Review it]({pull['html_url']}/files) · [Checks]({pull['html_url']}/checks)"]
    return message(
        f"{repository.split('/')[-1]} #{pull['number']}: {what}", pull["html_url"], "\n".join(lines), shade
    )


def pull_of(run, pulls):
    """The open pull request that a check's run was for. A pull request from a fork is not named in
    the run, so it is found by the commit that was checked, or the branch and repository it is from."""
    named = {p["number"] for p in run.get("pull_requests") or []}
    source = (run.get("head_repository") or {}).get("full_name"), run.get("head_branch")
    for pull in pulls:
        head = pull["head"]
        if (
            pull["number"] in named
            or head["sha"] == run["head_sha"]
            or ((head.get("repo") or {}).get("full_name"), head["ref"]) == source
        ):
            return pull
    return None


def is_first(run, runs, pull):
    """Whether no other run of the check was for the pull request before this one. Another attempt
    of the same run is the same run."""
    repo = pull["head"]["repo"]["full_name"] if pull["head"].get("repo") else None
    for other in runs:
        same = other["head_branch"] == pull["head"]["ref"] and (
            (other.get("head_repository") or {}).get("full_name") == repo
        )
        if same and other["id"] != run["id"] and other["created_at"] < run["created_at"]:
            return False
    return True


def message(title, url, text, shade):
    return {
        "allowed_mentions": {"parse": []},
        "embeds": [{"title": title[:256], "url": url, "description": text[:4096], "color": shade}],
    }


def write(out, name, what):
    out.mkdir(parents=True, exist_ok=True)
    text = what if isinstance(what, str) else json.dumps(what, indent=1, ensure_ascii=False) + "\n"
    (out / name).write_text(text, encoding="utf-8")


def cmd_build(repository, number, out):
    out = Path(out)
    run = api(f"repos/{repository}/actions/runs/{int(number)}")
    default = api(f"repos/{repository}")["default_branch"]
    branch = run["head_branch"] or ""
    # A tag's run has the tag's name where a branch's would be.
    is_tag = branch != default and bool(
        re.fullmatch(r"v[0-9][A-Za-z0-9._-]*", branch) and maybe(f"repos/{repository}/git/ref/tags/{branch}")
    )
    kind = kind_of(branch, default, is_tag)
    if run["event"] != "push" or not kind:
        print("This run was not for a pre-release or a version: nothing to report.")
        return
    jobs = pages(f"repos/{repository}/actions/runs/{int(number)}/jobs?filter=latest", "jobs")
    name = branch if kind == "stable" else run["head_sha"][:7]
    release = maybe(f"repos/{repository}/releases/tags/{name}")
    if release and kind == "stable" and release["prerelease"]:
        kind = "pre-release"
    report = make_report(repository, run, jobs, kind, release)
    report["name"] = name
    write(out, "report.json", report)
    write(out, "report.md", markdown(report))
    subject = (run.get("head_commit") or {}).get("message", "")
    write(out, "message.json", build_message(report, subject))


def notes_with(notes, report):
    """The release's notes with this report at the end, in place of an earlier attempt's."""
    return f"{(notes or '').split(MARK)[0].rstrip()}\n\n{MARK}\n{report}"


def cmd_attach(repository, out):
    out = Path(out)
    if not (out / "report.json").exists():
        return
    report = json.loads((out / "report.json").read_text(encoding="utf-8"))
    if not report["release"]:
        print("There is no release to put the report on.")
        return
    release = api(f"repos/{repository}/releases/tags/{report['name']}")
    # Each attempt keeps its own file, and one that is there is left alone.
    suffix = "" if report["attempt"] == 1 else f"-{report['attempt']}"
    name = f"ci-report{suffix}.json"
    if name not in [f["name"] for f in release["assets"]]:
        (out / name).write_bytes((out / "report.json").read_bytes())
        subprocess.run(
            ["gh", "release", "upload", report["name"], str(out / name), "-R", repository], check=True
        )
    body = notes_with(release["body"], (out / "report.md").read_text(encoding="utf-8"))
    subprocess.run(
        ["gh", "api", "-X", "PATCH", f"repos/{repository}/releases/{release['id']}", "--input", "-", "--silent"],
        input=json.dumps({"body": body}),
        text=True,
        check=True,
    )


def cmd_pull(repository, number, out):
    pull = api(f"repos/{repository}/pulls/{int(number)}")
    files = pages(f"repos/{repository}/pulls/{int(number)}/files")
    write(Path(out), "message.json", pull_message(repository, pull, files))


def cmd_checked(repository, number, out):
    run = api(f"repos/{repository}/actions/runs/{int(number)}")
    if run["event"] != "pull_request":
        print("This check was not of a pull request: nothing to say.")
        return
    pull = pull_of(run, pages(f"repos/{repository}/pulls?state=open"))
    if not pull or pull.get("draft"):
        print("There is no open pull request that is ready for this check: nothing to say.")
        return
    runs = pages(
        f"repos/{repository}/actions/workflows/{run['workflow_id']}/runs?event=pull_request", "workflow_runs"
    )
    if not is_first(run, runs, pull):
        print("The pull request was already announced, after its first check.")
        return
    files = pages(f"repos/{repository}/pulls/{pull['number']}/files")
    write(Path(out), "message.json", pull_message(repository, pull, files, run["conclusion"]))


def cmd_post(out):
    path = Path(out) / "message.json"
    if not path.exists():
        print("There is no message to send.")
        return
    webhook = os.environ.get("DISCORD_WEBHOOK", "").strip()
    if not webhook:
        print("::notice::No Discord webhook is set, so nothing was sent.")
        return
    if not webhook.startswith("https://discord.com/api/webhooks/"):
        raise SystemExit("The webhook is not an https://discord.com/api/webhooks/ address.")
    # Discord refuses urllib's own name.
    headers = {"Content-Type": "application/json", "User-Agent": "ci-announce/1"}
    for attempt in range(4):
        try:
            request = urllib.request.Request(webhook, path.read_bytes(), headers)
            with urllib.request.urlopen(request, timeout=15):
                print("Sent.")
                return
        except urllib.error.HTTPError as error:
            # Never the address: it is the secret.
            problem = f"Discord answered {error.code}"
            if error.code != 429 and error.code < 500:
                break
            try:
                wait = float(error.headers.get("Retry-After") or 2**attempt)
            except ValueError:
                wait = 2**attempt
        except OSError as error:
            problem = f"Discord could not be reached ({type(error).__name__})"
            wait = 2**attempt
        if attempt < 3:
            time.sleep(min(wait, 30))
    raise SystemExit(problem)


COMMANDS = {
    "build": (cmd_build, 3),
    "attach": (cmd_attach, 2),
    "pull": (cmd_pull, 3),
    "checked": (cmd_checked, 3),
    "post": (cmd_post, 1),
}


def main(args):
    if not args or args[0] not in COMMANDS or len(args) - 1 != COMMANDS[args[0]][1]:
        raise SystemExit(__doc__)
    COMMANDS[args[0]][0](*args[1:])


if __name__ == "__main__":
    main(sys.argv[1:])
