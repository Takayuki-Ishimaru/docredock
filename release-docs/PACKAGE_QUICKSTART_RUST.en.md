# DocRedock Rust Package Quick Start

This package contains the Rust CLI, MCP server, and desktop app. [日本語](QUICKSTART.ja.md)

Run the examples from the extracted folder. In Windows PowerShell, use `.\docredock.cmd` in place of `./docredock`.

```sh
./docredock --version
```

## Launch

- On Windows, open `DocRedock.exe` and use `docredock.cmd` for the CLI.
- On macOS, open `DocRedock.app` and use `./docredock` in a terminal.
- On Linux, open `./DocRedock` after extraction and use `./docredock` for the CLI. Run `./install.sh` to install for your user and `./uninstall.sh` to remove it. The default prefix is `$HOME/.local`.

## Export

The CLI exports Readable Markdown by default.

```sh
./docredock export input.xlsx --content-policy visible --output input.md
./docredock export report.xlsx --format html --content-policy visible
./docredock export input.docx --ai-package zip --output-dir output
```

An AI package contains Markdown, parts with source locations, a review report, and a manifest with verification hashes. You can read a folder or ZIP package with the bundled Python reader. [Python reader](docs/examples/ai_package_reader.py) · [AI package format](docs/reference/ai-package.md)

## PDF input

Use `--allow-pdf` to include PDF input in a CLI command. The desktop accepts PDFs by default.

```sh
./docredock export report.pdf --allow-pdf --output-dir output
```

## Use with AI assistants (MCP)

Run the MCP server with `./docredock mcp`. Configure Claude Code, GitHub Copilot, and Codex in the desktop's AI integration panel or with `./docredock agents install`. Restart the assistant after configuring it. Use `./docredock agents uninstall` to remove the integration.

## Build from source

Building the CLI requires Rust 1.92 or later and the desktop requires Rust 1.95 or later. From the source checkout, package the distribution with the native Rust toolchain and Python installed.

```sh
sh tools/publish-rust.sh NEW_OUTPUT_DIRECTORY
```

## Published release references

- [User guide](docs/en/user-guide.md)
- [Supported features](docs/en/supported-features.md)
- [Format capability matrix](docs/FORMAT_CAPABILITY_MATRIX.md)
- [Revision defaults](docs/reference/revision-defaults.md)
- [Security and privacy](docs/en/security-and-privacy.md)
- The bilingual notes for the packaged version are in `release-docs/`.
