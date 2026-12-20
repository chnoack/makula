#!/usr/bin/env bash
# Check the Makula AppImage on a fresh Fedora in Docker: that it finds its
# libraries, opens a PDF and HEIC and JPEG XL images in windows on a
# headless display with its own image loaders, opens the Open and Print
# dialogs with its own CUPS backend, and runs without warnings.
#
#     appimage/test.sh [--appimage FILE] [--fedora VERSION]
#
# Without --appimage it takes the newest in target/appimage (build one with
# appimage/build.sh). --fedora picks the release, the latest by default.
# Needs Docker and network access.
set -euo pipefail

cd "$(dirname "$0")/.."

appimage=""
fedora="latest"
while [ $# -gt 0 ]; do
	case "$1" in
	--appimage) appimage=$(realpath "$2"); shift 2 ;;
	--fedora) fedora=$2; shift 2 ;;
	*) echo "usage: $0 [--appimage FILE] [--fedora VERSION]" >&2; exit 2 ;;
	esac
done
if [ -z "$appimage" ]; then
	appimage=$(ls -t target/appimage/Makula-*-x86_64.AppImage 2>/dev/null | head -1)
	[ -n "$appimage" ] || { echo "error: no AppImage in target/appimage: run appimage/build.sh" >&2; exit 1; }
fi
echo "==> Checking $appimage"

context=$(mktemp -d)
trap 'rm -rf "$context"' EXIT
mkdir "$context/files"
cp appimage/test/Dockerfile appimage/test/check.sh "$context/"
cp "$appimage" "$context/files/makula.AppImage"
cp examples/lorem-ipsum-sample.pdf flatpak/test/sample.heic flatpak/test/sample.jxl "$context/files/"
image="makula-appimage-test:fedora-$fedora"
docker build -q --build-arg FEDORA="$fedora" -t "$image" "$context" >/dev/null

set +e
docker run --rm "$image" 2>&1 | grep -v "dbus-daemon"
status=${PIPESTATUS[0]}
echo "(Remove the image with: docker rmi $image)"
exit "$status"
