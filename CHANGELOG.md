# Changelog

Notable user-facing changes to DocRedock are summarized here. GitHub Releases is the canonical source for downloadable artifacts, checksums, signing status, and release notes.

## [0.5.0]

- Switched the desktop app, CLI, and MCP server to Rust distributions.
- Improved export of saved Office charts, grouped PowerPoint labels, and supported Excel and PowerPoint sequences.
- Improved handling of visible PDF text and kept review warnings for supported hidden content.

- [English release notes](release-docs/RELEASE_NOTES_v0.5.0.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.5.0.md)

## [0.4.1]

- Improved source layout, drawing appearance, cached charts and print settings in Readable HTML for Office documents.
- Added per-sheet Excel review folders with `--split-sheets` and portable Markdown with `--portable-markdown`.
- Improved PDF lists, tables, text placement and repeated body images; kept source page previews out of sanitized output.
- Updated AI integration to permit direct Office/PDF inspection and remove owned legacy restrictive hooks on reinstall.
- AI package manifest/report schemas remain `2.2`/`1.2`.

- [English release notes](release-docs/RELEASE_NOTES_v0.4.1.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.4.1.md)

## [0.4.0]

- Added Readable HTML for offline viewing, with embedded images, SVG diagrams, print styles, and a table of contents when the document has enough headings.
- Added setup for Claude Code, GitHub Copilot, and Codex, plus commands to read specific worksheet ranges, slides, PDF pages, and images from the original.
- Improved PDF column reading order, lists, tables that span pages, and embedded image extraction.
- Improved Office flowchart conversion and added support for some sequence diagrams. Available shape text is preserved when a diagram cannot be converted.
- Added the `output_format` field to CLI export JSON. AI package schemas are unchanged.

- [English release notes](release-docs/RELEASE_NOTES_v0.4.0.en.md) · [Conversion comparison and HTML report](release-docs/CONVERSION_REPORT_v0.4.0.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.4.0.md) · [変換比較・HTML出力レポート](release-docs/CONVERSION_REPORT_v0.4.0.md)

## [0.3.12]

- Report failed inputs individually in export JSON and provide a top-level error when arguments prevent input identification.
- Identify missing Tesseract language data, and offer an opt-in exit code for automation.
- Warn when an Excel workbook has a pending recalculation, preserve detached worksheet notes separately, and reject edits to protected image destinations.
- Match spaced phrases across line breaks and provide structured MCP review stops and compact source ranges.
- Update the desktop Avalonia packages to 12.1.5.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.12.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.12.md)

## [0.3.11]

- Improved PDF paragraph joining, heading and figure description extraction, and handling of repeated headers, footers, and standalone rules.
- Improved Word revision and comment output, Excel sheet and chart conversion, and PowerPoint connector labels. Reported images missing from the Markdown for source review.
- Repeated vertically merged cell values by default in Readable Markdown, with `--no-expand-merged-cells` to opt out.
- Improved AI package splitting and search, and added `docredock mcp` for local conversion and package review, search, and reading.
- Updated the CLI export JSON envelope and attention fields. Added options for image output and output names that retain the input extension.
- Improved experimental round-trip verification and Excel recalculation guidance.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.11.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.11.md)

## [0.3.10]

- Improved PDF column/table reading order, headings, spacing, repeated page furniture and source-review previews; improved rasterizer concurrency and cleanup.
- Improved localized Word list/code recognition, merged-cell expansion, Excel titles and category-aligned chart tables.
- Added CLI batch/directory conversion, Markdown stdout, result display options, PDF opt-in with `--allow-pdf`, and output language selection with `--lang ja|en`.
- Clarified GUI OCR/review guidance and added startup-file selection and Linux file-manager integration.
- The bundled Python reader now blocks review-required `--part`/`--search` body output with exit 11 by default; `--allow-review` permits output after review and legacy `--fail-on-review` retains exit 3.
- Manifest/report schemas and Word revision defaults remain unchanged.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.10.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.10.md)

## [0.3.9]

