#!/bin/bash
# Build the Makula .deb for one Debian or Ubuntu release. Runs inside that
# release's container (see packages/build.sh) with the repository at /src
# and the output folder at /out; the argument is the cargo-deb variant in
# Cargo.toml (debian13, ubuntu2404, ubuntu2604). Its dependencies are the
# libraries the binary links, in this release's versions.
set -euo pipefail
variant=$1
export DEBIAN_FRONTEND=noninteractive

echo "==> Installing the build dependencies"
apt-get update -qq
apt-get install -y -qq --no-install-recommends build-essential pkg-config curl ca-certificates \
	dpkg-dev libgtk-4-dev libadwaita-1-dev libpoppler-glib-dev >/dev/null
# The release's own Rust may be older than Makula needs.
if [ ! -x ~/.cargo/bin/cargo ]; then
	curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal >/dev/null
fi
export PATH=~/.cargo/bin:$PATH
rustup update -q stable >/dev/null 2>&1 || true
command -v cargo-deb >/dev/null || cargo install --quiet --locked cargo-deb

echo "==> Building"
rm -rf /build && mkdir /build
(cd /src && tar cf - --exclude=./target --exclude=./.git .) | tar xf - -C /build
cd /build
. /etc/os-release
cargo deb --variant "$variant" --deb-revision "1~${ID}${VERSION_ID}" --output /out >/dev/null
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
deb=/out/makula_${version}-1~${ID}${VERSION_ID}_amd64.deb
chown "$(stat -c %u:%g /out)" "$deb"
echo "$deb"
dpkg-deb --field "$deb" Depends Recommends | fold -s -w 100 | sed 's/^/    /'
