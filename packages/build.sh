#!/usr/bin/env bash
# Build Makula's packages from the working copy into target/packages, each
# in a container of the release it is for:
#
#     packages/build.sh [TARGET...]
#
# TARGETs: debian13 ubuntu2404 ubuntu2604 fedora44 fedora45 arch, all by
# default. Needs Docker and network access. Rust and the crates are kept in
# a Docker volume for each target between runs.
set -euo pipefail

cd "$(dirname "$0")/.."
mkdir -p target/packages
out=$(realpath target/packages)

# Every package has the version of Cargo.toml.
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
for file in packages/makula.spec packages/PKGBUILD; do
	grep -qE "^(Version: +|pkgver=)$version\$" "$file" ||
		{ echo "error: $file is not at version $version" >&2; exit 1; }
done

image() {
	case "$1" in
	debian13) echo debian:13 ;;
	ubuntu2404) echo ubuntu:24.04 ;;
	ubuntu2604) echo ubuntu:26.04 ;;
	fedora44) echo fedora:44 ;;
	fedora45) echo fedora:45 ;;
	arch) echo archlinux:latest ;;
	*) return 1 ;;
	esac
}

targets=("$@")
[ ${#targets[@]} -gt 0 ] || targets=(debian13 ubuntu2404 ubuntu2604 fedora44 fedora45 arch)
failed=()
for target in "${targets[@]}"; do
	img=$(image "$target") || { echo "error: unknown target $target" >&2; exit 2; }
	case "$target" in
	debian* | ubuntu*) script="packages/deb.sh $target" ;;
	fedora*) script=packages/rpm.sh ;;
	arch) script=packages/arch.sh ;;
	esac
	echo "=== $target ($img)"
	docker pull -q "$img" >/dev/null
	if ! docker run --rm -v "$PWD:/src:ro" -v "$out:/out" \
		-v "makula-packages-$target:/root" \
		"$img" bash /src/$script; then
		failed+=("$target")
	fi
done

echo "=== Packages in target/packages:"
ls -1 "$out" | grep -E "^makula[-_]$version" | sed 's/^/    /'
[ ${#failed[@]} -eq 0 ] || { echo "error: failed: ${failed[*]}" >&2; exit 1; }