- Improved PDF wrapped paragraphs, narrow-column reading order and clearly ruled tables with merged cells or unequal column widths; joined well-supported table continuations in full-document Markdown while keeping package parts page-based.
- Kept detailed PDF vector inventories in the report while retaining unresolved connector labels and line styles in the body; prevented source-review images from duplicating native text through OCR.
- Preserved indentation and blank lines in adjacent Word code paragraphs and retained stored chart values when category names are incomplete.
- Fixed warning-only CLI exits for excluded final-view Word revisions and made Japanese characters readable in package/report JSON.
- Enabled platform-specific GUI export shortcuts and clarified Japanese result and source-review messages.
- Adjusted token estimates for digit runs and Markdown table delimiters; existing stored estimates and manifest/report schemas remain unchanged.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.9.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.9.md)

## [0.3.8]

- Exposed stored token estimates and the recorded multiplier in AI-package API reads/searches and CLI JSON output, without applying the multiplier again.
- Kept absent token metadata nullable and rejected invalid recorded multipliers; manifest/report schema versions remain `2.2`/`1.2`.
- Bounded OCR input reads by the configured budget and included diagnostic streams in OCR/Mermaid timeout and cancellation handling.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.8.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.8.md)

## [0.3.7]

- Fixed PDF table markers taking diagram labels and made label matching independent of shape drawing order; ambiguous labels remain unresolved.
- Made export summaries identify Word revision markup that needs review before sharing.
- Added optional `--token-estimate-multiplier` to CLI/API AI-package export; default estimates, text and splitting remain unchanged.
- Added `token_estimate_multiplier` to the manifest and `summary.revision_sharing_required` to the report; schema versions remain `2.2` and `1.2`.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.7.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.7.md)

## [0.3.6]

- Preserved existing Markdown and image assets when readable export fails, is cancelled, or competes with another export.
- Made non-forced CLI output commits reject destinations created during conversion and protected input documents inside nested output folders, including resolved symbolic links.
- Included existing image files and folders when the GUI selects an unused output name.
- Protected AI-package, experimental round-trip, restoration and rendering destinations from concurrent replacement.
- Isolated Word revision settings for each concurrent conversion.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.6.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.6.md)

## [0.3.5]

- Preserved surviving Word table cells in final revision view when cell deletion leaves an unresolved grid; retained text uses row-order fallback with a dedicated diagnostic and required conversion review.
- Added verified `package review` output, including JSON stop reasons and conservative affected-part IDs.
- Added optional hidden-content review to CLI/GUI package readers and the Python example.
- Updated GUI package status after review confirmation and cleared the search query when opening another package.
- Kept table-overlay text in unresolved final-table fallback and normalized deleted column ranges across merged and adjacent cells.
- Aligned Python hidden-review JSON with the effective reader gate and exposed stored state and stop reasons.
- Reduced CLI review/single-part memory use by retaining only selected content and streaming verification of other files, including ZIP CRC checks.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.5.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.5.md)

## [0.3.4]

- Added GUI and CLI AI-package search and reading with whole-package verification, review confirmation and selected Markdown separated from source-cell details.
- Added package part-size estimates and actual size results beside the GUI package output controls.
- Added Word revision choices `final|markup|reject`; `sanitized` now defaults to final content, while sanitized markup requires explicit sharing consent.
- Updated report schema to `1.2` with `sharing_review`; manifest schema remains `2.2`. Review-aware readers also flag historical packages containing tracked-change diagnostics.
- Extended `export --fail-on-review` to revision-sharing review; package search/read return 11 without content when review is required.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.4.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.4.md)

## [0.3.3]

- Preserved underline and strikethrough across Word, Excel, PowerPoint and PDF, including supported lines drawn over text and Word decorations inherited from styles.
- Displayed Word text, row and cell revisions and previous/current formatting notes in readable Markdown and AI packages. Body revisions can include deleted text even under visible or sanitized content policies.
- Evaluated supported Excel conditional strikethrough with saved values and defined names, retaining ordinary formatting and diagnostics when conditions cannot be resolved.
- Improved PDF glyph decoding, measured word spacing, heading order, boxed-column reading and dashed-rule tables; ambiguous characters and unsupported layouts remain source-review items.
- Fixed Word nested-table omissions, Excel rich-text loss and large-sheet stalls, PowerPoint spacing and tab-stop handling, and nested emphasis in GUI/Markdown previews.
- Repeated short table titles, units and conditions in later Excel row blocks. Manifest schema is `2.2` with `table_block.context_range`; report schema remains `1.1`.
- Added verified AI-package part reading with source cells and review state, text search, and stricter manifest, source-index, folder and ZIP validation. Malformed packages previously accepted may now fail.
- Added `export --fail-on-review`: review-required exports save output and return exit code 11; default exit codes are unchanged.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.3.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.3.md)

