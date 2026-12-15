#!/usr/bin/env python3
"""Reports what CI did, and tells Discord. build-report.yml and database-announce.yml run it.

    announce.py build REPOSITORY RUN OUT     read a finished run: OUT/report.json, report.md, message.json
    announce.py attach REPOSITORY OUT        put the report on the run's release, when there is one
    announce.py retry REPOSITORY RUN         re-run failed jobs with backoff when a runner was never acquired
    announce.py pull REPOSITORY NUMBER OUT   read a database's pull request: OUT/message.json
    announce.py checked REPOSITORY RUN OUT   the same, after the first check of a pull request ended:
                                             RUN is the check's run, and the message says how it went
    announce.py post OUT                     send OUT/message.json to $DISCORD_WEBHOOK

Only `post` needs the webhook, and only `attach` changes anything on GitHub, so the others can be
tried on any machine where `gh` is signed in. It needs Python and `gh`, and nothing else.

Titles and commit messages are strangers' text. They are only ever shown as code, where Discord
makes no links and no mentions of them, and every mention is off as well.
"""

import base64
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime
from pathlib import Path

# A stable version is bright, and a pre-release is dark.
GREEN, DARK_GREEN = 0x19A719, 0x3C6124
RED, DARK_RED = 0xFF0000, 0xC15253
GREY = 0x8B949E
BLUE = 0x5865F2

SCHEMA = 1
# How far a title got, in order, as the site names it.
STAGES = {"nothing": "No picture", "picture": "Picture", "responds": "Responds", "in-game": "In game", "playable": "Playable"}
ORDER = list(STAGES)
WHO = {"person": "played by a person", "agent": "driven by an agent", "unattended": "an automatic test"}
HUB = "https://emuforge.org/hub/api/v1"
# Discord takes 4096 letters in a description. The end of the message has to fit after the list.
ROOM = 3600
MARK = "<!-- ci-report -->"
FAILED = {"failure", "timed_out", "startup_failure"}
WORDS = {"success": "passed", "failure": "failed", "timed_out": "timed out", "skipped": "not run"}
# Backoff windows (base seconds, max jitter seconds) when GitHub fails to acquire a hosted runner.
RETRY_BACKOFF = [(120, 90), (300, 120), (600, 180)]
# Version tags: bare semver (0.0.1, 1.0) or v-prefixed (v0.0.1, v1.2.3-rc.1), never 7-char SHAs.
VERSION_TAG = re.compile(r"v?[0-9]+\.[0-9]+(\.[0-9]+)*([._-][A-Za-z0-9._-]+)?")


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


def added_results(files):
    return [f for f in files if re.fullmatch(r"results/[^/]+\.json", f["filename"]) and f["status"] == "added"]


def played(secs):
    secs = int(secs or 0)
    if secs < 120:
        return f"{secs} s"
    return f"{secs // 60} min" if secs < 7200 else f"{secs // 3600} h {secs % 3600 // 60} min"


def changes(runs, now):
    """What each run says of its title, against what the site shows now: the most that went down
    first, then up, then the same. `now` has each title's name and stage, by its id."""
    found = []
    for run in runs:
        if not isinstance(run, dict) or run.get("stage") not in STAGES:
            continue
        name, before = now.get(run.get("title"), (None, None))
        after = run["stage"]
        if before in STAGES:
            step = (ORDER.index(after) > ORDER.index(before)) - (ORDER.index(after) < ORDER.index(before))
        else:
            step = 1  # untested before
        found.append({
            "title": str(run.get("title", "")),
            "name": name or str(run.get("title", "")),
            "release": str(run.get("release", "")),
            "seconds": run.get("seconds") or 0,
            "who": WHO.get(run.get("method"), "an automatic test"),
            "before": before,
            "after": after,
            "step": step,
        })
    found.sort(key=lambda c: ({-1: 0, 1: 1, 0: 2}[c["step"]], c["name"].lower()))
    return found


def change_line(c):
    mark = {1: "⬆️", -1: "⬇️", 0: "➖"}[c["step"]]
    before = STAGES.get(c["before"], "Untested")
    return f"{mark} {shown(c['name'], 60)}: {before} → {STAGES[c['after']]}, {played(c['seconds'])}, {c['who']}"


