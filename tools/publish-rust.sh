#!/usr/bin/env sh
set -eu

script_directory=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repository_root=$(CDPATH= cd -- "$script_directory/.." && pwd)

if [ "$#" -ne 1 ]; then
  printf 'Usage: sh tools/publish-rust.sh NEW_OUTPUT_DIRECTORY\n' >&2
  exit 2
fi

host=$(rustc -vV | awk '/^host:/ { print $2 }')
case "$host" in
  *-pc-windows-msvc) platform=windows; executable='.exe'; python=python ;;
  *-apple-darwin) platform=macos; executable=''; python=python3 ;;
  *-unknown-linux-gnu) platform=linux; executable=''; python=python3 ;;
  *) printf 'The active Rust host target is unavailable for distribution.\n' >&2; exit 2 ;;
esac

output_directory=$1
if [ -e "$output_directory" ] || [ -L "$output_directory" ]; then
  printf 'Output already exists: %s\n' "$output_directory" >&2
  exit 2
fi
if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
  printf 'Use a native toolchain for the distribution build.\n' >&2
  exit 2
fi

build_directory="${CARGO_TARGET_DIR:-$repository_root/artifacts/rust-distribution/target}"
export CARGO_TARGET_DIR="$build_directory"
cargo build --manifest-path "$repository_root/src/DocRedock.Desktop/Cargo.toml" --release --locked
cargo build --manifest-path "$repository_root/src/DocRedock.App/Cargo.toml" --release --locked --features release-cli
binary_directory="$build_directory/release"
cli="$binary_directory/docredock-rust$executable"
gui="$binary_directory/docredock-desktop-rust$executable"
version_line=$("$cli" --version)
case "$version_line" in
  'DocRedock '*) version=${version_line#DocRedock }; version=${version%%-*} ;;
  *) printf 'Unexpected Rust CLI version output.\n' >&2; exit 2 ;;
esac
case "$version" in
  ''|*[!0-9.]*) printf 'The Rust CLI version cannot be packaged.\n' >&2; exit 2 ;;
esac
test -f "$gui"

# Documentation shipped with every platform package. Verify all of it, including
# the tag-specific release notes for the parsed version, before any output is created.
required_documents="
release-docs/PACKAGE_QUICKSTART_RUST.md
release-docs/PACKAGE_QUICKSTART_RUST.en.md
docs/FORMAT_CAPABILITY_MATRIX.md
docs/reference/ai-package.md
docs/reference/revision-defaults.md
docs/examples/ai_package_reader.py
release-docs/RELEASE_NOTES_v$version.md
release-docs/RELEASE_NOTES_v$version.en.md
"
for language_directory in ja en; do
  for document_name in experimental-features.md quick-tasks.md security-and-privacy.md \
    supported-features.md user-guide.md; do
    required_documents="$required_documents
docs/$language_directory/$document_name"
  done
done
for document in $required_documents; do
  if [ ! -f "$repository_root/$document" ]; then
    printf 'Required documentation is missing: %s\n' "$document" >&2
    exit 2
  fi
done

# The published support guides can reference an earlier release. Keep their
# relative links valid when packaging a candidate with a different version.
linked_notes=$(grep -hEo '\]\(\.\./\.\./release-docs/RELEASE_NOTES_v[0-9]+(\.[0-9]+)+(\.en)?\.md\)' \
  "$repository_root/docs/ja/supported-features.md" "$repository_root/docs/en/supported-features.md" |
  sed -E 's|^\]\(\.\./\.\./(.*)\)$|\1|' | LC_ALL=C sort -u)
for document in $linked_notes; do
  if [ ! -f "$repository_root/$document" ]; then
    printf 'Required documentation is missing: %s\n' "$document" >&2
    exit 2
  fi
done
required_documents="$required_documents
$linked_notes"

font_notices=$("$python" "$script_directory/rust-font-notices.py" \
  "$repository_root/src/DocRedock.Desktop/Cargo.toml" "$host")
tls_notices=$("$python" "$script_directory/rust-font-notices.py" \
  "$repository_root/src/DocRedock.Desktop/Cargo.toml" "$host" --tls)
render_notices=$("$python" "$script_directory/rust-font-notices.py" \
  "$repository_root/src/DocRedock.App/Cargo.toml" "$host" --render)

distribution_notices=$("$python" "$script_directory/rust-font-notices.py" \
  "$repository_root/src/DocRedock.Desktop/Cargo.toml" "$host" \
  --redistribution "$repository_root/src/DocRedock.App/Cargo.toml")

