# DocRedock release documentation

[日本語](README.md) | English

Versioned release notes and version-independent publication procedures. The user-facing entry point is [README.md](../README.md).

## Latest release

### v0.5.0 Public Beta

- [v0.5.0 release notes](RELEASE_NOTES_v0.5.0.en.md)
- Switched the desktop app, CLI, and MCP server to Rust and improved Office diagram and PDF text conversion.

## Published releases

### v0.4.1 Public Beta

- [v0.4.1 release notes](RELEASE_NOTES_v0.4.1.en.md)
- Improved Office layouts in HTML, added Excel review folders, and updated AI source inspection.

### v0.4.0 Public Beta

- [v0.4.0 release notes](RELEASE_NOTES_v0.4.0.en.md)
- [Conversion comparison and HTML research](CONVERSION_REPORT_v0.4.0.en.md)
- Added Readable HTML and let AI assistants inspect specific parts of an original document. Improved Office diagram and PDF conversion.

### v0.3.12 Public Beta

- [v0.3.12 release notes](RELEASE_NOTES_v0.3.12.en.md)
- Improved CLI and OCR diagnostics, Excel recalculation warnings, search, and MCP sources

### v0.3.11 Public Beta

- [v0.3.11 release notes](RELEASE_NOTES_v0.3.11.en.md)
- Improve PDF and Office conversion, AI package splitting, and search
- Add local conversion and package review from MCP clients

### v0.3.10 Public Beta

- [v0.3.10 release notes](RELEASE_NOTES_v0.3.10.en.md)
- Improve PDF reading order and source review, Office tables and charts
- Add CLI batch conversion and clarify review before sharing

### v0.3.9 Public Beta

- [v0.3.9 release notes](RELEASE_NOTES_v0.3.9.en.md)
- Improve PDF reading order, paragraphs, merged cells and table continuation
- Preserve Word code and chart values; improve CLI/GUI operation and token estimates

### v0.3.8 Public Beta

- [v0.3.8 release notes](RELEASE_NOTES_v0.3.8.en.md)
- Expose stored token estimates and multipliers in AI-package reads and searches
- Bound OCR input reads and improve OCR/Mermaid timeout and cancellation handling

### v0.3.7 Public Beta

- [v0.3.7 release notes](RELEASE_NOTES_v0.3.7.en.md)
- Fix PDF table markers taking diagram labels
- Show revision-sharing review in export summaries
- Add a heuristic token-estimate multiplier to CLI/API AI-package export

### v0.3.6 Public Beta

- [v0.3.6 release notes](RELEASE_NOTES_v0.3.6.en.md)
- Improve protection of existing Markdown and image folders during failed, cancelled, and concurrent exports
- Reject replacing output folders containing input documents and improve GUI name collision handling
- Fix interference between revision settings in concurrent Word conversions

### v0.3.5 Public Beta

- [v0.3.5 release notes](RELEASE_NOTES_v0.3.5.en.md)
- Preserve surviving Word table and overlay text after cell deletion; require source comparison when columns are uncertain
- Add verified review-report retrieval and optional hidden-content review
- Improve GUI review status, package switching and CLI single-part reading

### v0.3.4 Public Beta

- [v0.3.4 release notes](RELEASE_NOTES_v0.3.4.en.md)
- Search and read AI packages in the GUI/CLI after verification and review
- Show part-size estimates and actual results
- Choose Word revision output; add sharing review in report schema 1.2

### v0.3.3 Public Beta

- [v0.3.3 release notes](RELEASE_NOTES_v0.3.3.en.md)
- Improved Office/PDF underlines, strikethroughs, text and reading order
- Added Word revision display, Excel conditional strikethrough and review-required exit options
- Tightened AI-package reading and repeated table context; updated manifest to schema 2.2

### v0.3.2 Public Beta

- [v0.3.2 release notes](RELEASE_NOTES_v0.3.2.en.md)
- Improved Excel table boundaries, headings and conversion review guidance
- Added optional row blocks for large Excel tables in AI packages
- Updated to manifest schema 2.1 and report schema 1.1; release notes describe compatibility and limitations

### v0.3.1 Public Beta

- [v0.3.1 release notes](RELEASE_NOTES_v0.3.1.en.md)
- Fixed Excel table separation, PDF column order and experimental Word round-trip editing
- Compacted AI-package source metadata and added section context to individual parts
- Updated the manifest to schema 2.0; release notes describe integration changes

### v0.3.0 Public Beta

- [v0.3.0 release notes](RELEASE_NOTES_v0.3.0.en.md)
- Added AI packages in GUI, CLI and API: full Markdown, intact semantic parts, images, review guidance, source locations and hashes in a folder/ZIP
- Improved Word headings/charts/image display, Excel tables and multiline PowerPoint labels
- Suppressed unnecessary PDF visual warnings and distinguished source comparison from hidden-content sharing review

### v0.2.12 Public Beta

- [v0.2.12 release notes](RELEASE_NOTES_v0.2.12.en.md)
- Fixed PDF text converted to the wrong characters when a page and its drawing components use one font name for different fonts
- Excluded text entirely outside the visible area and text on layers identified as hidden from the default output
- Added a highlight switch to the review window and fixed a conversion error on PDFs made by LibreOffice and others

### v0.2.11 Public Beta

