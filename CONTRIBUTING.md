# Contributing to DocRedock

Thank you for helping improve DocRedock. This file is for contributors; end-user instructions live in the [English user guide](docs/en/user-guide.md) and [Japanese user guide](docs/ja/user-guide.md).

## Prerequisites

Use the current stable Rust toolchain. The Desktop crate declares Rust 1.95 as its minimum. Pass `--locked` so local and CI builds use the committed Cargo.lock files. On Linux, install the same desktop, font and OCR packages as CI with `sudo apt-get install -y libegl-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-0 libxcursor1 libxi6 xvfb fonts-ipafont-gothic tesseract-ocr tesseract-ocr-jpn tesseract-ocr-eng`.

## Build and test

    cargo test --locked --manifest-path src/DocRedock.App/Cargo.toml
    cargo test --locked --manifest-path src/DocRedock.Native/Cargo.toml
    cargo test --locked --manifest-path src/DocRedock.Worker/Cargo.toml
    cargo test --locked --manifest-path src/DocRedock.Desktop/Cargo.toml
    cargo build --locked --release --manifest-path src/DocRedock.App/Cargo.toml --features release-cli
    cargo run --locked --release --manifest-path tools/LicenseAudit/Cargo.toml -- --root . --output artifacts

The default license audit checks source metadata against `licenses/allowlist.json` and writes a CycloneDX SBOM under `artifacts/`. Use `--cargo-distribution` for the separate distribution dependency audit.

### Keeping local verification light

Set `CARGO_TARGET_DIR` to a shared directory such as `artifacts/rust-ci/target` before building. The crates can then reuse the build cache. Conversion QA uses one Rust executable for all exports.

    python3 tools/conversion-qa/run.py --all --require-ocr

## Run locally

Run the desktop in a graphical session. On Linux, `xvfb-run` can provide a display for a headless smoke test.

    cargo run --locked --manifest-path src/DocRedock.Desktop/Cargo.toml

This command exports the workbook as readable Markdown.

    cargo run --locked --manifest-path src/DocRedock.App/Cargo.toml --features release-cli -- export input.xlsx --output input.md --ocr off

The codebase also contains experimental CLI PDF, round-trip, restore, and render paths. Their presence does not make them supported in the current Public Beta; CLI access requires `DOCREDOCK_ENABLE_EXPERIMENTAL=1`. The desktop GUI accepts PDF input by default, while PDF OCR still needs configured providers. See the [release support table](docs/en/supported-features.md).

## Project areas

- `src/DocRedock.App` contains the format adapters, document graph, Markdown and round-trip workflows, CLI, and MCP server.
- `src/DocRedock.Desktop` contains the native Rust GUI and review screens.
- `src/DocRedock.Native` contains shared parsing, layout, and rendering primitives.
- `src/DocRedock.Worker` contains the conversion worker.
- schemas/: public data contracts
- Rust tests live alongside each crate. Shared corpus fixtures remain in `tests/DocRedock.Tests/Fixtures`.
- tools/: build, audit, publication, and verification utilities

## Documentation rules

Keep each document focused on one audience:

- docs/ja and docs/en: current end-user guidance
- docs/reference and stable format specifications: implementation and format reference
- release-docs: versioned release notes and maintainer publication policy
- historical implementation plans: clearly marked as historical

Do not describe an implemented capability as supported unless it is also listed as supported in the current release support table. Introduce public terms before internal names, for example “Readable Markdown (readable).”

## Pull requests

- Keep changes scoped and include tests for behavior changes.
- Preserve unsupported or unknown Office structure instead of silently flattening it.
- Never commit customer documents, local conversion output, credentials, or generated release artifacts.
- Run the build, test, and license-audit commands relevant to the change.
- Update both Japanese and English user documentation when public behavior changes.

## Releases

Release packaging, checksums, SBOM/provenance, signing status, and publication validation are maintainer responsibilities. See the [publication scope](release-docs/PUBLICATION_SCOPE.en.md) and [release checklist](release-docs/RELEASE_CHECKLIST.en.md). Creating a local build does not publish it.
