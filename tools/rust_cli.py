"""Resolve the native DocRedock executable for local QA runners."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path


class CliResolutionError(RuntimeError):
    pass


def _executable(candidate: str | Path, source: str) -> Path:
    try:
        path = Path(candidate).expanduser().resolve()
        if path.is_file() and os.access(path, os.X_OK):
            return path
    except (ValueError, OSError, RuntimeError) as error:
        raise CliResolutionError(f"Could not open the {source} path: {error}") from error
    raise CliResolutionError(f"The {source} path is not an executable file: {candidate}")


def resolve_cli(cli: str | None, *, repo_root: Path) -> Path:
    if cli is not None:
        return _executable(cli, "--cli")
    cargo = os.environ.get("CARGO") or shutil.which("cargo")
    if cargo is None:
        raise CliResolutionError("Cargo was not found. Install Rust or pass --cli PATH.")
    command = [
        cargo, "build", "--locked", "--release", "--features", "release-cli", "--bin", "docredock-rust",
        "--manifest-path", str(repo_root / "src" / "DocRedock.App" / "Cargo.toml"),
        "--message-format=json-render-diagnostics",
    ]
    try:
        result = subprocess.run(
            command, cwd=repo_root, capture_output=True, encoding="utf-8", errors="replace", timeout=600,
        )
    except subprocess.TimeoutExpired as error:
        raise CliResolutionError("The Rust CLI build timed out. Build it first or pass --cli PATH.") from error
    except OSError as error:
        raise CliResolutionError(f"Could not launch Cargo: {error}") from error
    if result.returncode:
        details = result.stderr.strip()[-2400:]
        raise CliResolutionError(f"The Rust CLI build exited with {result.returncode}. {details}".rstrip())

    for line in result.stdout.splitlines():
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(message, dict) or message.get("reason") != "compiler-artifact":
            continue
        target = message.get("target")
        executable = message.get("executable")
        if (isinstance(target, dict) and target.get("name") == "docredock-rust"
                and target.get("kind") == ["bin"] and isinstance(executable, str) and executable):
            return _executable(repo_root / executable, "Cargo artifact")
    raise CliResolutionError("Cargo did not report a docredock-rust executable. Pass --cli PATH.")
