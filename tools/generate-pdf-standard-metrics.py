#!/usr/bin/env python3
"""Generate the Rust PDF ASCII advance table from pinned PDF.js data."""
import argparse
import hashlib
import json
import re
import textwrap
from pathlib import Path
from urllib.request import urlopen

REVISION = "ae842e1c3a75b34344e5c37ca09e497bc49a0d24"
BASE = f"https://raw.githubusercontent.com/mozilla/pdf.js/{REVISION}/src/core/"
HASHES = {
    "metrics.js": "7958e89725c43a152222d5cb6b3b6fcaa6d7995bd9bd6fe18e26d726f56a2a0c",
    "encodings.js": "eee7b0b49fbf0c27fd1765abeea43621c23da3d1a8a592ad0e5ddfe6743658e3",
}
FONTS = ("Helvetica", "Helvetica-Bold", "Helvetica-Oblique", "Helvetica-BoldOblique",
         "Times-Roman", "Times-Bold", "Times-Italic", "Times-BoldItalic")
TARGET = Path(__file__).resolve().parents[1] / "src/DocRedock.App/src/pdf_standard_widths.rs"


def read(name, directory):
    if directory:
        data = (directory / name).read_bytes()
    else:
        with urlopen(BASE + name, timeout=30) as response:
            data = response.read()
    if hashlib.sha256(data).hexdigest() != HASHES[name]:
        raise ValueError(f"Unexpected upstream data: {name}")
    return data.decode("utf-8")


def generate(metrics, encodings):
    font_pattern = r't(?:\.([A-Za-z]+)|\["([A-Za-z-]+)"\]) = getLookupTableFactory\(function \(t\) \{(.*?)\n  \}\);'
    widths = {}
    for match in re.finditer(font_pattern, metrics, re.S):
        font = match[1] or match[2]
        if font in FONTS:
            entries = re.findall(r't\.([A-Za-z0-9]+) = (\d+);', match[3])
            widths[font] = dict(entries)
            if len(entries) != 315 or len(widths[font]) != len(entries):
                raise ValueError(f"Unexpected glyph table for {font}")
    match = re.search(r"const WinAnsiEncoding = (\[.*?\]);", encodings, re.S)
    win_ansi = json.loads(match[1])
    if len(win_ansi) != 256:
        raise ValueError("Unexpected WinAnsi table length")
    glyphs = win_ansi[32:127] + ["quoteright", "quoteleft"]
    lines = [
        "// Copyright 2012 Mozilla Foundation. Apache-2.0. See THIRD-PARTY-NOTICES.txt.",
        f"// Derived from PDF.js at {REVISION}.",
        "// Regenerate with tools/generate-pdf-standard-metrics.py.",
        "// Entries 95 and 96 represent StandardEncoding's quote glyphs.",
        "",
        "pub(super) const ASCII_WIDTHS: [[u16; 97]; 8] = [",
    ]
    for font in FONTS:
        lines.append("    [")
        row = ", ".join(widths[font][glyph] for glyph in glyphs) + ","
        lines.extend(textwrap.wrap(row, width=100, initial_indent="        ", subsequent_indent="        "))
        lines.append("    ],")
    return "\n".join([*lines, "];", ""])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input-dir", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    content = generate(read("metrics.js", args.input_dir), read("encodings.js", args.input_dir))
    if args.check:
        if TARGET.read_text(encoding="utf-8") != content:
            raise SystemExit(f"Generated table differs: {TARGET}")
    else:
        TARGET.write_text(content, encoding="utf-8", newline="\n")
    print("Rust PDF ASCII advance table verified." if args.check else "Rust PDF ASCII advance table generated.")


if __name__ == "__main__":
    main()
