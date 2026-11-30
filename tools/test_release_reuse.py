#!/usr/bin/env python3
"""Offline unit tests for check-release-reuse.py using canned REST payloads."""

import importlib.util
import io
import json
import contextlib
import os
import tempfile
import unittest

_MODULE_PATH = os.path.join(os.path.dirname(__file__), "check-release-reuse.py")
_spec = importlib.util.spec_from_file_location("check_release_reuse", _MODULE_PATH)
checker = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(checker)

RUN_ID = 1234567890
REPO = "Example/DocRedock"
TAG = "v0.4.2"
COMMIT = "ab" * 20


def make_run(**overrides):
    run = {
        "id": RUN_ID,
        "status": "completed",
        "conclusion": "failure",
        "event": "push",
        "path": f".github/workflows/release.yml@refs/tags/{TAG}",
        "head_branch": TAG,
        "head_sha": COMMIT,
        "repository": {"full_name": REPO},
        "head_repository": {"full_name": REPO.lower()},
    }
    run.update(overrides)
    return run


def make_jobs(**overrides):
    jobs = {
        "jobs": [
            {"name": "history-secrets / scan", "status": "completed", "conclusion": "success"},
            {"name": "Required CI and release preflight", "status": "completed", "conclusion": "success"},
        ]
    }
    for expected in checker.PLATFORM_JOBS.values():
        jobs["jobs"].append({"name": expected, "status": "completed", "conclusion": "success"})
    jobs["jobs"].append(
        {
            "name": "Publish immutable Public Beta",
            "status": "completed",
            "conclusion": "failure",
            "steps": [
                {"name": "Check out tagged source", "status": "completed", "conclusion": "success"},
                {"name": "Download packages", "status": "completed", "conclusion": "success"},
                {"name": "Generate release SBOM, provenance, and checksums", "status": "completed", "conclusion": "success"},
                {"name": "Attest build provenance", "status": "completed", "conclusion": "success"},
                {"name": "Attest release SBOM", "status": "completed", "conclusion": "failure"},
            ],
        }
    )
    jobs.update(overrides)
    return jobs


def make_artifacts(**overrides):
    artifacts = {
        "artifacts": [
            {
                "name": name,
                "expired": False,
                "size_in_bytes": 1024,
                "workflow_run": {"id": RUN_ID},
            }
            for name in sorted(checker.ARTIFACT_NAMES.values())
        ]
    }
    artifacts.update(overrides)
    return artifacts


def run_cli(run, jobs, artifacts, run_id=str(RUN_ID), repo=REPO, tag=TAG, commit=COMMIT):
    with tempfile.TemporaryDirectory() as tmp:
        paths = {}
        for key, payload in (("run", run), ("jobs", jobs), ("artifacts", artifacts)):
            paths[key] = os.path.join(tmp, f"{key}.json")
            if isinstance(payload, str):
                with open(paths[key], "w", encoding="utf-8") as handle:
                    handle.write(payload)
            else:
                with open(paths[key], "w", encoding="utf-8") as handle:
                    json.dump(payload, handle)
        argv = [
            "--run", paths["run"],
            "--jobs", paths["jobs"],
            "--artifacts", paths["artifacts"],
            "--run-id", run_id,
            "--repo", repo,
            "--tag", tag,
            "--commit", commit,
        ]
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code = checker.main(argv)
        return code, err.getvalue()


