#!/usr/bin/env bash
# Build target/appimage/Makula-<version>-x86_64.AppImage from the working
# copy, in an Ubuntu 24.04 container: see appimage/inside.sh for what it
# holds and leaves out.
#
#     appimage/build.sh [--fresh]
#
# Needs Docker and network access. The container is kept between runs
# (makula-appimage), with the dependencies built in it; --fresh starts
# from a new one.
set -euo pipefail

cd "$(dirname "$0")/.."
container=makula-appimage
if [ "${1:-}" = "--fresh" ]; then
	docker rm -f "$container" >/dev/null 2>&1 || true
fi
mkdir -p target/appimage

if ! docker container inspect "$container" >/dev/null 2>&1; then
	docker run -d --name "$container" \
		-v "$PWD:/src:ro" -v "$PWD/target/appimage:/out" \
		ubuntu:24.04 sleep infinity >/dev/null
fi
docker start "$container" >/dev/null
docker exec "$container" bash /src/appimage/inside.sh
