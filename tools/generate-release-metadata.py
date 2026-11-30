#!/usr/bin/env python3
"""Generate artifact-linked CycloneDX metadata, provenance, and checksums."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote
from uuid import uuid4


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def cargo_components(locks: list[Path]) -> list[dict]:
    if not locks:
        return []
    import tomllib

    registry_sources = {
        "registry+https://github.com/rust-lang/crates.io-index",
        "registry+https://index.crates.io/",
    }
    components: dict[str, dict] = {}
    for path in locks:
        with path.open("rb") as stream:
            lock = tomllib.load(stream)
        for package in lock.get("package", []):
            source = package.get("source")
            if source is None:
                continue
            name = package.get("name", "")
            version = package.get("version", "")
            checksum = package.get("checksum", "")
            if (
                not all(isinstance(value, str) for value in (source, name, version, checksum))
                or source not in registry_sources
                or not re.fullmatch(r"[A-Za-z0-9_-]+", name)
                or not re.fullmatch(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?", version)
                or not re.fullmatch(r"[0-9a-fA-F]{64}", checksum)
            ):
                raise SystemExit(f"unsupported or invalid Cargo package entry in {path}")
            purl = f"pkg:cargo/{name}@{quote(version, safe='')}"
            component = {
                "type": "library",
                "name": name,
                "version": version,
                "purl": purl,
                "bom-ref": purl,
                "hashes": [{"alg": "SHA-256", "content": checksum.lower()}],
            }
            if purl in components and components[purl] != component:
                raise SystemExit(f"Cargo lockfiles disagree about the checksum for {purl}")
            components[purl] = component
    return [components[purl] for purl in sorted(components)]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--rid", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--source-sbom", type=Path)
    parser.add_argument("--cargo-lock", type=Path, action="append", default=[])
    parser.add_argument("--provenance-name", default="ARTIFACT-PROVENANCE.json")
    parser.add_argument("--checksums-name", default="BINARY-SHA256SUMS")
    parser.add_argument("--sbom-name", default="sbom.cdx.json")
    args = parser.parse_args()
    if not args.source_sbom and not args.cargo_lock:
        parser.error("provide --source-sbom or --cargo-lock")

    root = args.root.resolve()
    if not root.is_dir():
        raise SystemExit(f"artifact root is not a directory: {root}")

    excluded = {args.provenance_name, args.checksums_name, args.sbom_name}
    records = []
    for path in sorted(item for item in root.rglob("*") if item.is_file()):
        relative = path.relative_to(root).as_posix()
        if relative in excluded:
            continue
        records.append(
            {
                "path": relative,
                "size": path.stat().st_size,
                "sha256": sha256(path),
            }
        )

    if args.source_sbom:
        with args.source_sbom.open("r", encoding="utf-8") as stream:
            sbom = json.load(stream)
    else:
        sbom = {"bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1}
    if "serialNumber" not in sbom:
        sbom["serialNumber"] = uuid4().urn
    metadata = sbom.setdefault("metadata", {})
    properties = metadata.setdefault("properties", [])
    properties.extend(
        [
            {"name": "docredock:runtime-identifier", "value": args.rid},
            {"name": "docredock:source-commit", "value": args.commit},
            {"name": "docredock:artifact-file-count", "value": str(len(records))},
        ]
    )
    components = sbom.setdefault("components", [])
    known_refs = {item.get("bom-ref") for item in components}
    for component in cargo_components(args.cargo_lock):
        reference = component["bom-ref"]
        if reference in known_refs:
            existing = next(item for item in components if item.get("bom-ref") == reference)
            if existing.get("hashes") != component["hashes"]:
                raise SystemExit(f"source SBOM and Cargo lockfiles disagree for {reference}")
        else:
            components.append(component)
            known_refs.add(reference)
    for record in records:
        bom_ref = f"file:{args.rid}:{record['sha256']}:{record['path']}"
        if bom_ref in known_refs:
            continue
        components.append(
            {
                "type": "file",
                "name": record["path"],
                "version": args.commit[:12],
                "bom-ref": bom_ref,
                "hashes": [{"alg": "SHA-256", "content": record["sha256"]}],
                "properties": [
                    {"name": "docredock:runtime-identifier", "value": args.rid},
                    {"name": "docredock:size-bytes", "value": str(record["size"])},
                ],
            }
        )

    sbom_path = root / args.sbom_name
    sbom_path.write_text(
        json.dumps(sbom, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    sbom_record = {
        "path": args.sbom_name,
        "size": sbom_path.stat().st_size,
        "sha256": sha256(sbom_path),
    }
    records.append(sbom_record)
    records.sort(key=lambda item: item["path"])

    provenance = {
        "schema": "https://docredock.app/schemas/artifact-provenance/v1",
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "runtime_identifier": args.rid,
        "source_commit": args.commit,
        "github_repository": os.environ.get("GITHUB_REPOSITORY"),
        "github_run_id": os.environ.get("GITHUB_RUN_ID"),
        "github_run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT"),
        "sbom": sbom_record,
        "files": records,
    }
    provenance_path = root / args.provenance_name
    provenance_path.write_text(
        json.dumps(provenance, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    records.append(
        {
            "path": args.provenance_name,
            "size": provenance_path.stat().st_size,
            "sha256": sha256(provenance_path),
        }
    )

    checksum_path = root / args.checksums_name
    checksum_path.write_text(
        "".join(f"{item['sha256']}  {item['path']}\n" for item in sorted(records, key=lambda item: item["path"])),
        encoding="utf-8",
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