## [0.3.2]

- Improved Excel table boundaries: kept IDs, row labels, values and remarks together; separated independent tables and lookup lists using layout and declared Excel table ranges; listed uncertain boundaries for source comparison.
- Fixed table titles and captions becoming column headers, and unnecessary headings above ordinary two-column tables.
- Explained detected review items and how reading order and table structure were obtained in GUI/CLI results and AI-package review; excluded OCR review tables from rendered document table counts.
- Added optional row blocks for large Excel tables in AI packages, with repeated headers, original cell ranges and neighbouring-part references. Manifest schema is `2.1`; report schema is `1.1`. Added API and Python readers for manifest schema `1.x` and `2.x` with file-hash verification.
- Skipped images too small for OCR and shortened Vision OCR failure messages on macOS.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.2.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.2.md)

## [0.3.1] - 2026-10-04

- Fixed separation of independent Excel tables and lookup lists, PDF two-column reading order, and false changes in unchanged Word image paragraphs during experimental round-trip editing.
- Compacted AI-package source metadata into shared locations and a separate detailed source index, and added section context to Word parts. Manifest schema changed from `1.0` to `2.0`.
- Reported rendered Markdown tables separately, including those formed from Excel cells.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.1.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.1.md)

## [0.3.0] - 2026-10-04

- Improved Office readability: contents-slide dot leaders no longer become diagrams when repeated beside page references without arrows or attached endpoints; Excel multirow headers become column paths using merges and explicit center-across ranges, with stacked numeric tables separated; Word resolves heading style names, inheritance and outline levels, conservatively recognizes directly formatted titles/chapters, and retains source image display sizes through HTML image tags.
- Improved readable Office conversion: kept bilingual Excel row labels beside their numeric data and separated sparse schedules from adjacent lookup lists; retained all paragraphs of PowerPoint diagram nodes and edge labels; exported cached Word chart series as Markdown tables, with an explicit placeholder/warning when cached data is unavailable.
- Added local AI packages in the GUI, CLI, and API: full readable Markdown, source-linked semantic parts, shared image assets, conversion review, and JSON manifests with source/file SHA-256 hashes. Choose a folder or deterministic ZIP. Content policies and selected sheets apply throughout the package; tables, visual groups, PDF pages, slides, and sheets stay intact even above the soft size target. Failed/cancelled exports leave no partial package, and CLI `--force` replaces an existing package only after successful conversion.
- Excluded PDF paths used only for clipping (`W n` / `W* n`) from visual extraction, avoiding unnecessary fallback warnings and review images while keeping text visibility checks and actually painted paths.
- Distinguished source comparison from checking hidden content before sharing in the CLI export summary. Including hidden content still warns without adding source-review pages or images.

- [English release notes](release-docs/RELEASE_NOTES_v0.3.0.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.3.0.md)

## [0.2.12]

- Decoded each PDF font through the resource dictionary of the page or Form XObject that uses it. A page and its forms that each call a different font `/F1` no longer all come out in the characters of whichever font came last, and fonts written inline in a resource dictionary are decoded with their own ToUnicode map. A font name that is not defined where it is used and that the document gives to differently decoding fonts is not guessed: the page gets a `PdfFontResourceAmbiguous` warning and a review page.
- Treated PDF text identified as entirely outside a Form XObject's `/BBox`, a clipping path, or the page's crop box, and text on optional-content layers identified as hidden when the document opens, as hidden content. The `visible` and `sanitized` policies leave it out (`PdfClippedTextExcluded` / `PdfHiddenLayerTextExcluded` information), and `complete` includes it with `HiddenContentIncluded`. Text that may be partly visible is kept. Text on a layer whose visibility cannot be evaluated is kept with a `PdfLayerVisibilityUnknown` warning and a review page. See the release notes for visibility-detection limitations.
- Kept the red marks in the GUI review window at a constant on-screen width when zoomed and added a 「強調表示」 switch to hide them; the GUI result panel now names hidden content that the content policy left out of the Markdown.
- Fixed PDF export failing with an internal error (exit code 10) when a font maps one glyph to several characters, as LibreOffice does for ligatures such as "ttp" in URLs, and when a ToUnicode range maps to supplementary-plane characters or is malformed.
- Fixed `render --font-path` and `--font-face-index` being rejected as unknown options.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.12.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.12.md)

