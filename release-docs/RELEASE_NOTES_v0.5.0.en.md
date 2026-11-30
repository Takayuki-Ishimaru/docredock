# DocRedock v0.5.0 Public Beta

[日本語](RELEASE_NOTES_v0.5.0.md)

The DocRedock desktop app, CLI, and MCP server now ship as Rust binaries. You can run the distributed binaries without installing Node.js or .NET.

## Conversion and review

- **Office diagrams and charts.** Readable HTML better preserves Word and PowerPoint charts with saved data and labels in grouped PowerPoint shapes. Supported Excel and PowerPoint diagrams retain arrow direction, labels, and sequence order.
- **Review Excel by sheet.** Use `--split-sheets` to keep per-sheet Markdown, Readable HTML, and the conversion report together.
- **Visible PDF content.** Exports of visible content more reliably exclude hidden text and text outside the visible area. The desktop app opens PDFs by default. Use `--allow-pdf` in the CLI or `allow_pdf: true` in MCP.
- **Review before sharing.** `--content-policy complete` includes supported hidden content and signals when the output needs review. Use `--revisions final` to exclude deleted Word text. Including deleted text in a sanitized export requires explicit permission.

## Compatibility and limitations

Readable Markdown and HTML are for reading and sharing. Office round-trip editing and new document generation remain experimental. Charts use data saved in the document. Check the original when you need exact layout or values. OCR availability depends on your environment.

## Downloads and upgrades

Choose your operating system and CPU on [GitHub Releases](https://github.com/Takayuki-Ishimaru/docredock/releases). Verify the archive against `SHA256SUMS` before extracting it. Close DocRedock before replacing an existing installation.

| OS | CPU | File |
| --- | --- | --- |
| Windows | Intel / AMD 64-bit | `DocRedock-v0.5.0-win-x64.zip` |
| Windows | Arm64 | `DocRedock-v0.5.0-win-arm64.zip` |
| macOS | Intel | `DocRedock-v0.5.0-osx-x64.zip` |
| macOS | Apple Silicon | `DocRedock-v0.5.0-osx-arm64.zip` |
| Linux | Intel / AMD 64-bit | `DocRedock-v0.5.0-linux-x64.tar.gz` |
| Linux | Arm64 | `DocRedock-v0.5.0-linux-arm64.tar.gz` |

Each archive includes launch instructions in `QUICKSTART.en.md` and signing and notarization details in `SIGNING-STATUS.json`.

[User guide](../docs/en/user-guide.md) · [Supported features](../docs/en/supported-features.md) · [Security and privacy](../docs/en/security-and-privacy.md)
