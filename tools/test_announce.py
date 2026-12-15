"""python3 -m unittest discover -s tools"""

import io
import os
import subprocess
import tempfile
import unittest
import urllib.error
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

import announce

RUN = {
    "head_branch": "main",
    "head_sha": "58fd8bea7650bd6e5f32d909543ad04c17a27e30",
    "html_url": "https://github.com/o/emu/actions/runs/1",
    "run_attempt": 1,
    "conclusion": "failure",
    "run_started_at": "2026-11-29T18:06:25Z",
    "updated_at": "2026-11-29T18:17:27Z",
}


def job(name, conclusion, steps=()):
    return {
        "name": name,
        "conclusion": conclusion,
        "started_at": "2026-11-29T18:00:00Z",
        "completed_at": "2026-11-29T18:01:05Z",
        "html_url": "https://github.com/o/emu/actions/runs/1/job/2",
        "steps": [{"name": n, "conclusion": c} for n, c in steps],
    }


class Colours(unittest.TestCase):
    def test_stable_is_bright_and_a_pre_release_is_dark(self):
        self.assertEqual(announce.color("stable", "success", True), announce.GREEN)
        self.assertEqual(announce.color("pre-release", "success", True), announce.DARK_GREEN)
        self.assertEqual(announce.color("stable", "failure", False), announce.RED)
        self.assertEqual(announce.color("pre-release", "timed_out", False), announce.DARK_RED)

    def test_green_means_that_something_was_published(self):
        self.assertEqual(announce.color("pre-release", "success", False), announce.GREY)
        self.assertEqual(announce.color("stable", "cancelled", False), announce.GREY)

    def test_a_published_build_with_a_failed_job_is_not_green(self):
        self.assertEqual(announce.color("pre-release", "failure", True), announce.DARK_RED)
        self.assertIn("but a job failed", announce.verdict("pre-release", "failure", True))

    def test_only_main_and_tags_are_reported(self):
        self.assertEqual(announce.kind_of("main", "main", False), "pre-release")
        self.assertEqual(announce.kind_of("v1.0", "main", True), "stable")
        self.assertEqual(announce.kind_of("0.0.1", "main", True), "stable")
        self.assertIsNone(announce.kind_of("v1.0", "main", False))

    def test_version_tag_matches_bare_and_v_prefixed_semver_but_not_shas(self):
        for tag in ("0.0.1", "0.0.2", "1.0", "v0.0.1", "v1.2.3", "0.1.0-rc.1", "v2.0.0-beta.2"):
            self.assertIsNotNone(announce.VERSION_TAG.fullmatch(tag), tag)
        for non_tag in ("main", "9f4520b", "1234567", "release", "v1", "feature/0.0.1"):
            self.assertIsNone(announce.VERSION_TAG.fullmatch(non_tag), non_tag)


class Strangers(unittest.TestCase):
    def test_text_stays_inside_its_code(self):
        self.assertEqual(announce.shown("a`[x](https://e.example)` @everyone\nmore", 200),
                         "`a'[x](https://e.example)' @everyone`")

    def test_hidden_characters_go_and_length_is_bounded(self):
        self.assertEqual(announce.shown("a‮b\x00c", 10), "`abc`")
        self.assertEqual(len(announce.shown("x" * 500, 20)), 22)
        self.assertEqual(announce.shown("", 20), "`(nothing)`")

    def test_mentions_are_off(self):
        made = announce.message("t", "https://github.com", "@everyone", 0)
        self.assertEqual(made["allowed_mentions"], {"parse": []})


