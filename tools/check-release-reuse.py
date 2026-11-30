#!/usr/bin/env python3
"""Check whether a failed Release run's verified distribution can be reused."""

import argparse
import json
import re
import sys
from pathlib import Path


REASON = "release reuse validation failed"
WORKFLOW = ".github/workflows/release.yml"
PUBLICATION_JOB = "Publish immutable Public Beta"
MATRIX_PREFIX = "Verify and package the Rust distribution / package ("
PLATFORM_JOBS = {
    "win-x64": f"{MATRIX_PREFIX}win-x64, windows-2025, x86_64-pc-windows-msvc)",
    "win-arm64": f"{MATRIX_PREFIX}win-arm64, windows-11-arm, aarch64-pc-windows-msvc)",
    "osx-x64": f"{MATRIX_PREFIX}osx-x64, macos-15-intel, x86_64-apple-darwin)",
    "osx-arm64": f"{MATRIX_PREFIX}osx-arm64, macos-15, aarch64-apple-darwin)",
    "linux-x64": f"{MATRIX_PREFIX}linux-x64, ubuntu-24.04, x86_64-unknown-linux-gnu)",
    "linux-arm64": f"{MATRIX_PREFIX}linux-arm64, ubuntu-24.04-arm, aarch64-unknown-linux-gnu)",
}
ARTIFACT_NAMES = {rid: f"rust-package-{rid}" for rid in PLATFORM_JOBS}


def object_value(value):
    if not isinstance(value, dict):
        raise ValueError
    return value


def object_rows(document, key):
    values = object_value(document).get(key)
    if not isinstance(values, list) or any(not isinstance(row, dict) for row in values):
        raise ValueError
    return values


def completed_entry(rows, name, conclusion):
    matches = [row for row in rows if row.get("name") == name]
    if len(matches) != 1 or matches[0].get("status") != "completed" or matches[0].get("conclusion") != conclusion:
        raise ValueError
    return matches[0]


def check_run(run, run_id, repo, tag, commit):
    run = object_value(run)
    if (
        type(run.get("id")) is not int
        or run["id"] != run_id
        or run.get("status") != "completed"
        or run.get("conclusion") != "failure"
        or run.get("event") != "push"
        or run.get("path") not in (WORKFLOW, f"{WORKFLOW}@refs/tags/{tag}")
        or run.get("head_branch") != tag
        or run.get("head_sha") != commit
    ):
        raise ValueError
    for key in ("repository", "head_repository"):
        name = object_value(run.get(key)).get("full_name")
        if not isinstance(name, str) or name.casefold() != repo.casefold():
            raise ValueError


def check_artifacts(report, run_id):
    names = []
    for row in object_rows(report, "artifacts"):
        name = row.get("name")
        size = row.get("size_in_bytes")
        if not isinstance(name, str) or row.get("expired") is not False or type(size) is not int or size <= 0:
            raise ValueError
        if "workflow_run" in row:
            origin = object_value(row["workflow_run"]).get("id")
            if type(origin) is not int or origin != run_id:
                raise ValueError
        names.append(name)
    expected = set(ARTIFACT_NAMES.values())
    if len(names) != len(expected) or set(names) != expected:
        raise ValueError


def validate(run, jobs, artifacts, run_id, repo, tag, commit):
    if (
        re.fullmatch(r"[1-9][0-9]{0,19}", run_id) is None
        or re.fullmatch(r"[A-Za-z0-9._-]+/[A-Za-z0-9._-]+", repo) is None
        or re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag) is None
        or re.fullmatch(r"[0-9a-f]{40}", commit) is None
    ):
        raise ValueError
    number = int(run_id)
    check_run(run, number, repo, tag, commit)
    rows = object_rows(jobs, "jobs")
    for required in ("history-secrets / scan", "Required CI and release preflight", *PLATFORM_JOBS.values()):
        completed_entry(rows, required, "success")
    publication = completed_entry(rows, PUBLICATION_JOB, "failure")
    steps = object_rows(publication, "steps")
    completed_entry(steps, "Attest build provenance", "success")
    completed_entry(steps, "Attest release SBOM", "failure")
    check_artifacts(artifacts, number)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for field in ("run", "jobs", "artifacts"):
        parser.add_argument(f"--{field}", required=True, type=Path)
    for field in ("run-id", "repo", "tag", "commit"):
        parser.add_argument(f"--{field}", required=True)
    args = parser.parse_args(argv)

    try:
        evidence = [json.loads(path.read_text(encoding="utf-8")) for path in (args.run, args.jobs, args.artifacts)]
        validate(*evidence, args.run_id, args.repo, args.tag, args.commit)
    except (OSError, ValueError):
        print(REASON, file=sys.stderr)
        return 1
    print("release artifacts are reusable")
    return 0


if __name__ == "__main__":
    sys.exit(main())
