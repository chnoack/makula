#!/bin/bash
# Build the Makula Arch package from packages/PKGBUILD, with a tarball of
# the working copy in place of the release tag's, and check it with namcap.
# Runs inside an Arch container (see packages/build.sh) with the repository
# at /src and the output folder at /out.
set -euo pipefail

echo "==> Installing the build dependencies"
pacman -Syu --noconfirm --needed -q base-devel namcap >/dev/null 2>&1
useradd -m builder 2>/dev/null || true

echo "==> Building"
version=$(sed -n 's/^pkgver=//p' /src/packages/PKGBUILD)
rm -rf /build && mkdir -p /build && cp /src/packages/PKGBUILD /build/
# As GitHub names the tag's tarball and its folder.
(cd /src && tar czf /build/makula-$version.tar.gz --exclude=./target --exclude=./.git \
	--transform "s|^\./|makula-$version/|" .)
chown -R builder /build
# The build dependencies, as root: makepkg cannot install them as builder.
pacman -S --noconfirm --needed -q $(cd /build && sudo -u builder bash -c '. PKGBUILD; echo "${depends[@]} ${makedepends[@]}"') >/dev/null 2>&1
(cd /build && sudo -u builder makepkg --noconfirm 2>&1 | grep -E "^(==>|  ->) (ERROR|WARNING)" || true)
pkg=$(ls /build/makula-$version-*.pkg.tar.zst)

echo "==> namcap"
namcap /build/PKGBUILD "$pkg" | sed 's/^/    /' || true

cp "$pkg" /out/
chown "$(stat -c %u:%g /out)" "/out/$(basename "$pkg")"
echo "/out/$(basename "$pkg")"
