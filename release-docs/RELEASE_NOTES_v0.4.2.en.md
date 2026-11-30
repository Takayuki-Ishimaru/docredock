# DocRedock v0.4.2 Public Beta

[日本語](RELEASE_NOTES_v0.4.2.md)

This release ships the Rust desktop app, CLI, and MCP server for Windows, macOS, and Linux on both x64 and ARM64.

## Conversion and review

- `--content-policy complete` includes supported hidden content and reports when the output needs review.
- Word can display tracked changes, show the final text, or reject documents with tracked changes. Including deleted content in a sanitized export requires explicit consent.
- Office and PDF diagram extraction uses native connections and geometry. Excel's `--split-sheets` creates a review folder with Markdown and HTML for each sheet and a conversion report.

See `SIGNING-STATUS.json` inside each archive for its signing and notarization status. [User guide](../docs/en/user-guide.md)