## [0.2.11]

- Preserved text and graphics inside PDF Form XObjects drawn on a page that also carries its own text; previously they could disappear without a warning.
- Reported a drawn Form XObject that cannot be analyzed with a warning and a review page (with a source page image when a rasterizer is available, and whole-page OCR when OCR is enabled), and counted unanalyzed content separately from the conversion status of recognized visual elements.
- Added zoom to each area to review and a rendered or source view of the page Markdown to the GUI review window.
- Reduced memory use when converting PDFs with large images, and fixed early closing of long code fences in experimental rendering.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.11.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.11.md)

## [0.2.10]

- Fixed unnecessary warnings for headings outside PDF tables and duplicate symbols for shapes whose fill and outline are drawn separately.
- Preserved solid, dashed, and dotted line styles for supported shapes over tables in PDF, PowerPoint, Excel, and Word, using distinct symbols and explanatory notes. Documented the limits of visual attribute preservation.
- Separated the Markdown save result, conversion status of recognized visual elements, and human review guidance. The CLI identifies what to check on each page and reports OCR review items separately from warnings without changing the exit code.
- Simplified the GUI result panel and added a "該当ページを確認" (review page) window to compare an attached PDF page image with its Markdown. Unconverted elements are marked when their positions are known; detailed diagnostics are available in a collapsible section.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.10.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.10.md)

## [0.2.9]

- Preserved both ends of horizontal and vertical PDF schedule arrows regardless of drawing order, and kept arrowheads in their endpoint cells.
- Retained unsupported diagonal table-crossing lines for warning and source-image review instead of silently removing them.
- Attached PDF review images when only unresolved vector paths remain, and reported image-generation failures explicitly.
- Removed unnecessary warnings for reconstructed table headers and frames.
- Separated pages requiring review, attached review-image pages, and unresolved visual elements in export summaries.
- Aligned OCR review details with body reading order and added line numbers and GUI/CLI detail controls. Readable output now defaults to low-confidence or missing-confidence details; full and summary views remain available.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.9.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.9.md)

## [0.2.8]

- Kept PDF schedule rows/columns stable across duration-bar widths and separate arrowhead sizes using paint, continuous-grid, and connected-triangle evidence.
- Reconciled consumed table/overlay diagnostics while retaining warnings for unresolved objects.
- Distinguished GUI completion with warnings and attached review images to unresolved PDF pages independently of OCR (`--pdf-fallback-images auto|off`).
- Added OCR confidence, coordinate, and source-region links without correcting recognized identifiers.
- Protected historical originals from ordinary `restore --force`; explicit `--replace-original` retains a backup.
- Added `preflight` for integrity, edit detection, and actual restoration in a disposable copy.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.8.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.8.md)

## [0.2.7]

- Preserved supported arrows, duration bars, and markers over schedule tables as readable Markdown cell symbols in Word, Excel, PowerPoint, and PDF.
- Recognized supported PowerPoint schedules built from aligned rectangle shapes as readable tables.
- Improved Japanese OCR spacing and clarified OCR availability and Windows language requirements.
- Unified character-reference handling in experimental Markdown rendering while preserving literal code text.
- Improved experimental Word restoration of nested-table cell text while retaining the existing table structure.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.7.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.7.md)

## [0.2.6] - 2026-09-07

- Kept literal `[text](url)`, `![alt](path)` and reference-link notation in source documents as plain text in readable and round-trip Markdown while preserving real hyperlinks, images, emphasis and generated diagrams.
- Refused CLI output paths that are hard links to an input document, matching the existing symlink and same-path protection.
- Made the experimental `render` command honour backslash-escaped Markdown characters so escaped literal text renders as text in HTML and generated documents.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.6.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.6.md)