def fitted(lines, room):
    """As many lines as fit in `room` letters, and how many more there were."""
    kept, used = [], 0
    for n, line in enumerate(lines):
        if used + len(line) + 1 > room:
            return kept + [f"… and {len(lines) - n} more"]
        kept.append(line)
        used += len(line) + 1
    return kept


def pull_message(repository, pull, files, checked=None, found=()):
    added = added_results(files)
    what = "new compatibility report" if added else "database change"
    count = len(files)
    lines = [
        shown(pull["title"], 200),
        "",
        f"By {shown(pull['user']['login'], 40)}: {count} file{'' if count == 1 else 's'} changed, "
        f"{len(added)} new batch{'' if len(added) == 1 else 'es'} of results",
    ]
    if found:
        up, down = sum(c["step"] > 0 for c in found), sum(c["step"] < 0 for c in found)
        lines.append(f"{len(found)} game{'' if len(found) == 1 else 's'}: {up} up, {down} down, {len(found) - up - down} the same")
        lines += fitted([change_line(c) for c in found], ROOM - sum(len(line) + 1 for line in lines))
    else:
        lines += [shown(f["filename"].removeprefix("results/"), 120) for f in added[:5]]
    # Red for anything that went down, green for something that went up.
    shade = RED if any(c["step"] < 0 for c in found) else GREEN if any(c["step"] > 0 for c in found) else BLUE
    if checked:
        passed = checked == "success"
        lines.append(f"{'✅' if passed else '❌'} The database's check {WORDS.get(checked, checked)}")
        shade = shade if passed else RED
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
        VERSION_TAG.fullmatch(branch) and maybe(f"repos/{repository}/git/ref/tags/{branch}")
    )
    kind = kind_of(branch, default, is_tag)
    if run["event"] != "push" or not kind:
        print("This run was not for a pre-release or a version: nothing to report.")
        return
    name = branch if kind == "stable" else run["head_sha"][:7]
    release = maybe(f"repos/{repository}/releases/tags/{name}")
    if run.get("conclusion") == "cancelled" and not release and not is_tag and is_superseded(repository, run):
        print("This run was cancelled after a newer commit was pushed: nothing to report.")
        return
    if run.get("conclusion") == "success" and not release and not is_tag and is_tagged_release(repository, run["head_sha"]):
        print("This commit already has a version tag release: skipping duplicate nightly report.")
        return
    jobs = pages(f"repos/{repository}/actions/runs/{int(number)}/jobs?filter=latest", "jobs")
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


def shown_now(repository):
    """Each title's name and stage as the site shows them now, by its id, from the hub. Nothing when
    the hub cannot be read: every game is then new."""
    emulator = repository.split("/")[-1].removesuffix("-compatibility")
    try:
        request = urllib.request.Request(f"{HUB}/{emulator}/titles.json", headers={"User-Agent": "ci-announce/1"})
        with urllib.request.urlopen(request, timeout=30) as answer:
            titles = json.loads(answer.read(20_000_000))
        return {t["id"]: (t.get("name"), t.get("stage")) for t in titles if isinstance(t, dict) and "id" in t}
    except (OSError, ValueError, TypeError, KeyError):
        print("::notice::The hub could not be read: every game is shown as new.")
        return {}


def runs_of(files):
    """The runs in the batches that a pull request adds. They are only read, as data."""
    runs = []
    for f in added_results(files)[:10]:
        try:
            got = api(f["contents_url"].removeprefix("https://api.github.com/"))
            if got.get("size", 0) > 5_000_000 or got.get("encoding") != "base64":
                continue
            batch = json.loads(base64.b64decode(got["content"]))
            runs += batch.get("runs", [])[:5000] if isinstance(batch, dict) else []
        except (Missing, ValueError, TypeError, KeyError):
            continue
    return runs


def cmd_pull(repository, number, out):
    pull = api(f"repos/{repository}/pulls/{int(number)}")
    files = pages(f"repos/{repository}/pulls/{int(number)}/files")
    found = changes(runs_of(files), shown_now(repository))
    write(Path(out), "message.json", pull_message(repository, pull, files, found=found))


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
    found = changes(runs_of(files), shown_now(repository))
    write(Path(out), "message.json", pull_message(repository, pull, files, run["conclusion"], found))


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