class Reports(unittest.TestCase):
    def report(self, release=None):
        jobs = [job("emulator / check", "success"), job("publish", "failure", [("Set up", "success"), ("Get", "failure")])]
        return announce.make_report("o/emu", RUN, jobs, "pre-release", release)

    def test_a_failure_names_its_job_and_step(self):
        report = self.report()
        self.assertEqual([(j["name"], s) for j, s in announce.failures(report)], [("publish", "Get")])
        embed = announce.build_message(report, "Change")["embeds"][0]
        self.assertEqual(embed["title"], "emu 58fd8be: pre-release failed")
        self.assertEqual(embed["color"], announce.DARK_RED)
        self.assertIn("/job/2): `Get`", embed["description"])
        self.assertNotIn("Downloads", embed["description"])

    def test_the_files_are_listed_without_the_report(self):
        release = {"html_url": "https://github.com/o/emu/releases/tag/58fd8be", "assets": [
            {"name": "emu.AppImage", "size": 5_000_000, "digest": "sha256:aa"},
            {"name": "ci-report.json", "size": 5, "digest": "sha256:bb"}]}
        report = self.report(release)
        self.assertEqual([f["name"] for f in report["files"]], ["emu.AppImage"])
        self.assertIn("sha256:aa", announce.markdown(report))
        self.assertEqual(announce.build_message(report, "")["embeds"][0]["url"], release["html_url"])

    def test_a_second_attempt_replaces_the_notes_report_only(self):
        once = announce.notes_with("The commit.", "first\n")
        self.assertEqual(announce.notes_with(once, "second\n"), f"The commit.\n\n{announce.MARK}\nsecond\n")


class Pulls(unittest.TestCase):
    def test_only_new_batches_make_a_compatibility_report(self):
        pull = {"title": "Games", "number": 4, "user": {"login": "someone"}, "html_url": "https://github.com/o/d/pull/4"}
        batch = {"filename": "results/a.json", "status": "added"}
        names = {"filename": "titles.json", "status": "modified"}
        title = announce.pull_message("o/emu-compatibility", pull, [batch, names])["embeds"][0]["title"]
        self.assertEqual(title, "emu-compatibility #4: new compatibility report")
        title = announce.pull_message("o/emu-compatibility", pull, [names])["embeds"][0]["title"]
        self.assertEqual(title, "emu-compatibility #4: database change")

    def test_the_message_after_a_check_says_how_it_went(self):
        pull = {"title": "Games", "number": 4, "user": {"login": "someone"}, "html_url": "https://github.com/o/d/pull/4"}
        passed = announce.pull_message("o/d", pull, [], "success")["embeds"][0]
        self.assertIn("✅ The database's check passed", passed["description"])
        failed = announce.pull_message("o/d", pull, [], "failure")["embeds"][0]
        self.assertIn("❌ The database's check failed", failed["description"])
        self.assertEqual(failed["color"], announce.RED)

    def test_each_game_says_how_its_status_changed_and_the_colour_says_which_way(self):
        pull = {"title": "Played", "number": 1, "user": {"login": "me"}, "html_url": "https://github.com/o/d/pull/1"}
        now = {"monaco-gp": ("Monaco GP", "responds"), "othello": ("Othello", "picture"), "zaxxon": ("Zaxxon", "in-game")}
        run = {"release": "r", "method": "person", "seconds": 38.9}
        up = announce.changes([{**run, "title": "monaco-gp", "stage": "in-game"}], now)
        self.assertEqual(up[0]["step"], 1)
        text = announce.pull_message("o/d", pull, [], "success", up)["embeds"][0]
        self.assertIn("⬆️ `Monaco GP`: Responds → In game, 38 s, played by a person", text["description"])
        self.assertEqual(text["color"], announce.GREEN)
        both = announce.changes([
            {**run, "title": "monaco-gp", "stage": "in-game"},
            {**run, "title": "othello", "stage": "nothing", "method": "unattended", "seconds": 600},
            {**run, "title": "zaxxon", "stage": "in-game"},
            {**run, "title": "new-one", "stage": "picture"},
            {"title": "odd", "stage": "flying"},
        ], now)
        self.assertEqual([c["step"] for c in both], [-1, 1, 1, 0], "down first, then up, then the same")
        text = announce.pull_message("o/d", pull, [], "success", both)["embeds"][0]
        self.assertIn("4 games: 2 up, 1 down, 1 the same", text["description"])
        self.assertIn("⬇️ `Othello`: Picture → No picture, 10 min, an automatic test", text["description"])
        self.assertIn("⬆️ `new-one`: Untested → Picture", text["description"])
        self.assertEqual(text["color"], announce.RED)
        same = announce.changes([{**run, "title": "zaxxon", "stage": "in-game"}], now)
        self.assertEqual(announce.pull_message("o/d", pull, [], "success", same)["embeds"][0]["color"], announce.BLUE)
        self.assertEqual(announce.pull_message("o/d", pull, [], "failure", up)["embeds"][0]["color"], announce.RED)

    def test_a_long_list_is_cut_to_fit_in_discord(self):
        pull = {"title": "Sweep", "number": 2, "user": {"login": "me"}, "html_url": "https://github.com/o/d/pull/2"}
        runs = [{"title": f"game-{n:04}", "stage": "in-game", "release": "r", "seconds": 45} for n in range(2000)]
        text = announce.pull_message("o/d", pull, [], "success", announce.changes(runs, {}))["embeds"][0]["description"]
        self.assertLessEqual(len(text), 4096)
        self.assertRegex(text, r"… and \d+ more")
        self.assertTrue(text.rstrip().endswith("/checks)"), "the links are still there")

    def test_a_pull_request_from_a_fork_is_found_by_the_commit_that_was_checked(self):
        fork = {"number": 1, "head": {"sha": "b" * 40, "ref": "played", "repo": {"full_name": "me/d"}}}
        other = {"number": 2, "head": {"sha": "c" * 40, "ref": "x", "repo": {"full_name": "o/d"}}}
        run = {"id": 10, "head_sha": "b" * 40, "pull_requests": [], "created_at": "2026-12-07T00:25:40Z"}
        self.assertEqual(announce.pull_of(run, [other, fork]), fork)
        self.assertIsNone(announce.pull_of({**run, "head_sha": "d" * 40}, [other, fork]))
        # An earlier commit of the pull request, from its fork's branch
        earlier = {**run, "head_sha": "d" * 40, "head_branch": "played", "head_repository": {"full_name": "me/d"}}
        self.assertEqual(announce.pull_of(earlier, [other, fork]), fork)
        self.assertEqual(announce.pull_of({**run, "head_sha": "d" * 40, "pull_requests": [{"number": 2}]}, [other, fork]), other)

    def test_only_the_first_check_of_a_pull_request_is_announced(self):
        pull = {"head": {"sha": "b" * 40, "ref": "played", "repo": {"full_name": "me/d"}}}
        mine = {"head_branch": "played", "head_repository": {"full_name": "me/d"}}
        first = {**mine, "id": 10, "created_at": "2026-12-07T00:25:40Z"}
        later = {**mine, "id": 11, "created_at": "2026-12-07T00:27:06Z"}
        elsewhere = {"head_branch": "played", "head_repository": {"full_name": "you/d"}, "id": 9, "created_at": "2026-12-06T00:00:00Z"}
        self.assertTrue(announce.is_first(first, [later, first, elsewhere], pull))
        self.assertFalse(announce.is_first(later, [later, first], pull))


