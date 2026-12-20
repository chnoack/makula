#!/usr/bin/env bash
# Check Makula's packages in target/packages (packages/build.sh), each on a
# fresh container of its release: that it installs with what it recommends,
# opens a PDF and images in windows on a headless display, opens the Open
# and Print dialogs, and runs without warnings.
#
#     packages/test.sh [TARGET...]
#
# TARGETs as for packages/build.sh, all by default. Needs Docker and network
# access.
set -euo pipefail

cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

# target: image, package file, whether HEIC and JPEG XL images open there.
spec() {
	case "$1" in
	debian13) echo "debian:13 makula_$version-1~debian13_amd64.deb yes yes" ;;
	# No JPEG XL loader for 24.04.
	ubuntu2404) echo "ubuntu:24.04 makula_$version-1~ubuntu24.04_amd64.deb yes no" ;;
	ubuntu2604) echo "ubuntu:26.04 makula_$version-1~ubuntu26.04_amd64.deb yes yes" ;;
	# HEVC decoding for HEIC is RPM Fusion's, not Fedora's.
	fedora44) echo "fedora:44 makula-$version-1.fc44.x86_64.rpm no yes" ;;
	fedora45) echo "fedora:45 makula-$version-1.fc45.x86_64.rpm no yes" ;;
	arch) echo "archlinux:latest makula-$version-1-x86_64.pkg.tar.zst yes yes" ;;
	*) return 1 ;;
	esac
}

targets=("$@")
[ ${#targets[@]} -gt 0 ] || targets=(debian13 ubuntu2404 ubuntu2604 fedora44 fedora45 arch)
failed=()
for target in "${targets[@]}"; do
	read -r img file heic jxl <<<"$(spec "$target")" || { echo "error: unknown target $target" >&2; exit 2; }
	echo "=== $target"
	[ -f "target/packages/$file" ] || { echo "error: no target/packages/$file: run packages/build.sh $target" >&2; failed+=("$target"); continue; }
	files=$(mktemp -d)
	cp "target/packages/$file" packages/test/check.sh examples/lorem-ipsum-sample.pdf \
		flatpak/test/sample.heic flatpak/test/sample.jxl "$files/"
	set +e
	docker run --rm -v "$files:/test:ro" -e EXPECT_HEIC="$heic" -e EXPECT_JXL="$jxl" \
		"$img" bash /test/check.sh 2>&1 | grep -v "dbus-daemon"
	status=${PIPESTATUS[0]}
	set -e
	[ "$status" -eq 0 ] || failed+=("$target")
	rm -rf "$files"
done
[ ${#failed[@]} -eq 0 ] || { echo "error: failed: ${failed[*]}" >&2; exit 1; }
echo "=== All packages passed"