## [0.2.5] - 2026-09-07

- Protected source documents from CLI output collisions, including exports with `--force`.
- Excluded Word text hidden through styles or document defaults and PowerPoint shapes inside hidden groups.
- Preserved Word content-control text, linearized native equations with a warning, and kept table paragraphs, line breaks, and nested-table order.
- Preserved visible PowerPoint layout/master text and paragraph boundaries in table and merged cells.
- Corrected Excel zero padding, thousands/millions scaling, scientific and engineering notation, fractions, and conditional number formats.
- Escaped literal Markdown/HTML symbols in readable and round-trip output while preserving source text through experimental restoration.
- Improved experimental Word editing of content controls, equation paragraphs, text boxes, and alternate-content branches, with warnings for unsupported structural changes.
- Preserved PDF body text that matches diagram labels, corrected column/footer order, and stopped treating separate table grids as connectors.
- Added positioned placeholders and warnings for mixed-page PDF images, with image crops and OCR when the required providers are available.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.5.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.5.md)

## [0.2.4] - 2026-09-06

- Preserved PDF body text outside reconstructed tables and improved two-column reading order.
- Reconstructed PDF tables whose rules are grouped into a single drawing path.
- Made XLSX sheet selection fail clearly on unknown names and report hidden sheets excluded by policy.
- Aligned `docredock doctor` text/JSON exit behavior, added `--strict`, and clarified optional capability handling.
- Made CLI and GUI visual summaries consistent and removed false fallback warnings for fully resolved PDF connectors.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.4.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.4.md)

## [0.2.3] - 2026-09-05

- Reconstructed regular PDF grids as Markdown tables while avoiding duplicated cell text.
- Added bounded visual fallback that preserves resolved partial connections and keeps unresolved relations visible through notes and diagnostics.
- Added `docredock doctor` capability and runtime detection for OCR, PDF rasterizers, and related optional tools, including bundled OCR helpers where applicable.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.3.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.3.md)

## [0.2.2] - 2026-09-04

- Improved PDF table-grid recognition while keeping irregular diagram lattices and labelled triangular nodes available for semantic projection, and reporting when an untagged grid is inferred from layout.
- Preserved arrow direction and nearby branch labels more reliably in PDF flow diagrams.
- Added bounded PDF visual analysis so unusually complex pages fall back with a diagnostic instead of spending unbounded processing time.
- Added clear diagnostics for XLSX formulas whose saved result is missing or empty, and aligned selected-sheet diagnostics and image assets with the requested worksheet scope.
- Reduced repeated CLI diagnostics to one summary per code by default, with detailed entries available through `--verbose`.
- Restored the project banner and app icon in both README languages.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.2.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.2.md)

## [0.2.1] - 2026-09-01

- Added an always-visible running version, non-blocking startup update checks, a manual update action, and trusted release-page navigation.
- Suppressed regular PDF table grids from connector inference, retained exact arrowhead/shaft direction, and diagnosed unknown direction explicitly.
- Normalized duplicate diagnostics, made ordinary external links informational, and corrected XLSX formula-cache, comment, and filtered-sheet accounting.
- Added the documented `docredock` launcher, Linux install/uninstall scripts, package-safe documentation links, and release smoke coverage for the update/install path.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.1.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.1.md)

## [0.2.0] - 2026-08-30

- Public Beta visual inference modes: native-only, safe (default), and balanced.
- Ambiguous connections remain unresolved with fallback assets/source text and stable diagnostics.
- Improved conditional flow handling across DOCX, XLSX, PPTX, and PDF while retaining readable fallback for unresolved content.

- [English release notes](release-docs/RELEASE_NOTES_v0.2.0.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.2.0.md)
- [v0.1.7 errata](release-docs/ERRATA_v0.1.7.en.md)

## [0.1.7] - 2026-08-29

Visual-semantics correctness hotfix.

- Improved diagram checks so malformed or low-confidence relationships are not presented as confirmed Mermaid.
- Retained resolved connections as readable fallback when diagrams are disabled.
- Added clearer diagnostics for incomplete visual conversion.
- Documented the v0.1.6 errata and the conditional visual-support boundary.