class CheckerTests(unittest.TestCase):
    def test_happy_path(self):
        code, err = run_cli(make_run(), make_jobs(), make_artifacts())
        self.assertEqual(code, 0)
        self.assertEqual(err, "")

    def test_happy_path_without_tag_suffix(self):
        code, _ = run_cli(make_run(path=".github/workflows/release.yml"), make_jobs(), make_artifacts())
        self.assertEqual(code, 0)

    def test_bad_source_repository(self):
        for key in ("repository", "head_repository"):
            run = make_run()
            run[key] = {"full_name": "someone-else/DocRedock"}
            code, err = run_cli(run, make_jobs(), make_artifacts())
            self.assertEqual(code, 1, key)
            self.assertEqual(err, checker.REASON + "\n")

    def test_wrong_workflow_path(self):
        for path in (
            ".github/workflows/other.yml",
            f".github/workflows/release.yml@refs/tags/v9.9.9",
            f".github/workflows/release.yml@refs/heads/main",
        ):
            code, _ = run_cli(make_run(path=path), make_jobs(), make_artifacts())
            self.assertEqual(code, 1, path)

    def test_wrong_ref_or_commit_or_run_id(self):
        for overrides in (
            {"head_branch": "v0.0.1"},
            {"head_sha": "cd" * 20},
            {"id": RUN_ID + 1},
            {"id": float(RUN_ID)},
            {"status": "in_progress"},
            {"conclusion": "success"},
            {"event": "workflow_dispatch"},
        ):
            code, _ = run_cli(make_run(**overrides), make_jobs(), make_artifacts())
            self.assertEqual(code, 1, overrides)

    def _jobs_without(self, name):
        jobs = make_jobs()
        jobs["jobs"] = [j for j in jobs["jobs"] if j["name"] != name]
        return jobs

    def test_failed_platform(self):
        jobs = make_jobs()
        for job in jobs["jobs"]:
            if job["name"] == checker.PLATFORM_JOBS["osx-arm64"]:
                job["conclusion"] = "failure"
        code, _ = run_cli(make_run(), jobs, make_artifacts())
        self.assertEqual(code, 1)

    def test_missing_platform(self):
        code, _ = run_cli(make_run(), self._jobs_without(checker.PLATFORM_JOBS["linux-arm64"]), make_artifacts())
        self.assertEqual(code, 1)

    def test_duplicate_platform_with_a_failed_copy(self):
        jobs = make_jobs()
        duplicate = jobs["jobs"][3].copy()
        duplicate["conclusion"] = "failure"
        jobs["jobs"].append(duplicate)
        code, _ = run_cli(make_run(), jobs, make_artifacts())
        self.assertEqual(code, 1)

    def test_missing_preflight_or_history_job(self):
        for name in ("Required CI and release preflight", "history-secrets / scan"):
            code, _ = run_cli(make_run(), self._jobs_without(name), make_artifacts())
            self.assertEqual(code, 1, name)

    def test_duplicate_platform(self):
        jobs = make_jobs()
        dup = dict(jobs["jobs"][3])
        jobs["jobs"].append(dup)
        code, _ = run_cli(make_run(), jobs, make_artifacts())
        self.assertEqual(code, 1)

    def test_failed_earlier_publication_stage(self):
        jobs = make_jobs()
        for job in jobs["jobs"]:
            if job["name"] == checker.PUBLICATION_JOB:
                for step in job["steps"]:
                    if step["name"] == "Download packages":
                        step["conclusion"] = "failure"
                    if step["name"] == "Attest build provenance":
                        step["status"] = "pending"
                        step.pop("conclusion")
        code, _ = run_cli(make_run(), jobs, make_artifacts())
        self.assertEqual(code, 1)

    def test_publication_job_succeeded(self):
        jobs = make_jobs()
        for job in jobs["jobs"]:
            if job["name"] == checker.PUBLICATION_JOB:
                job["conclusion"] = "success"
        code, _ = run_cli(make_run(), jobs, make_artifacts())
        self.assertEqual(code, 1)

    def test_sbom_step_not_failed(self):
        jobs = make_jobs()
        for job in jobs["jobs"]:
            if job["name"] == checker.PUBLICATION_JOB:
                for step in job["steps"]:
                    if step["name"] == "Attest release SBOM":
                        step["conclusion"] = "success"
        code, _ = run_cli(make_run(), jobs, make_artifacts())
        self.assertEqual(code, 1)

    def test_wrong_artifact_content(self):
        for mutate in (
            lambda a: a["artifacts"][0].update({"expired": True}),
            lambda a: a["artifacts"][0].update({"size_in_bytes": 0}),
            lambda a: a["artifacts"][0].update({"size_in_bytes": True}),
            lambda a: a["artifacts"][0]["workflow_run"].update({"id": float(RUN_ID)}),
            lambda a: a["artifacts"].pop(),
            lambda a: a["artifacts"].append(dict(a["artifacts"][0])),
            lambda a: a["artifacts"].append({"name": "rust-package-extra", "expired": False, "size_in_bytes": 5}),
            lambda a: a["artifacts"][0]["workflow_run"].update({"id": RUN_ID + 1}),
        ):
            artifacts = make_artifacts()
            mutate(artifacts)
            code, _ = run_cli(make_run(), make_jobs(), artifacts)
            self.assertEqual(code, 1)

    def test_invalid_cli_inputs(self):
        good = (make_run(), make_jobs(), make_artifacts())
        for kwargs in (
            {"run_id": "0"},
            {"run_id": "-5"},
            {"run_id": "abc"},
            {"run_id": "1e9"},
            {"run_id": "\u00b2"},
            {"run_id": "1" * 21},
            {"repo": "justname"},
            {"repo": "a/b/c"},
            {"tag": "0.4.2"},
            {"tag": "v0.4"},
            {"tag": "V0.4.2"},
            {"commit": "AB" * 20},
            {"commit": "abc"},
            {"commit": "ab" * 19},
            {"tag": TAG + "\n"},
            {"repo": REPO + "\n"},
            {"commit": COMMIT + "\n"},
        ):
            args = {"run_id": str(RUN_ID), "repo": REPO, "tag": TAG, "commit": COMMIT}
            args.update(kwargs)
            code, err = run_cli(*good, **args)
            self.assertEqual(code, 1, kwargs)
            self.assertEqual(err, checker.REASON + "\n")

    def test_malformed_json_and_shapes(self):
        good = (make_jobs(), make_artifacts())
        for payload in ("{", "[1,2", '"run"', ""):
            code, err = run_cli(payload, *good)
            self.assertEqual(code, 1, payload)
            self.assertEqual(err, checker.REASON + "\n")
        for inputs in (
            (make_run(), {"jobs": "notalist"}, make_artifacts()),
            (make_run(), make_jobs(), {"artifacts": [None]}),
        ):
            code, err = run_cli(*inputs)
            self.assertEqual(code, 1)
            self.assertEqual(err, checker.REASON + "\n")

    def test_reason_leaks_nothing(self):
        run = make_run()
        run["head_sha"] = "ff" * 20
        code, err = run_cli(run, make_jobs(), make_artifacts())
        self.assertEqual(code, 1)
        self.assertNotIn(COMMIT, err)
        self.assertNotIn("/", err.rstrip("\n"))
        self.assertNotIn(tempfile.gettempdir(), err)


if __name__ == "__main__":
    unittest.main()
