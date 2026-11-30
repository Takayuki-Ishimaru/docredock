#!/usr/bin/env python3
"""Smoke-test an extracted DocRedock distribution, including structural visual-semantics checks."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile
import xml.etree.ElementTree as ET
from pathlib import Path

from visual_semantics_assertions import parse_markdown
from visual_semantics_qa import (
    pdf_fixture_bytes,
    CliRunResult,
    build_evidence,
    docx_touching_detached_control,
    generate_perturbation_corpus,
    run_materialized_corpus,
)


INFERENCE_MODES = ("native-only", "safe", "balanced")

HIDDEN_SENTINELS = {
    "docx": "DOCREDOCK_RELEASE_HIDDEN_DOCX",
    "xlsx": "DOCREDOCK_RELEASE_HIDDEN_XLSX",
    "pptx": "DOCREDOCK_RELEASE_HIDDEN_PPTX",
}

RELATIONSHIPS = "http://schemas.openxmlformats.org/package/2006/relationships"
OFFICE_RELATIONSHIPS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"


def office_package_parts(main_part: str, content_types: dict[str, str]) -> dict[str, str]:
    overrides = "".join(f'<Override PartName="/{part}" ContentType="application/vnd.openxmlformats-officedocument.{media}"/>'
                        for part, media in content_types.items())
    return {
        "[Content_Types].xml": '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>' + overrides + '</Types>',
        "_rels/.rels": f'<Relationships xmlns="{RELATIONSHIPS}"><Relationship Id="rId1" '
        f'Type="{OFFICE_RELATIONSHIPS}/officeDocument" Target="{main_part}"/></Relationships>',
    }


def write_zip(path: Path, parts: dict[str, str]) -> None:
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, value in sorted(parts.items()):
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 0
            archive.writestr(info, value.encode("utf-8"))


def create_docx(path: Path) -> None:
    merged_table = """<w:tbl>
      <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
      <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Merged origin</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>Left</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Right</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Vertical origin</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>V1</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p><w:r><w:t>V2</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>"""
    write_zip(
        path,
        {
            **office_package_parts("word/document.xml", {"word/document.xml": "wordprocessingml.document.main+xml"}),
            "word/document.xml": f'<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Before</w:t></w:r><w:r><w:rPr><w:vanish/></w:rPr><w:t>{HIDDEN_SENTINELS["docx"]}</w:t></w:r></w:p>{merged_table}</w:body></w:document>',
        },
    )


def create_xlsx(path: Path) -> None:
    write_zip(
        path,
        {
            **office_package_parts("xl/workbook.xml", {"xl/workbook.xml": "spreadsheetml.sheet.main+xml",
                "xl/worksheets/sheet1.xml": "spreadsheetml.worksheet+xml", "xl/styles.xml": "spreadsheetml.styles+xml",
                "xl/sharedStrings.xml": "spreadsheetml.sharedStrings+xml"}),
            "xl/workbook.xml": '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>',
            "xl/_rels/workbook.xml.rels": f'<Relationships xmlns="{RELATIONSHIPS}">'
            f'<Relationship Id="rId1" Type="{OFFICE_RELATIONSHIPS}/worksheet" Target="worksheets/sheet1.xml"/>'
            f'<Relationship Id="rId2" Type="{OFFICE_RELATIONSHIPS}/sharedStrings" Target="sharedStrings.xml"/>'
            f'<Relationship Id="rId3" Type="{OFFICE_RELATIONSHIPS}/styles" Target="styles.xml"/></Relationships>',
            "xl/sharedStrings.xml": '<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>Before</t></si></sst>',
            "xl/styles.xml": '<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/></font></fonts><cellXfs count="1"><xf/></cellXfs></styleSheet>',
            "xl/worksheets/sheet1.xml": f'<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row><row r="2" hidden="1"><c r="A2" t="inlineStr"><is><t>{HIDDEN_SENTINELS["xlsx"]}</t></is></c></row></sheetData></worksheet>',
        },
    )


def create_pptx(path: Path) -> None:
    write_zip(
        path,
        {
            **office_package_parts("ppt/presentation.xml", {"ppt/presentation.xml": "presentationml.presentation.main+xml",
                "ppt/slides/slide1.xml": "presentationml.slide+xml"}),
            "ppt/presentation.xml": '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>',
            "ppt/_rels/presentation.xml.rels": f'<Relationships xmlns="{RELATIONSHIPS}"><Relationship Id="rId1" '
            f'Type="{OFFICE_RELATIONSHIPS}/slide" Target="slides/slide1.xml"/></Relationships>',
            "ppt/slides/slide1.xml": f'<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>Before</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="Hidden" hidden="1"/></p:nvSpPr><p:txBody><a:bodyPr/><a:p><a:r><a:t>{HIDDEN_SENTINELS["pptx"]}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>',
        },
    )


def exercise_visual_semantics(root: Path, cli: Path) -> dict:
    corpus = generate_perturbation_corpus()
    output_root = root / "materialized-visual-semantics-output"
    output_root.mkdir(parents=True, exist_ok=True)

    def cli_runner(spec, fixture: Path, mode: str) -> CliRunResult:
        output = output_root / f"{spec.case_id}.{mode}.md"
        result = invoke(
            cli,
            ["export", str(fixture), "--profile", "readable", "--output", str(output),
             "--ocr", "off", "--visual-inference", mode],
            allowed=(0, 1),
            experimental=True,
        )
        if not output.is_file():
            raise RuntimeError(f"CLI did not create Markdown for {spec.case_id}")
        repeated = output_root / ".determinism" / output.name
        repeated.parent.mkdir(parents=True, exist_ok=True)
        repeated_result = invoke(
            cli,
            ["export", str(fixture), "--profile", "readable", "--output", str(repeated),
             "--ocr", "off", "--visual-inference", mode],
            allowed=(0, 1),
            experimental=True,
        )
        if not repeated.is_file():
            raise RuntimeError(f"CLI did not create repeated Markdown for {spec.case_id}")
        output_sha256 = digest(output)
        repeat_output_sha256 = digest(repeated)
        return CliRunResult(markdown=output.read_text(encoding="utf-8"),
                            diagnostics=result.stdout,
                            exit_code=result.returncode,
                            output_sha256=output_sha256,
                            repeat_output_sha256=repeat_output_sha256,
                            deterministic=(result.returncode == repeated_result.returncode
                                           and output_sha256 == repeat_output_sha256))

    metric_cases, records = run_materialized_corpus(
        root / "materialized-visual-semantics", corpus, cli_runner, parse_markdown
    )
    if len(records) != len(corpus):
        raise RuntimeError("materialized perturbation corpus did not execute every case")
    _, (control,) = run_materialized_corpus(
        root / "visual-semantics-controls", (docx_touching_detached_control(),),
        cli_runner, parse_markdown,
    )
    if control["status"] != "passed":
        raise RuntimeError(
            f'{control["case_id"]}: expected {control["expected_relations"]}, '
            f'observed {control["observed_relations"]}, deterministic={control["deterministic"]}'
        )
    determinism_failures = [record["case_id"] for record in records
                            if record.get("deterministic") is False]
    tier_metrics = {
        tier: {
            "pass": sum(record["status"] == "passed" for record in records if record["tier"] == tier),
            "total": sum(record["tier"] == tier for record in records),
            "fail": sum(record["status"] != "passed" for record in records if record["tier"] == tier),
        }
        for tier in ("A", "B", "C")
    }
    return {"relation_assertions": list(records), "tier_metrics": tier_metrics,
            "determinism_failures": determinism_failures,
            "metric_cases": list(metric_cases), "materialized_records": list(records)}

def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def invoke(
    cli: Path,
    arguments: list[str],
    allowed: tuple[int, ...] = (0, 1),
    *,
    experimental: bool = False,
) -> subprocess.CompletedProcess[str]:
    environment = os.environ.copy()
    if experimental:
        environment["DOCREDOCK_ENABLE_EXPERIMENTAL"] = "1"
    else:
        environment.pop("DOCREDOCK_ENABLE_EXPERIMENTAL", None)
    result = subprocess.run(
        [str(cli), *arguments],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=120,
        check=False,
        env=environment,
    )
    if result.returncode not in allowed:
        raise RuntimeError(
            f"command failed ({result.returncode}): {cli} {' '.join(arguments)}\n{result.stdout}"
        )
    return result


def validate_restored(path: Path, member: str, hidden_sentinel: str) -> None:
    with zipfile.ZipFile(path) as archive:
        text = archive.read(member).decode("utf-8")
        if member.startswith("xl/"):
            ns = {"s": "http://schemas.openxmlformats.org/spreadsheetml/2006/main"}
            cell = ET.fromstring(text).find(".//s:c[@r='A1']", ns)
            restored = None
            if cell is not None and cell.get("t") == "s":
                index = int(cell.findtext("s:v", namespaces=ns))
                strings = ET.fromstring(archive.read("xl/sharedStrings.xml")).findall("s:si", ns)
                restored = "".join(strings[index].itertext())
            elif cell is not None:
                restored = "".join(cell.itertext())
            updated = restored == "After"
        else:
            updated = "After" in text
    if not updated:
        raise RuntimeError(f"F1 restore did not update {member} in {path}")
    if hidden_sentinel not in text:
        raise RuntimeError(f"F1 restore lost hidden content in {member} in {path}")


def exercise_format(root: Path, cli: Path, extension: str, member: str, creator) -> Path:
    source = root / f"source.{extension}"
    readable = root / f"{extension}-readable.md"
    projection = root / f"{extension}-roundtrip.md"
    f0 = root / f"{extension}-f0.{extension}"
    f1 = root / f"{extension}-f1.{extension}"
    creator(source)

    readable_arguments = ["export", str(source), "--output", str(readable), "--ocr", "off"]
    if extension != "docx":
        readable_arguments.extend(["--profile", "readable"])
    invoke(cli, readable_arguments)
    if extension == "docx" and readable.with_suffix(".drmd").exists():
        raise RuntimeError("profile-omitted DOCX export unexpectedly created a round-trip sidecar")
    complete = root / f"{extension}-complete.md"
    sanitized = root / f"{extension}-sanitized.md"
    complete_result = invoke(
        cli,
        ["export", str(source), "--output", str(complete), "--profile", "readable", "--content-policy", "complete", "--ocr", "off"],
        experimental=True,
    )
    invoke(
        cli,
        ["export", str(source), "--output", str(sanitized), "--profile", "readable", "--content-policy", "sanitized", "--ocr", "off"],
        experimental=True,
    )
    sentinel = HIDDEN_SENTINELS[extension]
    escaped_sentinel = sentinel.replace("_", r"\_")
    readable_text = readable.read_text(encoding="utf-8")
    sanitized_text = sanitized.read_text(encoding="utf-8")
    if any(value in readable_text or value in sanitized_text for value in (sentinel, escaped_sentinel)):
        raise RuntimeError(f"{extension} hidden content leaked through a safe readable policy")
    if escaped_sentinel not in complete.read_text(encoding="utf-8") or "HiddenContentIncluded" not in complete_result.stdout:
        raise RuntimeError(f"{extension} complete policy did not include and warn about hidden content")

    invoke(
        cli,
        ["export", str(source), "--output", str(projection), "--profile", "roundtrip", "--ocr", "off"],
        experimental=True,
    )
    invoke(cli, ["verify", str(projection)])
    initial_diff = invoke(cli, ["diff", str(projection)], experimental=True)
    if "Operations: 0" not in initial_diff.stdout:
        raise RuntimeError(f"{extension} export-immediate diff was not empty:\n{initial_diff.stdout}")
    invoke(cli, ["restore", str(projection), "--output", str(f0)], experimental=True)
    if digest(source) != digest(f0):
        raise RuntimeError(f"{extension} F0 restore is not byte-identical")

    markdown = projection.read_bytes()
    if b"Before" not in markdown:
        raise RuntimeError(f"{extension} projection is missing the edit sentinel")
    # Apply only the supported sentinel edit, preserving all other projection bytes.
    projection.write_bytes(markdown.replace(b"Before", b"After", 1))
    invoke(cli, ["diff", str(projection)], experimental=True)
    invoke(cli, ["restore", str(projection), "--output", str(f1)], experimental=True)
    validate_restored(f1, member, sentinel)
    if extension == "docx":
        expected = f'<w:r><w:rPr><w:vanish/></w:rPr><w:t>{sentinel}</w:t></w:r>'.encode("utf-8")
        with zipfile.ZipFile(f1) as restored:
            if expected not in restored.read(member):
                raise RuntimeError("F1 Word restore modified the original hidden run bytes")
    return projection


def exercise_rust_review_exports(root: Path, cli: Path) -> dict[str, str]:
    word = root / "tracked.docx"
    write_zip(word, {
        **office_package_parts("word/document.xml", {"word/document.xml": "wordprocessingml.document.main+xml"}),
        "word/document.xml": '''<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:body><w:p><w:del w:id="1"><w:r><w:delText>Deleted original</w:delText></w:r></w:del>
          <w:ins w:id="2"><w:r><w:t>Added text</w:t></w:r></w:ins></w:p></w:body></w:document>''',
    })
    final = root / "tracked-final.md"
    markup = root / "tracked-markup.md"
    blocked = root / "tracked-blocked.md"
    invoke(cli, ["export", str(word), "--revisions", "final", "-o", str(final)])
    result = invoke(cli, ["export", str(word), "--revisions", "markup", "--fail-on-review", "--json", "-o", str(markup)], allowed=(11,))
    final_text = final.read_text(encoding="utf-8")
    marked_text = markup.read_text(encoding="utf-8")
    sharing = json.loads(result.stdout)["results"][0]["sharing_review"]
    if ("Added text" not in final_text or "Deleted original" in final_text
            or "<del>Deleted original</del>" not in marked_text or "<ins>Added text</ins>" not in marked_text
            or sharing.get("deleted_text_included") is not True):
        raise RuntimeError("Rust Word final/markup did not preserve the revision and sharing contract")
    invoke(cli, ["export", str(word), "--revisions", "reject", "-o", str(blocked)], allowed=(7,))
    invoke(cli, ["export", str(word), "--revisions", "markup", "--content-policy", "sanitized", "-o", str(blocked)], allowed=(7,))
    if blocked.exists():
        raise RuntimeError("Rust Word sharing refusal wrote an output")
    invoke(cli, ["export", str(word), "--revisions", "markup", "--content-policy", "sanitized",
                 "--allow-revision-sharing", "-o", str(blocked)])
    if "<del>Deleted original</del>" not in blocked.read_text(encoding="utf-8"):
        raise RuntimeError("Rust Word did not honor explicit revision sharing")

    book = root / "split.xlsx"
    create_xlsx(book)
    sentinel = HIDDEN_SENTINELS["xlsx"]
    for policy in ("visible", "complete", "sanitized"):
        directory = root / f"split-{policy}.review"
        response = invoke(cli, ["export", str(book), "--split-sheets", "--content-policy", policy, "--json", "-o", str(directory)])
        row = json.loads(response.stdout)["results"][0]
        for asset in ("README.md", "layout.html", "manifest.json", "source-index.json", "conversion-report.json"):
            if not (directory / asset).is_file():
                raise RuntimeError(f"Rust split-sheet review ({policy}) omitted {asset}")
        files = sorted((directory / "sheets").glob("*.md"))
        if len(files) != 1 or row["output_format"] != "markdown-review":
            raise RuntimeError("Rust split-sheet review did not produce one worksheet Markdown file")
        markdown = files[0].read_text(encoding="utf-8").replace(r"\_", "_")
        if ("Before" not in markdown) or ((sentinel in markdown) != (policy == "complete")):
            raise RuntimeError(f"Rust split-sheet review did not honor the {policy} content policy")
        if policy != "complete":
            for artifact in directory.rglob("*"):
                if artifact.is_file() and artifact.suffix in {".md", ".html", ".json"}:
                    if sentinel in artifact.read_text(encoding="utf-8").replace(r"\_", "_"):
                        raise RuntimeError(f"Rust split-sheet review ({policy}) exposed the hidden row in {artifact.name}")
    return {"word_revision_sharing": "passed", "workbook_review_policy": "passed"}


def exercise_pack_and_tamper(root: Path, cli: Path, projection: Path) -> None:
    bundle = root / "roundtrip.drmdpkg"
    unpacked = root / "unpacked"
    invoke(cli, ["pack", str(projection), "--output", str(bundle)], experimental=True)
    invoke(cli, ["unpack", str(bundle), "--output", str(unpacked)], experimental=True)
    if not any(unpacked.rglob("*.md")):
        raise RuntimeError("unpacked package does not contain Markdown")

    sidecar = projection.with_suffix(".drmd")
    originals = [item for item in sidecar.rglob("*") if item.is_file() and "source" in item.parts]
    if not originals:
        raise RuntimeError("round-trip sidecar does not contain an original source payload")
    with originals[0].open("ab") as stream:
        stream.write(b"TAMPER")
    result = invoke(cli, ["verify", str(projection)], allowed=(2, 3, 5, 6, 7, 10))
    if result.returncode in (0, 1):
        raise RuntimeError("tampered sidecar was accepted")


def exercise_output_collision_guard(root: Path, cli: Path) -> None:
    """A hard link to a command's own input is the same file entity as the input, even though it
    is a distinct path with its own directory entry. --output must refuse it exactly like a
    literal same-path output or a symlink, never treat it as a safe distinct destination."""
    source = root / "collision-guard-source.docx"
    create_docx(source)
    link = root / "collision-guard-source-link.docx"
    try:
        os.link(source, link)
    except OSError as error:
        print(f"WARNING: skipping hard-link output-collision check ({error}); this file system does not support hard links.")
        return
    before = digest(source)
    result = invoke(
        cli,
        ["export", str(source), "--output", str(link), "--profile", "readable", "--force", "--ocr", "off"],
        allowed=(2,),
    )
    if "Output path must differ from the input path" not in result.stdout:
        raise RuntimeError("hard-link output-collision guard did not explain the refusal")
    if digest(source) != before:
        raise RuntimeError("hard-link output-collision guard modified the source document")


LITERAL_MARKDOWN_PROBES = (
    "[LABEL](https://example.com/x)",
    "![ALT](image.png)",
    "[REF][id]",
    "[id]: https://example.com/ref",
    "[x](y)",
)

ESCAPED_MARKDOWN_PROBES = (
    r"\[LABEL\](https://example.com/x)",
    r"!\[ALT\](image.png)",
    r"\[REF\]\[id\]",
    r"\[id\]: https://example.com/ref",
    r"\[x\](y)",
)

# A live reference-definition line ("[id]: url") would start, after any blockquote/list/table-cell
# prefix, with an unescaped '['. An escaped "\[id]: url" never matches here: the character right
# after the prefix is '\', not '['.
LIVE_REFERENCE_DEFINITION = re.compile(r"^[ \t|>-]*\[[^\]\r\n]*\]:")
FENCE_MARKER = re.compile(r"^\s*```")

def create_docx_with_literal_markdown(path: Path) -> None:
    paragraphs = "".join(
        f'<w:p><w:r><w:t xml:space="preserve">{probe}</w:t></w:r></w:p>' for probe in LITERAL_MARKDOWN_PROBES
    )
    table = (
        '<w:tbl><w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid><w:tr><w:tc><w:p><w:r>'
        f'<w:t xml:space="preserve">{LITERAL_MARKDOWN_PROBES[4]}</w:t></w:r></w:p></w:tc></w:tr></w:tbl>'
    )
    write_zip(
        path,
        {
            "[Content_Types].xml": '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>',
            "word/document.xml": (
                '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
                f'<w:body>{paragraphs}{table}</w:body></w:document>'
            ),
        },
    )

def create_xlsx_with_literal_markdown(path: Path) -> None:
    rows = "".join(
        f'<row r="{index}"><c r="A{index}" t="inlineStr"><is><t>{probe}</t></is></c></row>'
        for index, probe in enumerate(LITERAL_MARKDOWN_PROBES, start=1)
    )
    write_zip(
        path,
        {
            "[Content_Types].xml": '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>',
            "xl/workbook.xml": '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>',
            "xl/_rels/workbook.xml.rels": f'<Relationships xmlns="{RELATIONSHIPS}"><Relationship Id="rId1" '
            f'Type="{OFFICE_RELATIONSHIPS}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>',
            "xl/styles.xml": '<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/></font></fonts><cellXfs count="1"><xf/></cellXfs></styleSheet>',
            "xl/worksheets/sheet1.xml": f'<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>',
        },
    )

def create_pptx_with_literal_markdown(path: Path) -> None:
    shapes = "".join(
        f'<p:sp><p:nvSpPr><p:cNvPr id="{index + 2}" name="Shape{index}"/><p:nvPr/></p:nvSpPr><p:spPr/>'
        f'<p:txBody><a:bodyPr/><a:p><a:r><a:t>{probe}</a:t></a:r></a:p></p:txBody></p:sp>'
        for index, probe in enumerate(LITERAL_MARKDOWN_PROBES)
    )
    write_zip(
        path,
        {
            "[Content_Types].xml": '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>',
            "ppt/presentation.xml": '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>',
            "ppt/_rels/presentation.xml.rels": f'<Relationships xmlns="{RELATIONSHIPS}"><Relationship Id="rId1" '
            f'Type="{OFFICE_RELATIONSHIPS}/slide" Target="slides/slide1.xml"/></Relationships>',
            "ppt/slides/slide1.xml": (
                '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" '
                'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">'
                f'<p:cSld><p:spTree>{shapes}</p:spTree></p:cSld></p:sld>'
            ),
        },
    )

def _assert_literal_markdown_preserved(markdown: str, context: str) -> None:
    for probe in LITERAL_MARKDOWN_PROBES:
        if probe in markdown:
            raise RuntimeError(f"{context}: raw literal {probe!r} leaked into Markdown output unescaped")
    for probe in ESCAPED_MARKDOWN_PROBES:
        if probe not in markdown:
            raise RuntimeError(f"{context}: expected escaped literal {probe!r} is missing from Markdown output")
    in_fence = False
    for line_number, line in enumerate(markdown.splitlines(), start=1):
        if FENCE_MARKER.match(line):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        if LIVE_REFERENCE_DEFINITION.match(line):
            raise RuntimeError(f"{context}: line {line_number} reads as a live Markdown reference definition: {line!r}")

def _html_render_problems(root: Path, cli: Path, markdown_path: Path, extension: str) -> list[str]:
    html_path = root / f"literal-markdown-{extension}.html"
    invoke(
        cli,
        ["render", str(markdown_path), "--format", "html", "--output", str(html_path)],
        allowed=(0, 1),
        experimental=True,
    )
    html = html_path.read_text(encoding="utf-8")
    problems = []
    if 'href="https://example.com/x"' in html:
        problems.append("created a live hyperlink for the [LABEL](...) probe")
    if 'href="https://example.com/ref"' in html:
        problems.append("created a live hyperlink for the reference-definition probe")
    if re.search(r"<img\b[^>]*\bimage\.png", html):
        problems.append("created a live <img> for the ![ALT](image.png) probe")
    if "[LABEL](https://example.com/x)" not in html:
        problems.append("does not display the literal text '[LABEL](https://example.com/x)'")
    return problems

def exercise_literal_markdown_syntax(root: Path, cli: Path) -> None:
    """Release gate for the v0.2.5 external review's D07 (literal Markdown syntax leaking into
    output): source text that only looks like a link, image, reference-style link, or reference
    definition must stay plain text through the packaged CLI, on every RID. Exercises the escape
    added to ReadableMarkdownSerializer.EscapeLiteral / DocRedockInlineMarkdown.Escape via a real
    readable export, then separately gates the CLI's own `render --format html` consumer, which
    honours the same escapes via MarkdownRenderer.ProtectEscapes."""
    render_findings: dict[str, list[str]] = {}
    for extension, creator in (
        ("docx", create_docx_with_literal_markdown),
        ("xlsx", create_xlsx_with_literal_markdown),
        ("pptx", create_pptx_with_literal_markdown),
    ):
        source = root / f"literal-markdown.{extension}"
        markdown_path = root / f"literal-markdown-{extension}.md"
        creator(source)
        invoke(
            cli,
            ["export", str(source), "--output", str(markdown_path), "--profile", "readable", "--ocr", "off"],
            allowed=(0, 1),
        )
        _assert_literal_markdown_preserved(markdown_path.read_text(encoding="utf-8"), f"{extension} readable export")

        problems = _html_render_problems(root, cli, markdown_path, extension)
        if problems:
            render_findings[extension] = problems

    if render_findings:
        details = "; ".join(f"{extension}: {', '.join(items)}" for extension, items in render_findings.items())
        raise RuntimeError(
            "docredock render --format html does not honour the D07 literal-text escape: " + details
        )

def inspect_gui_binary(gui: Path) -> None:
    if gui.stat().st_size < 1024 * 1024:
        raise RuntimeError(f"{gui.name} executable is unexpectedly small")
    if os.name != "nt" and not os.access(gui, os.X_OK):
        raise RuntimeError(f"{gui.name} executable does not have its executable bit set")

    with gui.open("rb") as stream:
        header = stream.read(65536)
    host_machine = (
        os.environ.get("PROCESSOR_ARCHITEW6432")
        or os.environ.get("PROCESSOR_ARCHITECTURE", "")
        if sys.platform.startswith("win")
        else os.uname().machine
    ).lower()
    expected_architecture = {
        "amd64": "x86_64",
        "x86_64": "x86_64",
        "arm64": "arm64",
        "aarch64": "arm64",
    }.get(host_machine)
    if expected_architecture is None:
        raise RuntimeError(f"unsupported runner CPU architecture: {host_machine or 'unknown'}")

    if sys.platform.startswith("win"):
        if len(header) < 64 or header[:2] != b"MZ":
            raise RuntimeError("GUI executable is not a PE image")
        pe_offset = int.from_bytes(header[60:64], "little")
        if pe_offset + 6 > len(header) or header[pe_offset:pe_offset + 4] != b"PE\0\0":
            raise RuntimeError("GUI executable has an invalid PE header")
        actual_architecture = {
            0x8664: "x86_64",
            0xAA64: "arm64",
        }.get(int.from_bytes(header[pe_offset + 4:pe_offset + 6], "little"))
    elif sys.platform == "darwin":
        byte_order = {
            b"\xcf\xfa\xed\xfe": "little",
            b"\xfe\xed\xfa\xcf": "big",
        }.get(header[:4])
        if byte_order is None:
            raise RuntimeError("GUI executable is not a 64-bit Mach-O image")
        actual_architecture = {
            0x01000007: "x86_64",
            0x0100000C: "arm64",
        }.get(int.from_bytes(header[4:8], byte_order))
    elif sys.platform.startswith("linux"):
        if len(header) < 20 or header[:4] != b"\x7fELF" or header[4] != 2:
            raise RuntimeError("GUI executable is not a 64-bit ELF image")
        if header[5] not in (1, 2):
            raise RuntimeError("GUI executable has an invalid ELF byte-order marker")
        byte_order = "little" if header[5] == 1 else "big"
        actual_architecture = {
            62: "x86_64",
            183: "arm64",
        }.get(int.from_bytes(header[18:20], byte_order))
    else:
        raise RuntimeError(f"unsupported GUI smoke-test platform: {sys.platform}")

    if actual_architecture is None:
        raise RuntimeError("GUI executable has an unsupported CPU architecture")
    if actual_architecture != expected_architecture:
        raise RuntimeError(
            f"GUI architecture {actual_architecture} does not match runner {expected_architecture}"
        )


def exercise_gui(gui: Path) -> None:
    command = [str(gui)]
    if sys.platform.startswith("linux") and not os.environ.get("DISPLAY"):
        xvfb = shutil.which("xvfb-run")
        if not xvfb:
            raise RuntimeError("xvfb-run is required for the Linux GUI startup smoke test")
        command = [xvfb, "-a", str(gui)]
    environment = os.environ.copy()
    environment["DOCREDOCK_DISABLE_UPDATE_CHECK"] = "1"
    startup_log = tempfile.TemporaryFile()
    try:
        process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=startup_log, env=environment)
        verify_running_gui(process, gui)
    except RuntimeError as error:
        startup_log.seek(0)
        message = startup_log.read(8192).decode("utf-8", errors="replace").strip()
        if message:
            raise RuntimeError(f"{error}\n{message}") from error
        raise
    finally:
        startup_log.close()


def verify_running_gui(process: subprocess.Popen, gui: Path) -> None:
    try:
        expected = str(gui.resolve())
        linux = sys.platform.startswith("linux")
        running_pid = None
        started = time.monotonic()
        deadline = started + 20
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"GUI exited during startup with code {process.returncode}")
            current_pid = linux_gui_pid(process.pid, expected) if linux else process.pid
            if current_pid != running_pid:
                running_pid = current_pid
                started = time.monotonic()
            if running_pid is not None and time.monotonic() - started >= 4:
                return
            time.sleep(0.25)
        raise RuntimeError(f"GUI executable did not stay running for four seconds: {expected}")
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)


def linux_gui_pid(wrapper_pid: int, expected: str) -> int | None:
    # /proc/PID/task/PID/children depends on a kernel configuration option.
    # PPid in /proc/PID/status is available on both Linux release architectures.
    children = {}
    for path in Path("/proc").iterdir():
        if not path.name.isdecimal():
            continue
        try:
            with (path / "status").open() as file:
                parent = next((line.split()[1] for line in file if line.startswith("PPid:")), None)
            if parent is not None:
                children.setdefault(int(parent), []).append(int(path.name))
        except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError):
            continue

    pending = [wrapper_pid]
    seen = set()
    while pending:
        pid = pending.pop()
        if pid in seen:
            continue
        seen.add(pid)
        if os.path.realpath(f"/proc/{pid}/exe") == expected:
            return pid
        pending.extend(children.get(pid, ()))
    return None


FONT_SUFFIXES = {".ttf", ".ttc", ".otf", ".otc", ".woff", ".woff2"}


def inspect_distribution(root: Path, *, require_checksum: bool = True) -> str | None:
    font_files = [
        path.relative_to(root).as_posix()
        for path in root.rglob("*")
        if path.is_file() and path.suffix.lower() in FONT_SUFFIXES
    ]
    if font_files:
        raise RuntimeError(f"release package contains font files: {', '.join(sorted(font_files))}")
    marker = root / ".docredock-runtime"
    if not marker.is_file() or marker.is_symlink() or marker.read_bytes() != b"rust\n":
        raise RuntimeError("release package has an invalid Rust runtime marker")
    retired_members = {
        "docredock_native.dll", "libdocredock_native.dylib", "libdocredock_native.so",
        "windows-ocr.ps1", "vision-ocr.swift",
    }
    for member in root.rglob("*"):
        if member.name.lower() in retired_members:
            raise RuntimeError(f"Rust package contains retired runtime file {member.relative_to(root)}")

    checksum_file = root / "BINARY-SHA256SUMS"
    if not checksum_file.is_file():
        if require_checksum:
            raise RuntimeError("release package is missing BINARY-SHA256SUMS")
        return None
    root_resolved = root.resolve()
    checked = 0
    for line in checksum_file.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        try:
            expected, relative = line.split("  ", 1)
        except ValueError as exc:
            raise RuntimeError(f"malformed checksum line: {line!r}") from exc
        target = (root / relative).resolve()
        if root_resolved not in target.parents or not target.is_file():
            raise RuntimeError(f"checksum target is unsafe or missing: {relative}")
        actual = digest(target)
        if actual != expected:
            raise RuntimeError(f"checksum mismatch for {relative}")
        checked += 1
    if checked == 0:
        raise RuntimeError("BINARY-SHA256SUMS did not contain any files")
    return digest(checksum_file)


def exercise_pdf_render(root: Path, cli: Path) -> list[dict]:
    """Exercise actual PDF projection behaviours and retain release-grade evidence."""
    evidence: list[dict] = []
    sentinel = "DocRedock 日本語PDF検証 ABC123"
    markdown = root / "japanese-pdf.md"
    pdf = root / "japanese-pdf.pdf"
    extracted = root / "japanese-pdf-extracted.md"
    markdown.write_text(f"# PDF smoke\n\n{sentinel}\n", encoding="utf-8")

    rendered = invoke(
        cli,
        ["render", str(markdown), "--format", "pdf", "--output", str(pdf)],
        allowed=(0,),
        experimental=True,
    )
    if not pdf.is_file():
        raise RuntimeError("Japanese PDF render did not create a PDF")
    if "PdfFontSelected" not in rendered.stdout:
        raise RuntimeError(f"Japanese PDF render did not report PdfFontSelected:\n{rendered.stdout}")

    invoke(
        cli,
        ["export", str(pdf), "--profile", "readable", "--output", str(extracted), "--ocr", "off"],
        experimental=True,
    )
    if sentinel not in extracted.read_text(encoding="utf-8"):
        raise RuntimeError("Japanese PDF re-extraction did not preserve the sentinel")

    vector_pdf = root / "vector-pdf.pdf"
    vector_extracted = root / "vector-pdf-extracted.md"
    # Two painted rectangles plus one open stroked path form a uniquely resolvable,
    # deliberately undirected vector edge. Native labels exercise the graph-to-Mermaid path.
    vector_pdf.write_bytes(pdf_fixture_bytes(
        b"BT /F1 10 Tf 1 0 0 1 20 35 Tm (Start) Tj 160 0 Td (End) Tj ET\n"
        b"10 20 80 40 re S 170 20 80 40 re S 90 40 m 170 40 l S\n"
    ))
    vector_result = invoke(
        cli,
        ["export", str(vector_pdf), "--profile", "readable", "--output", str(vector_extracted), "--ocr", "off"],
        allowed=(0, 1),
        experimental=True,
    )
    if not vector_extracted.is_file():
        raise RuntimeError("vector PDF smoke export did not create Markdown")
    vector_markdown = vector_extracted.read_text(encoding="utf-8")
    if "Start" not in vector_markdown or "End" not in vector_markdown:
        raise RuntimeError("vector PDF smoke export lost native text labels")
    mermaid = chr(96) * 3 + "mermaid"
    if mermaid not in vector_markdown or " ---" not in vector_markdown:
        raise RuntimeError("vector PDF smoke did not project a resolved undirected Mermaid edge")
    stable_visual_codes = ("VisualSemanticProjectionUnavailable", "VisualSemanticProjectionPartial", "VisualVectorUnresolved")
    if "VisualConnectorUnresolved" in vector_result.stdout or "[PDF visual content:" in vector_markdown:
        raise RuntimeError("resolved vector PDF smoke unexpectedly emitted connector fallback")

    # Regression coverage: an untagged 3x3 table must not become eight connector
    # fallbacks, and three explicit arrowheads must remain directed.
    table_pdf = root / "review-table-grid.pdf"
    table_markdown_path = root / "review-table-grid.md"
    table_pdf.write_bytes(pdf_fixture_bytes(
        b"BT /F1 10 Tf 1 0 0 1 10 10 Tm (A) Tj ET BT /F1 10 Tf 1 0 0 1 110 10 Tm (B) Tj ET "
        b"BT /F1 10 Tf 1 0 0 1 10 40 Tm (C) Tj ET BT /F1 10 Tf 1 0 0 1 110 40 Tm (D) Tj ET "
        b"0 0 m 300 0 l S 0 30 m 300 30 l S 0 60 m 300 60 l S 0 90 m 300 90 l S "
        b"0 0 m 0 90 l S 100 0 m 100 90 l S 200 0 m 200 90 l S 300 0 m 300 90 l S\n"
    ))
    table_result = invoke(cli, ["export", str(table_pdf), "--profile", "readable",
                                "--output", str(table_markdown_path), "--ocr", "off"],
                          allowed=(0, 1), experimental=True)
    table_markdown = table_markdown_path.read_text(encoding="utf-8")
    if ("VisualConnectorUnresolved" in table_result.stdout
            or any(marker in table_markdown for marker in ("pdf_p1_path", r"pdf\_p1\_path"))):
        raise RuntimeError(
            "untagged PDF table grid regressed into connector fallback\n"
            f"Diagnostics:\n{table_result.stdout}\nMarkdown:\n{table_markdown}"
        )
    if (table_markdown.count("A") != 1 or table_markdown.count("B") != 1
            or table_markdown.count("C") != 1 or table_markdown.count("D") != 1
            or table_markdown.count("|") < 6):
        raise RuntimeError("regular PDF grid was not reconstructed as a Markdown table")
    evidence.append({
        "kind": "table", "fixture": "synthetic-2x2-grid", "status": "pass", "critical": True,
        "command": ["export", "review-table-grid.pdf", "--profile", "readable"],
        "fixture_sha256": hashlib.sha256(table_pdf.read_bytes()).hexdigest(),
        "output_sha256": hashlib.sha256(table_markdown_path.read_bytes()).hexdigest(),
        "exit_code": table_result.returncode, "diagnostics": table_result.stdout.splitlines(),
        "assertions": ["markdown-table", "no-table-connectors"],
    })

    flow_pdf = root / "review-directed-flow.pdf"
    flow_markdown_path = root / "review-directed-flow.md"
    flow_pdf.write_bytes(pdf_fixture_bytes(
        b"BT /F1 10 Tf 1 0 0 1 10 120 Tm (START) Tj ET BT /F1 10 Tf 1 0 0 1 210 120 Tm (CHECK) Tj ET "
        b"BT /F1 10 Tf 1 0 0 1 410 200 Tm (OK) Tj ET BT /F1 10 Tf 1 0 0 1 410 40 Tm (NG) Tj ET "
        b"BT /F1 10 Tf 1 0 0 1 334 176 Tm (YES) Tj ET BT /F1 10 Tf 1 0 0 1 344 64 Tm (NO) Tj ET "
        b"0 100 100 50 re S 200 100 100 50 re S 400 180 100 50 re S 400 20 100 50 re S "
        b"100 125 m 200 125 l S 200 125 m 188 133 l 188 117 l h f "
        b"300 135 m 400 205 l S 400 205 m 384 204 l 392 190 l h f "
        b"300 115 m 400 45 l S 400 45 m 392 60 l 384 46 l h f\n"
    ))
    flow_result = invoke(cli, ["export", str(flow_pdf), "--profile", "readable",
                               "--output", str(flow_markdown_path), "--ocr", "off"],
                         allowed=(0, 1), experimental=True)
    flow_markdown = flow_markdown_path.read_text(encoding="utf-8")
    if flow_markdown.count(" -->") != 3 or " ---" in flow_markdown:
        raise RuntimeError("review PDF arrows were not projected as three directed edges")
    if "|YES|" not in flow_markdown or "|NO|" not in flow_markdown:
        raise RuntimeError("review PDF edge labels were not preserved")
    evidence.append({
        "kind": "diagram", "fixture": "synthetic-directed-flow", "status": "pass", "critical": True,
        "command": ["export", "review-directed-flow.pdf", "--profile", "readable", "--output", "review-directed-flow.md", "--ocr", "off"],
        "fixture_sha256": hashlib.sha256(flow_pdf.read_bytes()).hexdigest(),
        "output_sha256": hashlib.sha256(flow_markdown_path.read_bytes()).hexdigest(),
        "exit_code": flow_result.returncode, "diagnostics": flow_result.stdout.splitlines(),
        "assertions": ["three-directed-edges", "yes-no-labels"],
    })

    partial_pdf = root / "partial-vector-pdf.pdf"
    partial_extracted = root / "partial-vector-pdf-extracted.md"
    partial_pdf.write_bytes(pdf_fixture_bytes(b"0 0 m 10 10 20 0 30 10 c S\n"))
    partial_result = invoke(
        cli,
        ["export", str(partial_pdf), "--profile", "readable", "--output", str(partial_extracted), "--ocr", "off"],
        allowed=(0, 1),
        experimental=True,
    )
    partial_markdown = partial_extracted.read_text(encoding="utf-8")
    if not any(code in partial_result.stdout for code in stable_visual_codes) and "[PDF visual content:" not in partial_markdown:
        raise RuntimeError("partial vector PDF smoke did not retain diagnostic or source fallback")
    evidence.append({
        "kind": "diagnostic", "fixture": "partial-vector", "status": "pass", "critical": True,
        "command": ["export", "partial-vector-pdf.pdf", "--profile", "readable"],
        "fixture_sha256": hashlib.sha256(partial_pdf.read_bytes()).hexdigest(),
        "output_sha256": hashlib.sha256(partial_extracted.read_bytes()).hexdigest(),
        "exit_code": partial_result.returncode, "diagnostics": partial_result.stdout.splitlines(),
        "assertions": ["fallback-or-stable-diagnostic"],
    })
    # The output budget is a product contract.  Generate a real vector-heavy
    # PDF instead of trusting a fixture name or a unit-test-only counter.
    dense_pdf = root / "dense-vector.pdf"
    dense_markdown = root / "dense-vector.md"
    dense_paths = b"0 0 m 10 10 l S\n" * 10_000
    dense_pdf.write_bytes(pdf_fixture_bytes(dense_paths + b"BT /F1 10 Tf 1 0 0 1 20 20 Tm (DENSE_NATIVE_TEXT) Tj ET\n"))
    dense_started = time.monotonic()
    dense_result = invoke(cli, ["export", str(dense_pdf), "--profile", "readable", "--output", str(dense_markdown), "--ocr", "off"],
                          allowed=(0, 1), experimental=True)
    dense_duration_ms = round((time.monotonic() - dense_started) * 1000)
    dense_bytes = dense_markdown.stat().st_size if dense_markdown.is_file() else None
    if (dense_result.returncode not in (0, 1) or dense_bytes is None or dense_bytes > 128 * 1024
            or dense_duration_ms > 5000 or r"DENSE\_NATIVE\_TEXT" not in dense_markdown.read_text(encoding="utf-8")):
        raise RuntimeError(f"dense vector PDF violated bounded/native-text/runtime contract (exit={dense_result.returncode}, markdown_bytes={dense_bytes}, duration_ms={dense_duration_ms})")
    evidence.append({
        "kind": "bounded", "fixture": "dense-vector-10000", "status": "pass", "critical": True,
        "command": ["export", "dense-vector.pdf", "--profile", "readable"],
        "fixture_sha256": hashlib.sha256(dense_pdf.read_bytes()).hexdigest(),
        "output_sha256": hashlib.sha256(dense_markdown.read_bytes()).hexdigest(),
        "exit_code": dense_result.returncode, "diagnostics": dense_result.stdout.splitlines(),
        "markdown_bytes": dense_bytes, "duration_ms": dense_duration_ms, "max_duration_ms": 5000,
        "assertions": ["markdown-at-most-128KiB", "native-text-retained", "runtime-bound"],
    })
    return evidence


def exercise_capability_ux(cli: Path) -> str:
    """Capability guidance and help are public CLI contracts, including without OCR."""
    doctor = invoke(cli, ["doctor", "--json"], allowed=(0, 1))
    help_results = [invoke(cli, command, allowed=(0,)) for command in (["--help"], ["export", "--help"], ["doctor", "--help"], ["render", "--help"], ["restore", "--help"])]
    try:
        payload = json.loads(doctor.stdout)
    except json.JSONDecodeError as error:
        raise RuntimeError(f"doctor --json did not emit JSON: {error}") from error
    capabilities = payload.get("capabilities") if isinstance(payload, dict) else None
    required_ids = {"docx-readable", "xlsx-readable", "pptx-readable", "pdf-text", "ocr-engine", "ocr-jpn", "ocr-eng", "ocr-native", "pdf-rasterizer", "mermaid-render"}
    valid_statuses = {"ready", "partial", "unavailable"}
    ids = [item.get("id") for item in capabilities if isinstance(item, dict)] if isinstance(capabilities, list) else []
    valid_capabilities = (isinstance(payload, dict) and payload.get("schema_version") == "1"
                          and len(ids) == len(capabilities) == len(set(ids)) and required_ids.issubset(ids)
                          and all(isinstance(item, dict) and item.get("status") in valid_statuses for item in capabilities))
    if not valid_capabilities or any(not result.stdout.strip() for result in help_results):
        raise RuntimeError("doctor/help capability contract was not satisfied")
    return "passed"




# Match escaped characters and backtick code spans before link syntax. This also
# skips the backtick-fenced examples used in packaged guides; their literal
# [label](target) text does not refer to a packaged file.
MARKDOWN_LINK_PATTERN = re.compile(
    r"\\[^\r\n]|(?<!`)(?P<code>`+)(?!`)[\s\S]*?(?<!`)(?P=code)(?!`)"
    r"|\[[^\]]*\]\((?P<target>[^)]+)\)"
)


def verify_local_markdown_links(package_root: Path) -> None:
    resolved_root = package_root.resolve()
    documents: list[Path] = []
    visited_directories: set[Path] = set()
    for current, directory_names, file_names in os.walk(
        resolved_root, topdown=True, followlinks=True
    ):
        current_path = Path(current)
        resolved_current = current_path.resolve()
        try:
            resolved_current.relative_to(resolved_root)
        except ValueError as exception:
            raise RuntimeError(
                f"packaged Markdown directory escapes package root: {current_path}"
            ) from exception
        if resolved_current in visited_directories:
            directory_names.clear()
            continue
        visited_directories.add(resolved_current)

        safe_directories: list[str] = []
        for directory_name in sorted(directory_names):
            directory = current_path / directory_name
            resolved_directory = directory.resolve()
            try:
                resolved_directory.relative_to(resolved_root)
            except ValueError as exception:
                raise RuntimeError(
                    f"packaged Markdown directory escapes package root: {directory}"
                ) from exception
            if resolved_directory not in visited_directories:
                safe_directories.append(directory_name)
        directory_names[:] = safe_directories
        documents.extend(
            current_path / file_name
            for file_name in sorted(file_names)
            if file_name.lower().endswith(".md")
        )

    for document in sorted(documents):
        resolved_document = document.resolve()
        try:
            resolved_document.relative_to(resolved_root)
        except ValueError as exception:
            raise RuntimeError(
                f"packaged Markdown document escapes package root: {document}"
            ) from exception

        for match in MARKDOWN_LINK_PATTERN.finditer(resolved_document.read_text(encoding="utf-8")):
            if match.group("target") is None:
                continue
            target = match.group("target").strip().strip("<>").split("#", 1)[0]
            lowered_target = target.lower()
            if not target or target.startswith("#") or lowered_target.startswith("mailto:"):
                continue
            if lowered_target.startswith("file:"):
                raise RuntimeError(
                    f"packaged Markdown file URI is not allowed in {document}: {target}"
                )
            if lowered_target.startswith(("http://", "https://")) or "://" in target:
                continue
            resolved_target = (resolved_document.parent / target).resolve()
            try:
                resolved_target.relative_to(resolved_root)
            except ValueError as exception:
                raise RuntimeError(
                    f"packaged Markdown link escapes package root in {document}: {target}"
                ) from exception
            if not resolved_target.exists():
                raise RuntimeError(f"broken packaged Markdown link in {document}: {target}")


def verify_cli_launcher(cli: Path, expected_version: str) -> None:
    launcher = cli.parent / ("docredock.cmd" if os.name == "nt" else "docredock")
    if not launcher.is_file():
        raise RuntimeError(f"distribution is missing the documented CLI launcher: {launcher.name}")
    if os.name != "nt" and not os.access(launcher, os.X_OK):
        raise RuntimeError("documented CLI launcher is not executable")
    command = ["cmd", "/d", "/c", str(launcher), "--version"] if os.name == "nt" else [str(launcher), "--version"]
    result = subprocess.run(command, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            timeout=30, check=False)
    if result.returncode != 0 or not result.stdout.strip().startswith(f"DocRedock {expected_version}"):
        raise RuntimeError(f"documented CLI launcher failed: {result.stdout.strip()}")


def exercise_linux_install(package_root: Path, expected_version: str) -> None:
    if not sys.platform.startswith("linux") or not (package_root / "install.sh").is_file():
        return
    with tempfile.TemporaryDirectory(prefix="docredock-install-smoke-") as temporary:
        temporary_root = Path(temporary)
        prefix = temporary_root / "prefix"
        outside = temporary_root / "outside"
        outside.mkdir()

        prefix_link = temporary_root / "prefix-link"
        prefix_link.symlink_to(outside, target_is_directory=True)
        rejected = subprocess.run([str(package_root / "install.sh"), "--prefix", str(prefix_link)],
                                  text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  timeout=30, check=False)
        if rejected.returncode == 0 or any(outside.iterdir()):
            raise RuntimeError("Linux installer accepted a symlinked prefix")

        desktop_target = outside / "desktop-target"
        desktop_target.write_text("outside sentinel", encoding="utf-8")
        desktop = prefix / "share" / "applications" / "docredock.desktop"
        desktop.parent.mkdir(parents=True)
        desktop.symlink_to(desktop_target)
        rejected = subprocess.run([str(package_root / "install.sh"), "--prefix", str(prefix)],
                                  text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  timeout=30, check=False)
        if rejected.returncode == 0 or desktop_target.read_text(encoding="utf-8") != "outside sentinel":
            raise RuntimeError("Linux installer accepted a symlinked desktop entry")
        desktop.unlink()
        shutil.rmtree(prefix)

        unmanaged_application = prefix / "lib" / "docredock"
        unmanaged_application.mkdir(parents=True)
        unmanaged_sentinel = unmanaged_application / "sentinel"
        unmanaged_sentinel.write_text("unmanaged application", encoding="utf-8")
        rejected = subprocess.run([str(package_root / "install.sh"), "--prefix", str(prefix)],
                                  text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  timeout=30, check=False)
        if (rejected.returncode == 0 or
                unmanaged_sentinel.read_text(encoding="utf-8") != "unmanaged application" or
                (prefix / "bin" / "docredock").exists()):
            raise RuntimeError("Linux installer replaced an unmanaged application directory")
        shutil.rmtree(prefix)

        unmanaged_icon = prefix / "share" / "icons" / "hicolor" / "256x256" / "apps" / "docredock.png"
        unmanaged_icon.parent.mkdir(parents=True)
        unmanaged_icon.write_text("unmanaged icon", encoding="utf-8")
        rejected = subprocess.run([str(package_root / "install.sh"), "--prefix", str(prefix)],
                                  text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  timeout=30, check=False)
        if (rejected.returncode == 0 or
                unmanaged_icon.read_text(encoding="utf-8") != "unmanaged icon" or
                (prefix / "lib" / "docredock").exists()):
            raise RuntimeError("Linux installer replaced an unmanaged icon")
        shutil.rmtree(prefix)

        subprocess.run([str(package_root / "install.sh"), "--prefix", str(prefix)],
                       text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                       timeout=30, check=True)
        launcher = prefix / "bin" / "docredock"
        desktop = prefix / "share" / "applications" / "docredock.desktop"
        marker = prefix / "lib" / "docredock" / ".docredock-managed"
        if not launcher.exists() or not desktop.is_file():
            raise RuntimeError("Linux installer did not create CLI and desktop launchers")
        for name in (
            "THIRD-PARTY-NOTICES.txt", "RUST-DESKTOP-FONT-NOTICES.txt",
            "RUST-DESKTOP-TLS-NOTICES.txt", "RUST-RENDER-NOTICES.txt",
        ):
            package_notice = package_root / name
            if package_notice.is_file() and (marker.parent / name).read_bytes() != package_notice.read_bytes():
                raise RuntimeError(f"Linux installer changed {name}")
        if marker.read_text(encoding="utf-8") != "DocRedock-managed-install-v1\n":
            raise RuntimeError("Linux installer did not create the exact ownership marker")
        if f"Exec={prefix}/bin/docredock-gui" not in desktop.read_text(encoding="utf-8"):
            raise RuntimeError("Linux desktop entry does not contain the installed absolute GUI path")
        result = subprocess.run([str(launcher), "--version"], text=True, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, timeout=30, check=False)
        if result.returncode != 0 or not result.stdout.strip().startswith(f"DocRedock {expected_version}"):
            raise RuntimeError("installed Linux CLI launcher failed")

        marker.unlink()
        rejected = subprocess.run([str(package_root / "uninstall.sh"), "--prefix", str(prefix)],
                                  text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  timeout=30, check=False)
        if rejected.returncode == 0 or not launcher.exists() or not desktop.exists():
            raise RuntimeError("Linux uninstaller accepted a missing ownership marker")
        marker.write_text("tampered\n", encoding="utf-8")
        rejected = subprocess.run([str(package_root / "uninstall.sh"), "--prefix", str(prefix)],
                                  text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  timeout=30, check=False)
        if rejected.returncode == 0 or not launcher.exists() or not desktop.exists():
            raise RuntimeError("Linux uninstaller accepted a tampered ownership marker")
        marker.write_text("DocRedock-managed-install-v1\n", encoding="utf-8")

        external_docs = outside / "external-docs"
        external_docs.mkdir()
        sentinel = external_docs / "sentinel"
        sentinel.write_text("keep", encoding="utf-8")
        installed_docs = prefix / "lib" / "docredock" / "docs"
        if installed_docs.exists():
            shutil.rmtree(installed_docs)
        installed_docs.symlink_to(external_docs, target_is_directory=True)
        rejected = subprocess.run([str(package_root / "uninstall.sh"), "--prefix", str(prefix)],
                                  text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  timeout=30, check=False)
        if rejected.returncode == 0 or not sentinel.is_file() or not launcher.exists():
            raise RuntimeError("Linux uninstaller accepted a symlinked managed directory")
        installed_docs.unlink()

        subprocess.run([str(package_root / "uninstall.sh"), "--prefix", str(prefix)],
                       text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                       timeout=30, check=True)
        if launcher.exists() or desktop.exists():
            raise RuntimeError("Linux uninstaller left managed launchers behind")


def smoke_rust_distribution(cli: Path, gui: Path, expected_version: str, gui_mode: str) -> str:
    checksum = inspect_distribution(cli.parent)
    font_notices = (cli.parent / "RUST-DESKTOP-FONT-NOTICES.txt").read_text(encoding="utf-8")
    if any(name not in font_notices for name in (
        "Hack-Regular.txt", "UFL.txt", "OFL.txt", "emoji-icon-font-mit-license.txt", "egui-icons.txt",
    )):
        raise RuntimeError("Rust package is missing bundled font notices")
    tls_notices = (cli.parent / "RUST-DESKTOP-TLS-NOTICES.txt").read_text(encoding="utf-8")
    if any(f"{name} " not in tls_notices for name in (
        "ring", "rustls", "rustls-pki-types", "rustls-webpki",
        "ureq", "ureq-proto", "webpki-roots",
    )):
        raise RuntimeError("Rust package is missing bundled TLS notices")
    render_notices = (cli.parent / "RUST-RENDER-NOTICES.txt").read_text(encoding="utf-8")
    if any(f"{name} " not in render_notices for name in (
        "pulldown-cmark", "pulldown-cmark-escape", "ttf-parser", "unicase",
    )):
        raise RuntimeError("Rust package is missing renderer dependency notices")
    for executable in (cli, gui):
        version = invoke(executable, ["--version"], allowed=(0,))
        if version.stdout.strip() not in (
            f"DocRedock {expected_version}",
            f"DocRedock {expected_version}-public-beta",
        ):
            raise RuntimeError(f"unexpected {executable.name} version: {version.stdout.strip()}")
    verify_cli_launcher(cli, expected_version)
    inspect_gui_binary(cli)
    inspect_gui_binary(gui)
    if sys.platform.startswith("linux"):
        for script in ("install.sh", "uninstall.sh"):
            path = cli.parent / script
            if not path.is_file() or not os.access(path, os.X_OK):
                raise RuntimeError(f"Rust package is missing executable {script}")
    exercise_linux_install(cli.parent, expected_version)
    if gui_mode == "startup":
        exercise_gui(gui)

    with tempfile.TemporaryDirectory(prefix="docredock-rust-release-") as temporary:
        root = Path(temporary)
        source = root / "sample.docx"
        markdown = root / "sample.md"
        restored = root / "restored.docx"
        create_docx(source)
        invoke(cli, ["export", str(source), "--profile", "roundtrip",
                     "--sidecar", "zip", "-o", str(markdown)], allowed=(0,), experimental=True)
        visible = markdown.read_text(encoding="utf-8")
        if "Before" not in visible or HIDDEN_SENTINELS["docx"] in visible:
            raise RuntimeError("Rust round-trip projection violates its visible text contract")
        invoke(cli, ["preflight", str(markdown)], allowed=(0,), experimental=True)
        invoke(cli, ["restore", str(markdown), "--output", str(restored)], allowed=(0,), experimental=True)
        if source.read_bytes() != restored.read_bytes():
            raise RuntimeError("Rust package failed byte-identical restoration")

        messages = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize",
             "params": {"protocolVersion": "2025-06-18"}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "export_markdown",
                "arguments": {"path": str(source), "output_dir": str(root / "mcp"),
                              "content_policy": "sanitized", "revisions": "final"},
            }},
        ]
        mcp = subprocess.run(
            [str(cli), "mcp"], text=True, encoding="utf-8", capture_output=True,
            input="".join(json.dumps(message) + "\n" for message in messages),
            timeout=30, check=True,
        )
        replies = {reply["id"]: reply["result"]
                   for reply in map(json.loads, mcp.stdout.splitlines())}
        tools = {tool["name"] for tool in replies[2]["tools"]}
        required = {"export_markdown", "export_html", "export_ai_package", "package_review",
                    "package_search", "package_read", "read_source"}
        if replies[1]["protocolVersion"] != "2025-06-18" or not required <= tools:
            raise RuntimeError("Rust package failed MCP negotiation or omitted a document tool")
        exported = replies[3]
        if exported.get("isError") or exported["structuredContent"]["results"][0]["output_format"] != "markdown":
            raise RuntimeError("Rust MCP did not return the expected Markdown result")
        if HIDDEN_SENTINELS["docx"] in json.dumps(exported):
            raise RuntimeError("Rust MCP included hidden source text")
    print("Rust distribution passed launcher, install, round-trip, and MCP checks.")
    if checksum is None:
        raise RuntimeError("the Rust distribution must have a verified checksum manifest")
    return checksum


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--gui", required=True, type=Path)
    parser.add_argument("--gui-mode", choices=("startup", "binary"), default="startup")
    parser.add_argument("--runtime", choices=("rust",), default="rust")
    parser.add_argument("--expected-version", required=True, help="release version without the v prefix")
    parser.add_argument("--evidence-json", type=Path, default=Path("artifacts/visual-semantics-evidence.json"))
    parser.add_argument("--release-parity", action="store_true", help="Run the existing full release gates on an extracted Rust distribution.")
    parser.add_argument("--rid", default=os.environ.get("RELEASE_RID", "unknown"))
    args = parser.parse_args()
    cli = args.cli.resolve()
    gui = args.gui.resolve()
    if not cli.is_file() or not gui.is_file():
        raise SystemExit("extracted GUI and CLI executables are required")
    package_checksum = smoke_rust_distribution(cli, gui, args.expected_version, args.gui_mode)
    if not args.release_parity:
        return 0
    verify_local_markdown_links(cli.parent)
    blocked = invoke(cli, ["restore", "missing.md"], allowed=(4,))
    if "DOCREDOCK_ENABLE_EXPERIMENTAL=1" not in blocked.stdout:
        raise RuntimeError("experimental command did not explain the opt-in environment variable")

    with tempfile.TemporaryDirectory(prefix="docredock-release-smoke-") as temporary:
        root = Path(temporary)
        docx_projection = exercise_format(root, cli, "docx", "word/document.xml", create_docx)
        exercise_format(root, cli, "xlsx", "xl/worksheets/sheet1.xml", create_xlsx)
        exercise_format(root, cli, "pptx", "ppt/slides/slide1.xml", create_pptx)
        rust_review_evidence = exercise_rust_review_exports(root, cli)
        visual_evidence = exercise_visual_semantics(root, cli)
        pdf_semantic_cases = exercise_pdf_render(root, cli)
        exercise_pack_and_tamper(root, cli, docx_projection)
        exercise_output_collision_guard(root, cli)
        exercise_literal_markdown_syntax(root, cli)
    doctor_capability_status = exercise_capability_ux(cli)

    gui_result = "GUI binary integrity/architecture and startup" if args.gui_mode == "startup" else "GUI binary integrity/architecture"
    qa_evidence = build_evidence(
        tag=f"v{args.expected_version}",
        version=args.expected_version,
        cases=visual_evidence["metric_cases"],
        corpus=generate_perturbation_corpus(),
    )
    failed_tiers = [tier for tier, item in qa_evidence["tiers"].items() if not item["gate"]["passed"]]
    failed_formats = [name for name, item in qa_evidence["formats"].items() if not item["gate"]["passed"]]
    determinism_failures = visual_evidence["determinism_failures"]
    qa_status = "failed" if failed_tiers or failed_formats or determinism_failures else "passed"
    evidence = {
        "tag": qa_evidence["tag"],
        "version": qa_evidence["version"],
        "schema_version": qa_evidence["schema_version"],
        "metrics": qa_evidence["metrics"],
        "tiers": qa_evidence["tiers"],
        "formats": qa_evidence["formats"],
        "execution": qa_evidence["execution"],
        "perturbation_corpus": qa_evidence["perturbation_corpus"],
        "target_version": args.expected_version,
        "commit": os.environ.get("GITHUB_SHA", "local"),
        "product_source_commit": os.environ.get("PRODUCT_SOURCE_COMMIT", os.environ.get("GITHUB_SHA", "local")),
        "runtime": args.runtime,
        "release_workflow_commit": os.environ.get("RELEASE_WORKFLOW_COMMIT", os.environ.get("GITHUB_SHA", "local")),
        "rid": args.rid,
        "distribution_kind": "extracted-package",
        "package_checksum_sha256": package_checksum,
        "doctor_capability_status": doctor_capability_status,
        "pdf_semantic_cases": pdf_semantic_cases,
        "rust_review_exports": rust_review_evidence,
        "visual_semantics": {
            "fixture_families": ["docx", "xlsx", "pptx", "pdf"],
            "assertion": "structured Mermaid graph smoke plus fallback diagnostics",
            "inference_modes": list(INFERENCE_MODES),
            "relation_assertions": visual_evidence["relation_assertions"],
            "mode_checks": visual_evidence["tier_metrics"],
            "determinism_failures": determinism_failures,
            "metrics": qa_evidence["metrics"],
            "tiers": qa_evidence["tiers"],
            "formats": qa_evidence["formats"],
            "execution": qa_evidence["execution"],
            "status": qa_status,
        },
        "status": qa_status,
    }
    args.evidence_json.parent.mkdir(parents=True, exist_ok=True)
    args.evidence_json.write_text(json.dumps(evidence, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    if failed_tiers or failed_formats or determinism_failures:
        print(f"Visual semantics evidence: {args.evidence_json}")
        reasons = []
        if failed_tiers:
            reasons.append("metric gates failed: " + ", ".join(failed_tiers))
        if failed_formats:
            reasons.append("format gates failed: " + ", ".join(failed_formats))
        if determinism_failures:
            reasons.append("non-deterministic cases: " + ", ".join(determinism_failures))
        raise RuntimeError("visual semantics " + "; ".join(reasons)
                           + f"; failed evidence written to {args.evidence_json}")
    distribution_result = "package checksums/font exclusion" if package_checksum is not None else "direct-publish font exclusion"
    print(f"Release smoke test passed for v{args.expected_version} versioning, experimental gating, hidden-content policies, DOCX/XLSX/PPTX readable export, structured visual-semantics smoke, F0/F1 restore, Japanese PDF rendering, {distribution_result}, pack/unpack, tamper rejection, literal Markdown-syntax text integrity, hard-link output-collision rejection, and {gui_result}.")
    if package_checksum is not None:
        print(f"Verified package checksum manifest SHA-256: {package_checksum}")
    else:
        print("Direct publish outputs checked; checksum verification remains mandatory for extracted-package smoke.")
    print(f"Visual semantics evidence: {args.evidence_json}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