mkdir -p -- "$(dirname -- "$output_directory")"
mkdir -- "$output_directory"
install -m 755 "$cli" "$output_directory/DocRedock.Cli$executable"
printf 'rust\n' > "$output_directory/.docredock-runtime"
cp -- "$repository_root/LICENSE" "$repository_root/SECURITY.md" "$output_directory/"
{
  cat -- "$repository_root/THIRD-PARTY-NOTICES.txt"
  printf '\n%s\n' "$distribution_notices"
} > "$output_directory/THIRD-PARTY-NOTICES.txt"
cp -- "$repository_root/src/DocRedock.App/Cargo.lock" "$output_directory/app.Cargo.lock"
cp -- "$repository_root/src/DocRedock.Desktop/Cargo.lock" "$output_directory/desktop.Cargo.lock"
cp -- "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$output_directory/RUST-STANDARD-LIBRARY-NOTICES.html"
printf '%s\n' "$font_notices" > "$output_directory/RUST-DESKTOP-FONT-NOTICES.txt"
printf '%s\n' "$tls_notices" > "$output_directory/RUST-DESKTOP-TLS-NOTICES.txt"
printf '%s\n' "$render_notices" > "$output_directory/RUST-RENDER-NOTICES.txt"

install -d -m 755 "$output_directory/docs/ja" "$output_directory/docs/en" \
  "$output_directory/docs/reference" "$output_directory/docs/examples" "$output_directory/release-docs"
for document in $required_documents; do
  case "$document" in
    release-docs/PACKAGE_QUICKSTART_RUST*.md) ;;
    *) install -m 644 "$repository_root/$document" "$output_directory/$document" ;;
  esac
done
install -m 644 "$repository_root/release-docs/PACKAGE_QUICKSTART_RUST.md" "$output_directory/QUICKSTART.ja.md"
install -m 644 "$repository_root/release-docs/PACKAGE_QUICKSTART_RUST.en.md" "$output_directory/QUICKSTART.en.md"

if [ "$platform" = windows ]; then
  install -m 755 "$gui" "$output_directory/DocRedock.exe"
  printf '%s\r\n' '@echo off' '"%~dp0DocRedock.Cli.exe" %*' > "$output_directory/docredock.cmd"
  printf '%s\n' '{"platform":"windows","status":"unsigned"}' > "$output_directory/SIGNING-STATUS.json"
else
  cat > "$output_directory/docredock" <<'LAUNCHER'
#!/usr/bin/env sh
set -eu
directory=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
exec "$directory/DocRedock.Cli" "$@"
LAUNCHER
  chmod 755 "$output_directory/docredock"
fi

icons="$repository_root/assets/brand/docredock/app-icons/png"
if [ "$platform" = linux ]; then
  install -m 755 "$gui" "$output_directory/DocRedock"
  ln -s DocRedock "$output_directory/docredock-gui"
  install -m 755 "$script_directory/linux-install.sh" "$output_directory/install.sh"
  install -m 755 "$script_directory/linux-uninstall.sh" "$output_directory/uninstall.sh"
  mkdir -p "$output_directory/share/icons/hicolor/256x256/apps"
  install -m 644 "$icons/DocRedock-appicon-256x256.png" "$output_directory/share/icons/hicolor/256x256/apps/docredock.png"
  printf '%s\n' '{"platform":"linux","status":"not-applicable"}' > "$output_directory/SIGNING-STATUS.json"
elif [ "$platform" = macos ]; then
  bundle="$output_directory/DocRedock.app/Contents"
  mkdir -p "$bundle/MacOS" "$bundle/Resources"
  install -m 755 "$gui" "$bundle/MacOS/DocRedock"
  icon_workspace=$(mktemp -d)
  trap 'rm -rf -- "$icon_workspace"' EXIT HUP INT TERM
  iconset="$icon_workspace/DocRedock.iconset"
  mkdir "$iconset"
  for size in 16 32 128 256 512; do
    double=$((size * 2))
    cp "$icons/DocRedock-appicon-${size}x${size}.png" "$iconset/icon_${size}x${size}.png"
    cp "$icons/DocRedock-appicon-${double}x${double}.png" "$iconset/icon_${size}x${size}@2x.png"
  done
  iconutil -c icns "$iconset" -o "$bundle/Resources/DocRedock.icns"
  cat > "$bundle/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>DocRedock</string>
  <key>CFBundleIdentifier</key><string>app.docredock.desktop</string>
  <key>CFBundleIconFile</key><string>DocRedock.icns</string>
  <key>CFBundleName</key><string>DocRedock</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
  plutil -lint "$bundle/Info.plist"
  printf '%s\n' '{"platform":"macos","status":"unsigned-and-not-notarized"}' > "$output_directory/SIGNING-STATUS.json"
fi