- [v0.2.11 release notes](RELEASE_NOTES_v0.2.11.en.md)
- Preserved text and graphics inside PDF Form XObjects, with a warning and review image when one cannot be analyzed
- Added zoom to review areas and a rendered or source Markdown view to the review window
- Reduced memory use when converting PDFs with large images

### v0.2.10 Public Beta

- [v0.2.10 release notes](RELEASE_NOTES_v0.2.10.en.md)
- Distinguished solid, dashed, and dotted shapes over tables in Readable Markdown
- Removed an unnecessary warning for headings outside tables and double symbols for separately painted fill and outline
- Reported saving, visual conversion, and review needs separately, and added a GUI review window with the source page next to its Markdown

### v0.2.9 Public Beta

- [v0.2.9 release notes](RELEASE_NOTES_v0.2.9.en.md)
- Preserved horizontal and vertical double-headed PDF schedule arrows and endpoint cells
- Kept unsupported diagonal lines available for source review and reduced unnecessary table warnings
- Separated review-page and image counts, and improved OCR review order and detail controls

### v0.2.8 Public Beta

- [v0.2.8 release notes](RELEASE_NOTES_v0.2.8.en.md)
- Improved PDF schedule rows, columns, and arrow direction
- Added completion-with-warnings guidance, source review images, and OCR confidence/positions
- Added experimental restoration preflight and historical-source overwrite protection

### v0.2.7 Public Beta

- [v0.2.7 release notes](RELEASE_NOTES_v0.2.7.en.md)
- Improved readable Markdown tables for schedule arrows and duration bars
- Improved character references and text preservation in experimental round-trip editing
- Improved PDF table recognition, OCR text layout, and environment guidance

### v0.2.6 Public Beta

- [v0.2.6 release notes](RELEASE_NOTES_v0.2.6.en.md)
- Preserved source text that resembles links, images, or reference definitions as visible text
- Kept real links, images, formatting, and generated diagrams, and improved escaping in experimental HTML rendering
- Rejected CLI output through hard links identified as the same file as an input

### v0.2.5 Public Beta

- [v0.2.5 release notes](RELEASE_NOTES_v0.2.5.en.md)
- Protected source documents from overwrite and excluded content hidden through styles or groups
- Improved Word body text, equations and nested tables, PowerPoint master text and tables, and Excel display formats
- Preserved PDF body text, mixed-page images and column order, and removed false warnings from multiple tables
- Escaped literal source symbols and improved text preservation in experimental round-trip editing

### v0.2.4 Public Beta

- [v0.2.4 release notes](RELEASE_NOTES_v0.2.4.en.md)
- Preserved PDF body text outside tables and improved two-column reading order and multi-rule-path table reconstruction
- Made XLSX sheet selection strict and clarified doctor exit codes and strict mode
- Aligned CLI and GUI visual/fallback summaries and removed false warnings

### v0.2.3 Public Beta

- [v0.2.3 release notes](RELEASE_NOTES_v0.2.3.en.md)
- Regular PDF grids become Markdown tables without duplicated cell text
- Existing tolerance for small diagram gaps and offsets is preserved; unresolved relations remain notes
- Bounded visual and diagnostic output, actual environment probes through doctor, and local PDF OCR integration

### v0.2.2 Public Beta

- [v0.2.2 release notes](RELEASE_NOTES_v0.2.2.en.md)
- Improved PDF table-grid, arrow-direction, and branch-label recognition
- Improved XLSX formula diagnostics and selected-sheet output scope
- Clearer CLI diagnostic summaries and stronger per-format quality checks

### v0.2.1 Public Beta

- [v0.2.1 release notes](RELEASE_NOTES_v0.2.1.en.md)
- Always-visible current version, published-release checks, including Public Beta builds, at startup and on demand, and a trusted release-page action
- PDF table-grid suppression and arrow direction retention, plus more precise diagnostics and XLSX projection
- Documented `docredock` launcher and Linux install/uninstall flow

### v0.2.0 Public Beta

- [v0.2.0 release notes](RELEASE_NOTES_v0.2.0.en.md)
- [Release evidence correction](RELEASE_EVIDENCE_CORRECTION_v0.2.0.md)
- Visual inference defaults to safe mode; unresolved relations remain visible as fallback and diagnostics
- [v0.1.7 errata](ERRATA_v0.1.7.en.md)

### v0.1.7 Public Beta

- [v0.1.7 release notes](RELEASE_NOTES_v0.1.7.en.md)
- [v0.1.7 errata](ERRATA_v0.1.7.en.md)
- [v0.1.6 errata](ERRATA_v0.1.6.en.md)
- Uncertain diagram relations remain unresolved and visible through fallback and diagnostics

## For users

- [User guide](../docs/en/user-guide.md)
- [Supported features](../docs/en/supported-features.md)
- [Experimental features](../docs/en/experimental-features.md)
- [Security and privacy](../docs/en/security-and-privacy.md)

## For maintainers

- [Publication scope](PUBLICATION_SCOPE.en.md)
- [Release checklist](RELEASE_CHECKLIST.en.md)
- [Japanese publication scope](PUBLICATION_SCOPE.md)
- [Japanese release checklist](RELEASE_CHECKLIST.md)

GitHub Releases is the canonical history; older notes remain as repository references.
