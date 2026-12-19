#!/usr/bin/env bash
# Build Makula and package it as a macOS .app bundle, with the app icon
# rendered from icons/io.github.chnoack.Makula.svg.
#
# Requires Xcode Command Line Tools (iconutil, sips, codesign) and
# librsvg's rsvg-convert (installed by `brew install librsvg`, and already
# pulled in as a dependency of gtk4).
set -euo pipefail

cd "$(dirname "$0")/.."

app_name="Makula"
icon_svg="icons/io.github.chnoack.Makula.svg"
build_dir="target/release"
app_dir="$build_dir/macos/$app_name.app"
contents="$app_dir/Contents"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

if ! command -v rsvg-convert >/dev/null; then
	echo "error: rsvg-convert not found (brew install librsvg)" >&2
	exit 1
fi

echo "==> Building release binary"
cargo build --release

echo "==> Rendering $icon_svg into AppIcon.icns"
iconset=$(mktemp -d)/AppIcon.iconset
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
	rsvg-convert -w "$size" -h "$size" "$icon_svg" -o "$iconset/icon_${size}x${size}.png"
	double=$((size * 2))
	rsvg-convert -w "$double" -h "$double" "$icon_svg" -o "$iconset/icon_${size}x${size}@2x.png"
done
icns=$(mktemp -d)/AppIcon.icns
iconutil -c icns "$iconset" -o "$icns"
rm -rf "$(dirname "$iconset")"

echo "==> Assembling $app_dir"
rm -rf "$app_dir"
mkdir -p "$contents/MacOS" "$contents/Resources"
cp "$build_dir/makula" "$contents/MacOS/$app_name"
cp "$icns" "$contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$icns")"
sed "s/__VERSION__/$version/g" macos/Info.plist > "$contents/Info.plist"

echo "==> Ad-hoc signing"
codesign --force --deep --sign - "$app_dir"

echo "Built $app_dir"