class Posting(unittest.TestCase):
    def post(self, webhook, **patch):
        with tempfile.TemporaryDirectory() as out:
            announce.write(Path(out), "message.json", {"embeds": []})
            said = io.StringIO()
            with mock.patch.dict(os.environ, {"DISCORD_WEBHOOK": webhook}), redirect_stdout(said), \
                    mock.patch("time.sleep"), mock.patch("urllib.request.urlopen", **patch) as opened:
                announce.cmd_post(out)
            return said.getvalue(), opened

    def test_no_webhook_is_not_a_failure(self):
        said, opened = self.post("")
        self.assertIn("nothing was sent", said)
        opened.assert_not_called()

    def test_another_address_is_refused(self):
        with self.assertRaises(SystemExit):
            self.post("https://example.org/api/webhooks/1/x")

    def test_an_error_never_shows_the_address(self):
        secret = "https://discord.com/api/webhooks/1/hidden"
        error = urllib.error.HTTPError(secret, 404, "Not Found", {}, None)
        with self.assertRaises(SystemExit) as raised:
            self.post(secret, side_effect=error)
        self.assertEqual(str(raised.exception), "Discord answered 404")

    def test_a_busy_discord_is_tried_again(self):
        secret = "https://discord.com/api/webhooks/1/hidden"
        busy = urllib.error.HTTPError(secret, 429, "Busy", {"Retry-After": "0.1"}, None)
        said, opened = self.post(secret, side_effect=[busy, mock.MagicMock()])
        self.assertIn("Sent.", said)
        self.assertEqual(opened.call_count, 2)


