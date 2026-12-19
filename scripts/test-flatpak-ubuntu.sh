#!/usr/bin/env bash
# Install the Makula Flatpak on a fresh Ubuntu LTS in Docker and check that
# it works there: text recognition, opening a PDF and images in windows on a
# headless display, and quitting without warnings.
#
#     scripts/test-flatpak-ubuntu.sh [--bundle FILE] [--ubuntu VERSION]
#
# Without --bundle it first builds one from the working copy with
# flatpak/io.github.chnoack.Makula.yml (needs org.flatpak.Builder, the
# GNOME SDK and the Rust extension: see the README). --ubuntu picks the
# release, 26.04 by default. Needs Docker and network access; the first run
# downloads the GNOME runtime (about 1 GB) into the image, later runs reuse
# it. The container runs privileged, as Flatpak's sandbox needs.
set -euo pipefail

cd "$(dirname "$0")/.."

bundle=""
ubuntu="26.04"
while [ $# -gt 0 ]; do
	case "$1" in
	--bundle) bundle=$(realpath "$2"); shift 2 ;;
	--ubuntu) ubuntu=$2; shift 2 ;;
	*) echo "usage: $0 [--bundle FILE] [--ubuntu VERSION]" >&2; exit 2 ;;
	esac
done

work="target/flatpak"
mkdir -p "$work"
work=$(realpath "$work")

if [ -z "$bundle" ]; then
	echo "==> Building the Flatpak from the working copy"
	# Without rofiles-fuse, which fails to mount here when building
	# below the home folder; it only guards against faulty install steps.
	flatpak run --filesystem="$work" org.flatpak.Builder --force-clean \
		--disable-rofiles-fuse --state-dir="$work/state" --repo="$work/repo" "$work/build" \
		flatpak/io.github.chnoack.Makula.yml >"$work/build.log" 2>&1 ||
		{ tail -20 "$work/build.log"; echo "error: build failed, see $work/build.log" >&2; exit 1; }
	bundle="$work/makula.flatpak"
	flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
		"$work/repo" "$bundle" io.github.chnoack.Makula master
fi

echo "==> Preparing the Ubuntu $ubuntu image"
context=$(mktemp -d)
trap 'rm -rf "$context"' EXIT
mkdir "$context/files"
cp flatpak/test/Dockerfile flatpak/test/check.sh "$context/"
cp "$bundle" "$context/files/makula.flatpak"
cp examples/lorem-ipsum-sample.pdf flatpak/test/sample.heic flatpak/test/sample.jxl "$context/files/"
image="makula-flatpak-test:ubuntu-$ubuntu"
docker build -q --build-arg UBUNTU="$ubuntu" -t "$image" "$context" >/dev/null

echo "==> Checking"
set +e
docker run --rm --privileged "$image" 2>&1 | grep -v "dbus-daemon"
status=${PIPESTATUS[0]}
echo "(Remove the image with: docker rmi $image)"
exit "$status"
