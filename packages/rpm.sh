#!/bin/bash
# Build the Makula .rpm for one Fedora release from packages/makula.spec.
# Runs inside that release's container (see packages/build.sh) with the
# repository at /src and the output folder at /out.
set -euo pipefail

echo "==> Installing the build dependencies"
dnf install -y -q --setopt=install_weak_deps=False rpm-build rpmdevtools 'dnf-command(builddep)' >/dev/null
dnf builddep -y -q /src/packages/makula.spec >/dev/null

echo "==> Building"
version=$(rpmspec -q --qf '%{version}\n' /src/packages/makula.spec | head -1)
rm -rf ~/rpmbuild && rpmdev-setuptree
(cd /src && tar czf ~/rpmbuild/SOURCES/makula-$version.tar.gz --exclude=./target --exclude=./.git \
	--transform "s|^\./|makula-$version/|" .)
rpmbuild -bb --quiet /src/packages/makula.spec 2>&1 | grep -v "^$" || true
rpm=$(ls ~/rpmbuild/RPMS/x86_64/makula-$version-*.rpm)
cp "$rpm" /out/
chown "$(stat -c %u:%g /out)" "/out/$(basename "$rpm")"
echo "/out/$(basename "$rpm")"
rpm -qp --requires --recommends "$rpm" 2>/dev/null | grep -v "^rpmlib" | tr '\n' ' ' | fold -s -w 100 | sed 's/^/    /'
echo