class RunnerRetry(unittest.TestCase):
    def test_runner_starvation_detection(self):
        ok = {"name": "release / Linux", "conclusion": "success", "runner_name": "ubuntu-1", "steps": [{"name": "build"}]}
        starved = {"name": "release / macOS", "conclusion": "cancelled", "runner_name": "", "steps": []}
        skipped = {"name": "release / Publish", "conclusion": "skipped", "runner_name": "", "steps": []}
        self.assertEqual(announce.runner_starved([ok, starved, skipped]), [starved])
        # A real build failure is never retried.
        broken = {"name": "release / macOS", "conclusion": "failure", "runner_name": "mac-1", "steps": [{"name": "build"}]}
        self.assertEqual(announce.runner_starved([ok, broken, skipped]), [])
        # A job cancelled after acquiring a runner (e.g. manual cancel) is never retried.
        manual = {"name": "release / Linux", "conclusion": "cancelled", "runner_name": "ubuntu-1", "steps": [{"name": "build"}]}
        self.assertEqual(announce.runner_starved([ok, manual, starved]), [])
        # Nothing succeeded (e.g. cancelled before any job ran) is never retried.
        self.assertEqual(announce.runner_starved([starved, skipped]), [])

    def test_retry_delay_grows_and_stops(self):
        d1 = announce.retry_delay(1, "emuforge/msemu", 100)
        d2 = announce.retry_delay(2, "emuforge/msemu", 100)
        d3 = announce.retry_delay(3, "emuforge/msemu", 100)
        self.assertTrue(120 <= d1 <= 210)
        self.assertTrue(300 <= d2 <= 420)
        self.assertTrue(600 <= d3 <= 780)
        self.assertIsNone(announce.retry_delay(4, "emuforge/msemu", 100))

    def test_cmd_retry_reruns_starved_jobs_with_backoff(self):
        run = {"id": 42, "conclusion": "failure", "run_attempt": 1}
        jobs = [
            {"name": "release / Linux", "conclusion": "success", "runner_name": "u1", "steps": [{"name": "x"}]},
            {"name": "release / macOS", "conclusion": "cancelled", "runner_name": "", "steps": []},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "gh_out"
            ok = subprocess.CompletedProcess([], 0, "", "")
            with mock.patch.dict(os.environ, {"GITHUB_OUTPUT": str(out)}), \
                    mock.patch.object(announce, "api", return_value=run), \
                    mock.patch.object(announce, "pages", return_value=jobs), \
                    mock.patch("time.sleep") as slept, \
                    mock.patch("subprocess.run", return_value=ok) as ran:
                announce.cmd_retry("emuforge/msemu", 42)
            slept.assert_called_once()
            ran.assert_called_once()
            self.assertIn("rerun-failed-jobs", ran.call_args.args[0][4])
            self.assertEqual(out.read_text(encoding="utf-8").strip(), "retried=true")

    def test_cmd_retry_falls_back_on_missing_permission(self):
        run = {"id": 42, "conclusion": "failure", "run_attempt": 1}
        jobs = [
            {"name": "release / Linux", "conclusion": "success", "runner_name": "u1", "steps": [{"name": "x"}]},
            {"name": "release / macOS", "conclusion": "cancelled", "runner_name": "", "steps": []},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "gh_out"
            denied = subprocess.CompletedProcess([], 1, "", "gh: Resource not accessible by integration (HTTP 403)")
            with mock.patch.dict(os.environ, {"GITHUB_OUTPUT": str(out)}), \
                    mock.patch.object(announce, "api", return_value=run), \
                    mock.patch.object(announce, "pages", return_value=jobs), \
                    mock.patch("time.sleep"), \
                    mock.patch("subprocess.run", return_value=denied):
                announce.cmd_retry("emuforge/msemu", 42)
            self.assertEqual(out.read_text(encoding="utf-8").strip(), "retried=false")

    def test_cmd_retry_skips_superseded_commit(self):
        run = {
            "id": 42,
            "conclusion": "cancelled",
            "run_attempt": 1,
            "head_branch": "main",
            "head_sha": "a" * 40,
        }
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "gh_out"
            with mock.patch.dict(os.environ, {"GITHUB_OUTPUT": str(out)}), \
                    mock.patch.object(announce, "api", return_value=run), \
                    mock.patch.object(announce, "maybe", return_value={"object": {"sha": "b" * 40}}), \
                    mock.patch.object(announce, "pages") as paged, \
                    mock.patch("subprocess.run") as ran:
                announce.cmd_retry("emuforge/ps1emu", 42)
            paged.assert_not_called()
            ran.assert_not_called()
            self.assertEqual(out.read_text(encoding="utf-8").strip(), "retried=false")

    def test_cmd_build_skips_cancelled_superseded_commit(self):
        run = {
            **RUN,
            "event": "push",
            "conclusion": "cancelled",
            "head_branch": "main",
            "head_sha": "a" * 40,
        }

        def fake_api(path):
            if path.endswith("/actions/runs/42"):
                return run
            if path == "repos/emuforge/ps1emu":
                return {"default_branch": "main"}
            raise AssertionError(f"unexpected api call: {path}")

        def fake_maybe(path):
            if "/releases/tags/" in path:
                return None
            if path.endswith("/git/ref/heads/main"):
                return {"object": {"sha": "b" * 40}}
            raise AssertionError(f"unexpected maybe call: {path}")

        with tempfile.TemporaryDirectory() as tmp:
            said = io.StringIO()
            with redirect_stdout(said), \
                    mock.patch.object(announce, "api", side_effect=fake_api), \
                    mock.patch.object(announce, "maybe", side_effect=fake_maybe), \
                    mock.patch.object(announce, "pages") as paged:
                announce.cmd_build("emuforge/ps1emu", 42, tmp)
            paged.assert_not_called()
            self.assertIn("newer commit was pushed", said.getvalue())
            self.assertFalse((Path(tmp) / "message.json").exists())
            self.assertFalse((Path(tmp) / "report.json").exists())

    def test_tagged_main_run_with_no_nightly_release_is_silent(self):
        run = {
            "id": 43,
            "event": "push",
            "head_branch": "main",
            "head_sha": "c" * 40,
            "conclusion": "success",
            "run_attempt": 1,
            "html_url": "https://example.invalid/runs/43",
            "created_at": "2026-12-15T12:00:00Z",
            "updated_at": "2026-12-15T12:02:00Z",
            "head_commit": {"message": "Bump forge pin for 0.1.0"},
        }

        def fake_api(path):
            if path.endswith("/actions/runs/43"):
                return run
            if path == "repos/emuforge/ps1emu":
                return {"default_branch": "main"}
            raise AssertionError(f"unexpected api call: {path}")

        def fake_maybe(path):
            if "/releases/tags/" in path:
                return None
            if path.endswith("/git/matching-refs/tags"):
                return [{"ref": "refs/tags/0.1.0", "object": {"type": "tag", "sha": "d" * 40}}]
            if path.endswith(f"/git/tags/{'d' * 40}"):
                return {"object": {"type": "commit", "sha": "c" * 40}}
            raise AssertionError(f"unexpected maybe call: {path}")

        with tempfile.TemporaryDirectory() as tmp:
            said = io.StringIO()
            with redirect_stdout(said), \
                    mock.patch.object(announce, "api", side_effect=fake_api), \
                    mock.patch.object(announce, "maybe", side_effect=fake_maybe), \
                    mock.patch.object(announce, "pages") as paged:
                announce.cmd_build("emuforge/ps1emu", 43, tmp)
            paged.assert_not_called()
            self.assertIn("version tag release", said.getvalue())
            self.assertFalse((Path(tmp) / "message.json").exists())
            self.assertFalse((Path(tmp) / "report.json").exists())


if __name__ == "__main__":
    unittest.main()
