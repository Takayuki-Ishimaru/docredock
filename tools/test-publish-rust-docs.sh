#!/usr/bin/env bash
# Self-contained, non-destructive synthetic packager test for tools/publish-rust.sh.
# Stubs cargo, rustc, and notice generation. Performs no real builds.
set -euo pipefail

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT HUP INT TERM

failures=0
pass() { printf 'PASS: %s\n' "$1"; }
fail() { printf 'FAIL: %s\n' "$1" >&2; failures=$((failures + 1)); }
check() { if [ "$2" = "$3" ]; then pass "$1"; else fail "$1 (got '$2' want '$3')"; fi; }

# Build a throwaway repository fixture from read-only copies of the real repo.
make_repo() {
  local root=$1
  mkdir -p "$root/tools" "$root/release-docs" "$root/docs/ja" "$root/docs/en" \
    "$root/docs/reference" "$root/docs/examples" \
    "$root/src/DocRedock.App" "$root/src/DocRedock.Desktop" \
    "$root/assets/brand/docredock/app-icons/png"
  cp -- "$repo_root/tools/publish-rust.sh" "$repo_root/tools/rust-font-notices.py" "$root/tools/"
  [ -f "$repo_root/tools/linux-install.sh" ] && cp -- "$repo_root/tools/linux-install.sh" "$root/tools/linux-install.sh"
  [ -f "$repo_root/tools/linux-uninstall.sh" ] && cp -- "$repo_root/tools/linux-uninstall.sh" "$root/tools/linux-uninstall.sh"
  cp -- "$repo_root/LICENSE" "$repo_root/SECURITY.md" "$repo_root/THIRD-PARTY-NOTICES.txt" "$root/"
  cp -- "$repo_root"/release-docs/PACKAGE_QUICKSTART_RUST*.md "$root/release-docs/"
  cp -- "$repo_root"/release-docs/RELEASE_NOTES_v*.md "$root/release-docs/"
  cp -- "$repo_root"/docs/ja/*.md "$root/docs/ja/"
  cp -- "$repo_root"/docs/en/*.md "$root/docs/en/"
  cp -- "$repo_root"/docs/reference/*.md "$root/docs/reference/"
  cp -- "$repo_root"/docs/examples/ai_package_reader.py "$root/docs/examples/"
  cp -- "$repo_root/docs/FORMAT_CAPABILITY_MATRIX.md" "$root/docs/"
  printf 'version = "0.3.10"\n' > "$root/src/DocRedock.App/Cargo.toml"
  printf 'version = "0.3.10"\n' > "$root/src/DocRedock.Desktop/Cargo.toml"
  : > "$root/src/DocRedock.App/Cargo.lock"
  : > "$root/src/DocRedock.Desktop/Cargo.lock"
  for size in 16 32 128 256 512 1024; do
    : > "$root/assets/brand/docredock/app-icons/png/DocRedock-appicon-${size}x${size}.png"
  done
}

# Stub toolchain: rustc reports the host, cargo "builds" the binaries, python emits notices.
make_stubs() {
  local bin=$1 sysroot=$2 host=$3 cli_version=$4
  mkdir -p "$bin" "$sysroot/share/doc/rust"
  printf 'library-notice\n' > "$sysroot/share/doc/rust/COPYRIGHT-library.html"
  cat > "$bin/rustc" <<EOF
#!/usr/bin/env bash
case "\$1" in
  -vV) printf 'host: %s\n' "$host" ;;
  --print) printf '%s\n' "$sysroot" ;;
esac
EOF
  cat > "$bin/docredock-cli" <<EOF
#!/usr/bin/env bash
printf 'DocRedock %s\n' "$cli_version"
EOF
  chmod +x "$bin/docredock-cli"
  cat > "$bin/cargo" <<EOF
#!/usr/bin/env bash
if [ "\$1" = build ]; then
  out="\${CARGO_TARGET_DIR:?}/release"
  mkdir -p "\$out"
  cp "$bin/docredock-cli" "\$out/docredock-rust"
  cp "$bin/docredock-cli" "\$out/docredock-rust.exe"
  printf 'gui-binary\n' > "\$out/docredock-desktop-rust"
  printf 'gui-binary\n' > "\$out/docredock-desktop-rust.exe"
  chmod +x "\$out/docredock-rust" "\$out/docredock-rust.exe"
fi
EOF
  cat > "$bin/python" <<EOF
#!/usr/bin/env bash
if [ "\$4" = --redistribution ]; then
  [ "\${DOCREDOCK_TEST_FAIL_NOTICES:-0}" != 1 ] || exit 7
  printf 'stub-redistribution-notices\n'
else
  printf 'stub-notices\n'
fi
EOF
  cp -- "$bin/python" "$bin/python3"
  cat > "$bin/docredock-rust" <<EOF
#!/usr/bin/env bash
printf 'DocRedock %s\n' "$cli_version"
EOF
  cp -- "$bin/docredock-rust" "$bin/docredock-rust.exe"
  chmod +x "$bin"/*
}

# Verify every documented path in the output matches the source bytes, plus the sign marker.
verify_docs() {
  local root=$1 out=$2 version=$3 label=$4 missing=0
  local pairs=(
    "release-docs/PACKAGE_QUICKSTART_RUST.md:QUICKSTART.ja.md"
    "release-docs/PACKAGE_QUICKSTART_RUST.en.md:QUICKSTART.en.md"
    "docs/FORMAT_CAPABILITY_MATRIX.md:docs/FORMAT_CAPABILITY_MATRIX.md"
    "docs/reference/ai-package.md:docs/reference/ai-package.md"
    "docs/reference/revision-defaults.md:docs/reference/revision-defaults.md"
    "docs/examples/ai_package_reader.py:docs/examples/ai_package_reader.py"
    "release-docs/RELEASE_NOTES_v${version}.md:release-docs/RELEASE_NOTES_v${version}.md"
    "release-docs/RELEASE_NOTES_v${version}.en.md:release-docs/RELEASE_NOTES_v${version}.en.md"
  )
  local lang name
  for lang in ja en; do
    for name in experimental-features.md quick-tasks.md security-and-privacy.md supported-features.md user-guide.md; do
      pairs+=("docs/$lang/$name:docs/$lang/$name")
    done
  done
  local pair src dst
  for pair in "${pairs[@]}"; do
    src="$root/${pair%%:*}"; dst="$out/${pair##*:}"
    if [ -f "$dst" ] && cmp -s "$src" "$dst"; then :; else
      fail "$label: byte mismatch or missing ${pair##*:}"; missing=1
    fi
  done
  [ "$missing" = 0 ] && pass "$label: documented paths match source bytes"
  if [ -e "$out/release-docs/PACKAGE_QUICKSTART_RUST.md" ] || [ -e "$out/release-docs/PACKAGE_QUICKSTART_RUST.en.md" ]; then
    fail "$label: quickstarts must use archive-root links"
  else
    pass "$label: quickstarts are staged only at the archive root"
  fi
  if { cat "$root/THIRD-PARTY-NOTICES.txt"; printf '\nstub-redistribution-notices\n'; } |
     cmp -s - "$out/THIRD-PARTY-NOTICES.txt"; then
    pass "$label: original and generated third-party notices staged together"
  else
    fail "$label: third-party notices missing or changed"
  fi
  if [ -f "$out/SIGNING-STATUS.json" ]; then pass "$label: sign marker present"; else fail "$label: sign marker missing"; fi
}

run_case() {
  local label=$1 host=$2 version=$3 outdir=$4
  local root="$scratch/repo-$label" bin="$scratch/bin-$label" sysroot="$scratch/sys-$label"
  make_repo "$root"
  make_stubs "$bin" "$sysroot" "$host" "$version"
  ( PATH="$bin:$PATH" CARGO_TARGET_DIR="$scratch/target-$label" \
    sh "$root/tools/publish-rust.sh" "$outdir" )
}

# --- Assertion group: Linux branch ---
linux_out="$scratch/out-linux"
run_case linux x86_64-unknown-linux-gnu 0.3.10 "$linux_out"
verify_docs "$scratch/repo-linux" "$linux_out" 0.3.10 linux
[ -f "$linux_out/DocRedock.Cli" ] && pass "linux: main CLI name preserved" || fail "linux: DocRedock.Cli missing"
[ -f "$linux_out/DocRedock" ] && pass "linux: GUI name preserved" || fail "linux: DocRedock missing"
[ -f "$linux_out/docredock" ] && pass "linux: launcher name preserved" || fail "linux: docredock launcher missing"

# --- Assertion group: Windows branch ---
win_out="$scratch/out-win"
run_case windows x86_64-pc-windows-msvc 0.3.10 "$win_out"
verify_docs "$scratch/repo-windows" "$win_out" 0.3.10 windows
[ -f "$win_out/DocRedock.Cli.exe" ] && pass "windows: main CLI name preserved" || fail "windows: DocRedock.Cli.exe missing"
[ -f "$win_out/DocRedock.exe" ] && pass "windows: GUI name preserved" || fail "windows: DocRedock.exe missing"
[ -f "$win_out/docredock.cmd" ] && pass "windows: launcher name preserved" || fail "windows: docredock.cmd missing"

# --- Assertion group: path with spaces ---
space_out="$scratch/out with spaces"
run_case spaced x86_64-unknown-linux-gnu 0.3.10 "$space_out"
verify_docs "$scratch/repo-spaced" "$space_out" 0.3.10 spaced

# --- Assertion group: stale version fails with no output ---
stale_root="$scratch/repo-stale"; stale_bin="$scratch/bin-stale"; stale_sys="$scratch/sys-stale"
make_repo "$stale_root"; make_stubs "$stale_bin" "$stale_sys" x86_64-unknown-linux-gnu 9.9.9
stale_out="$scratch/out-stale"
if PATH="$stale_bin:$PATH" CARGO_TARGET_DIR="$scratch/target-stale" \
   sh "$stale_root/tools/publish-rust.sh" "$stale_out" 2>/dev/null; then
  fail "stale: expected nonzero exit"
else
  pass "stale: nonzero exit for missing tag release notes"
fi
[ ! -e "$stale_out" ] && pass "stale: no output created" || fail "stale: output created"

# --- Assertion group: missing third-party notices fail before staging ---
no_notices_out="$scratch/out-no-notices"
if DOCREDOCK_TEST_FAIL_NOTICES=1 PATH="$scratch/bin-linux:$PATH" CARGO_TARGET_DIR="$scratch/target-linux" \
   sh "$scratch/repo-linux/tools/publish-rust.sh" "$no_notices_out" 2>/dev/null; then
  fail "no notices: expected nonzero exit"
else
  pass "no notices: nonzero exit on generation failure"
fi
[ ! -e "$no_notices_out" ] && pass "no notices: no output created" || fail "no notices: output created"

# --- Assertion group: pre-existing output preserved, no overwrite ---
pre_out="$scratch/out-pre"; mkdir -p "$pre_out"; printf 'keep\n' > "$pre_out/sentinel"
if PATH="$scratch/bin-linux:$PATH" CARGO_TARGET_DIR="$scratch/target-pre" \
   sh "$scratch/repo-linux/tools/publish-rust.sh" "$pre_out" 2>/dev/null; then
  fail "pre-existing: expected refusal"
else
  pass "pre-existing: refused existing output"
fi
[ "$(cat -- "$pre_out/sentinel")" = keep ] && pass "pre-existing: existing output preserved" || fail "pre-existing: output changed"

if [ "$failures" -ne 0 ]; then printf 'FAILED: %d assertion(s)\n' "$failures" >&2; exit 1; fi
printf 'ALL PASS\n'
