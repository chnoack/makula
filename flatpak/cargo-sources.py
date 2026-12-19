#!/usr/bin/env python3
"""Write flatpak/cargo-sources.json from Cargo.lock.

Flatpak builds without network access, so the manifest downloads every
crate beforehand: this lists each one of Cargo.lock as a source, with the
checksum Cargo.lock records, unpacked where Cargo finds vendored crates.
Run it again whenever Cargo.lock changes:

    python3 flatpak/cargo-sources.py
"""

import json
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def main() -> None:
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    sources = []
    for package in lock["package"]:
        source = package.get("source")
        if source is None:
            continue  # Makula itself
        if source != CRATES_IO:
            raise SystemExit(f"{package['name']}: only crates.io crates are supported")
        name, version, checksum = package["name"], package["version"], package["checksum"]
        dest = f"cargo/vendor/{name}-{version}"
        sources.append(
            {
                "type": "archive",
                "archive-type": "tar-gzip",
                "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
                "sha256": checksum,
                "dest": dest,
            }
        )
        sources.append(
            {
                "type": "inline",
                "contents": json.dumps({"package": checksum, "files": {}}),
                "dest": dest,
                "dest-filename": ".cargo-checksum.json",
            }
        )
    sources.append(
        {
            "type": "inline",
            "contents": '[source.vendored-sources]\ndirectory = "cargo/vendor"\n\n'
            '[source.crates-io]\nreplace-with = "vendored-sources"\n',
            "dest": "cargo",
            "dest-filename": "config.toml",
        }
    )
    out = ROOT / "flatpak" / "cargo-sources.json"
    out.write_text(json.dumps(sources, indent=4) + "\n")
    print(f"{out.relative_to(ROOT)}: {(len(sources) - 1) // 2} crates")


if __name__ == "__main__":
    main()
