"""Read font and dependency notices from the locked Rust crates."""

import argparse
import json
import re
from pathlib import Path
import subprocess
import sys


REDISTRIBUTION_LICENSES = {
    "BSL-1.0", "CDLA-Permissive-2.0", "ISC", "Ubuntu-font-1.0", "Unicode-3.0", "Zlib",
}
# The published crate archives below omit their upstream license files.
VENDORED_NOTICES = {
    # clipboard-win commit ed27008ae5d1f10cfbb266de039f0fb35fd05a56
    ("clipboard-win", "5.4.3"): "clipboard-win-5.4.3-LICENSE.txt",
    # objc2 commits 8852b424193ca41602281b3d7540d7c8ed51e49a and
    # 7b1abfd750a2cacaea71d6a56ecfb83cb7de560b have identical LICENSE.md.
    # The Apache-2.0 option's full text already ships in THIRD-PARTY-NOTICES.txt.
    ("dispatch2", "0.3.1"): "objc2-LICENSE.md",
    ("objc2-app-kit", "0.3.2"): "objc2-LICENSE.md",
    ("objc2-core-foundation", "0.3.2"): "objc2-LICENSE.md",
    ("objc2-core-graphics", "0.3.2"): "objc2-LICENSE.md",
    ("objc2-core-text", "0.3.2"): "objc2-LICENSE.md",
    ("objc2-io-surface", "0.3.2"): "objc2-LICENSE.md",
}
TLS_PACKAGES = (
    "ring", "rustls", "rustls-pki-types", "rustls-webpki",
    "ureq", "ureq-proto", "webpki-roots",
)
RENDER_PACKAGES = (
    "arrayref", "base64", "data-url", "float-cmp", "fontdb", "harfrust", "imagesize",
    "pico-args", "pulldown-cmark", "pulldown-cmark-escape", "resvg", "rgb",
    "roxmltree", "simplecss", "slotmap", "strict-num", "svgtypes", "tiny-skia",
    "tiny-skia-path", "ttf-parser", "unicase", "unicode-bidi", "unicode-linebreak",
    "unicode-script", "unicode-vo", "usvg", "version_check", "xmlwriter",
)


def write_notices(package, files):
    for path in files:
        print(f"{package['name']} {package['version']} / {path.name}\n")
        print(path.read_text(encoding="utf-8").strip())
        print()


def cargo_metadata(manifest, host, features=()):
    data = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1",
         "--manifest-path", manifest, "--filter-platform", host, *features],
    )
    return json.loads(data)


def release_dependencies(metadata):
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    pending = [metadata["resolve"]["root"]]
    visited = set()
    while pending:
        package_id = pending.pop()
        if package_id in visited:
            continue
        visited.add(package_id)
        yield packages[package_id]
        pending.extend(
            dep["pkg"] for dep in nodes[package_id]["deps"]
            if any(kind["kind"] != "dev" for kind in dep["dep_kinds"])
        )


def redistribution_files(package):
    directory = Path(package["manifest_path"]).parent
    if package["name"] == "epaint_default_fonts":
        return [directory / "fonts" / "UFL.txt"]
    files = {
        path for prefix in ("LICENSE", "COPYRIGHT", "NOTICE")
        for path in directory.glob(f"{prefix}*") if path.is_file()
    }
    if package["license_file"]:
        files.add(directory / package["license_file"])
    if files:
        return sorted(files)
    vendored = VENDORED_NOTICES.get((package["name"], package["version"]))
    if vendored:
        return [Path(__file__).resolve().parents[1] / "licenses" / vendored]
    raise RuntimeError(f"missing license files for {package['name']} {package['version']}")


def write_redistribution_notices(cli_metadata, desktop_metadata):
    packages = {}
    for metadata in (cli_metadata, desktop_metadata):
        for package in release_dependencies(metadata):
            license_ids = re.findall(r"[A-Za-z0-9.-]+", package["license"] or "")
            if REDISTRIBUTION_LICENSES.intersection(license_ids):
                packages[package["id"]] = package

    print("Rust distribution dependency notices")
    for package in sorted(packages.values(), key=lambda item: (item["name"], item["version"], item["id"])):
        print(f"\n{package['name']} {package['version']} [{package['license']}]")
        write_notices(package, redistribution_files(package))


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("manifest")
    parser.add_argument("host")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--tls", action="store_true")
    scope.add_argument("--render", action="store_true")
    scope.add_argument("--redistribution", metavar="CLI_MANIFEST")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    metadata = cargo_metadata(args.manifest, args.host)
    if args.redistribution:
        cli = cargo_metadata(args.redistribution, args.host, ("--features", "release-cli"))
        write_redistribution_notices(cli, metadata)
        return
    packages = metadata["packages"]
    dependencies = TLS_PACKAGES if args.tls else RENDER_PACKAGES if args.render else ()
    if args.render and "linux" in args.host:
        dependencies += ("fontconfig-parser",)
    if dependencies:
        for name in dependencies:
            matching = [package for package in packages if package["name"] == name]
            if not matching:
                raise RuntimeError(f"missing dependency {name}")
            for package in matching:
                directory = Path(package["manifest_path"]).parent
                licenses = sorted(path for path in directory.glob("LICENSE*") if path.is_file())
                if not licenses:
                    raise RuntimeError(f"missing license files for {name}")
                write_notices(package, licenses)
        return
    (package,) = (
        package for package in packages if package["name"] == "epaint_default_fonts"
    )
    fonts = Path(package["manifest_path"]).parent / "fonts"
    names = (
        "Hack-Regular.txt",
        "UFL.txt",
        "OFL.txt",
        "emoji-icon-font-mit-license.txt",
        "egui-icons.txt",
    )
    write_notices(package, (fonts / name for name in names))


if __name__ == "__main__":
    main()