def runner_starved(jobs):
    """Jobs cancelled by GitHub before acquiring a runner, provided no job had a real failure or
    was cancelled after starting (never retry a build, test, packaging error, or manual cancel)."""
    if not any(j.get("conclusion") == "success" for j in jobs):
        return []
    if any(j.get("conclusion") in FAILED for j in jobs):
        return []
    cancelled = [j for j in jobs if j.get("conclusion") == "cancelled"]
    if not cancelled:
        return []
    if any((j.get("runner_name") or "").strip() or j.get("steps") for j in cancelled):
        return []
    return cancelled


def retry_delay(attempt, repository, run_id):
    """Deterministic exponential backoff + jitter in seconds, or None once retries are exhausted."""
    if attempt < 1 or attempt > len(RETRY_BACKOFF):
        return None
    base, spread = RETRY_BACKOFF[attempt - 1]
    digest = hashlib.sha256(f"{repository}:{run_id}:{attempt}".encode()).digest()
    jitter = int.from_bytes(digest[:4], "big") % (spread + 1)
    return base + jitter


def set_output(name, value):
    path = os.environ.get("GITHUB_OUTPUT")
    if path:
        with open(path, "a", encoding="utf-8") as out:
            out.write(f"{name}={value}\n")


def is_superseded(repository, run):
    """Whether a newer commit has already been pushed to the run's branch."""
    branch = run.get("head_branch") or ""
    sha = run.get("head_sha") or ""
    if not branch or not sha:
        return False
    quoted = urllib.parse.quote(branch, safe="/")
    ref = maybe(f"repos/{repository}/git/ref/heads/{quoted}")
    tip = (ref or {}).get("object", {}).get("sha")
    return bool(tip and tip != sha)


def is_tagged_release(repository, sha):
    """Whether any version tag already points (directly or via an annotated tag) at `sha`."""
    if not sha:
        return False
    refs = maybe(f"repos/{repository}/git/matching-refs/tags")
    if not isinstance(refs, list):
        return False
    for ref in refs:
        tag = (ref.get("ref") or "").removeprefix("refs/tags/")
        if not VERSION_TAG.fullmatch(tag):
            continue
        obj = ref.get("object") or {}
        target = obj.get("sha")
        if obj.get("type") == "tag" and target:
            annotated = maybe(f"repos/{repository}/git/tags/{target}") or {}
            target = (annotated.get("object") or {}).get("sha")
        if target == sha:
            return True
    return False


def cmd_retry(repository, number):
    run = api(f"repos/{repository}/actions/runs/{int(number)}")
    attempt = int(run.get("run_attempt") or 1)
    if run.get("conclusion") == "success":
        set_output("retried", "false")
        return
    if is_superseded(repository, run):
        print(f"Commit {(run.get('head_sha') or '')[:7]} was superseded on {run.get('head_branch')}; not retrying.")
        set_output("retried", "false")
        return
    jobs = pages(f"repos/{repository}/actions/runs/{int(number)}/jobs?filter=latest", "jobs")
    starved = runner_starved(jobs)
    if not starved:
        set_output("retried", "false")
        return
    wait = retry_delay(attempt, repository, int(number))
    names = ", ".join(j.get("name", "?") for j in starved)
    if wait is None:
        print(f"Runner was not acquired for {names}, but attempt {attempt} exhausted retries.")
        set_output("retried", "false")
        return
    print(f"Runner was not acquired for {names} (attempt {attempt}); retrying failed jobs after {wait}s backoff.")
    time.sleep(wait)
    done = subprocess.run(
        ["gh", "api", "-X", "POST", f"repos/{repository}/actions/runs/{int(number)}/rerun-failed-jobs"],
        capture_output=True,
        text=True,
    )
    if done.returncode == 0:
        print(f"Queued rerun of failed jobs for run {int(number)}.")
        set_output("retried", "true")
        return
    if "403" in done.stderr or "Resource not accessible by integration" in done.stderr:
        print(f"::notice::Could not rerun failed jobs (needs actions: write): {done.stderr.strip()}")
        set_output("retried", "false")
        return
    raise SystemExit(f"gh api rerun-failed-jobs: {done.stderr.strip()}")


COMMANDS = {
    "build": (cmd_build, 3),
    "attach": (cmd_attach, 2),
    "retry": (cmd_retry, 2),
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