- [English release notes](release-docs/RELEASE_NOTES_v0.1.7.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.1.7.md)
- [v0.1.6 errata](release-docs/ERRATA_v0.1.6.en.md)

## [0.1.6] - 2026-08-29

Visual-semantics reliability update.

- Improved preservation of resolvable PPTX connector flows, including labels and explicit unresolved diagnostics.
- Made visual warnings consistent across supported formats.
- Improved conditional handling of DOCX DrawingML/WPS/VML connectors while retaining text or image fallback when endpoints cannot be resolved.
- Added XLSX `flowChart*` preset recognition while retaining labels for unknown presets.
- Kept PDF native text and supported simple vector flows while retaining unresolved paths and image-only content as explicit fallback.
- Improved stability when source identifiers are duplicated or missing.

The user-supported scope remains one-way DOCX/XLSX/PPTX/PDF → Readable Markdown conversion in the desktop GUI. CLI PDF conversion, round-trip editing, restoration, and new-document generation remain experimental.

- [English release notes](release-docs/RELEASE_NOTES_v0.1.6.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.1.6.md)

## [0.1.5] - 2026-08-28

Public Beta reliability hotfix.

- Made CLI `export` default to the one-way `readable` profile.
- Kept OCR nodes with their parent image/PDF page partition and isolated unresolved evidence with diagnostics.
- Added safe rectangular expansion and edit validation for horizontally/vertically merged tables.
- Removed the bundled Japanese font and added explicit/environment/system TrueType resolution with TTC face extraction, glyph coverage, and embedding-permission checks.
- Separated render information/coverage from omission and truncation warnings; warning-producing CLI renders return exit code 1.
- Enabled PDF input by default in the desktop GUI while keeping CLI PDF conversion behind the experimental gate.
- Fixed PPTX literal bullet normalization, including emphasized bullet glyphs.
- Expanded release checks for complex XLSX output, package checksums, and Japanese PDF output.
- Updated release packaging and documentation for v0.1.5.

The user-supported scope remains one-way DOCX/XLSX/PPTX/PDF → Readable Markdown conversion in the desktop GUI. CLI PDF conversion, round-trip editing, restoration, and new-document generation remain experimental.

- [English release notes](release-docs/RELEASE_NOTES_v0.1.5.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.1.5.md)

## [0.1.4] - 2026-08-27

Public Beta quality and startup reliability update based on the independent v0.1.3 review.

- Fixed a desktop application startup crash when the content policy initialized.
- Improved DOCX, XLSX, PPTX, and experimental HTML readability.

- [English release notes](release-docs/RELEASE_NOTES_v0.1.4.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.1.4.md)

## [0.1.3] - 2026-08-26

Public Beta security and readability update.

- Added shared `visible`, `complete`, and `sanitized` content policies.
- Centralized experimental workflow opt-in with `DOCREDOCK_ENABLE_EXPERIMENTAL=1`.
- Strengthened protection against unintended changes during restoration.

- [English release notes](release-docs/RELEASE_NOTES_v0.1.3.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.1.3.md)

## [0.1.2] - 2026-08-26

Public Beta update focused on more natural readable Markdown output for complex XLSX and PPTX documents, safer archive handling, and more reliable output commits.

- [English release notes](release-docs/RELEASE_NOTES_v0.1.2.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.1.2.md)

## [0.1.1]

- [English release notes](release-docs/RELEASE_NOTES_v0.1.1.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.1.1.md)

## [0.1.0]

- [English release notes](release-docs/RELEASE_NOTES_v0.1.0.en.md)
- [日本語リリースノート](release-docs/RELEASE_NOTES_v0.1.0.md)

[0.2.4]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.2.4
[0.2.3]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.2.3
[0.2.2]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.2.2
[0.2.1]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.2.1
[0.2.0]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.2.0
[0.1.7]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.1.7
[0.1.6]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.1.6
[0.1.5]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.1.5
[0.1.4]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.1.4
[0.1.3]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.1.3
[0.1.2]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.1.2
[0.1.1]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.1.1
[0.1.0]: https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.1.0
