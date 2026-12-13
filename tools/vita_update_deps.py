#!/usr/bin/env python3
"""Fetch the two VitaSDK updater packages or extract verified build inputs.

Only the explicit fetch command uses the network. The build always verifies
both package digests again and extracts into Cargo's own OUT_DIR.
"""
import argparse
import hashlib
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

BASE = ("https://github.com/vitasdk/vitasdk-autobuild/releases/download/"
        "packages-2026.08-snapshot-20261213.87.1/")
PACKAGES = {
    "curl-mbedtls-8.23.0-1": "dd425ab7dfdf57f3d791726ac2f571a3a5b6b43256c1a027051079c08c63b409",
    "mbedtls-3.6.5-1": "f0340ba0eae36b2e8358ec033245e85ad442395fcffe3cf19dcc1a9551cfcf07",
}
LIBS = {"libcurl.a", "libmbedtls.a", "libmbedx509.a", "libmbedcrypto.a"}


def verify(file, expected):
    if hashlib.sha256(file.read_bytes()).hexdigest() != expected:
        raise ValueError(f"VitaSDK package failed SHA-256 verification: {file}")


def prepare(cache, output):
    if output is None:
        cache.mkdir(parents=True, exist_ok=True)
    found = set()
    for name, digest in PACKAGES.items():
        path = cache / (name + ".tar.xz")
        if output is None and not path.exists():
            with tempfile.TemporaryDirectory(dir=cache) as tmp:
                part = Path(tmp) / path.name
                subprocess.run(["curl", "--fail", "--location", "--proto", "=https",
                                "--proto-redir", "=https", "--max-time", "90", "--retry", "2",
                                "--output", str(part), BASE + name + "-vita.pkg.tar.xz"], check=True)
                verify(part, digest)
                part.replace(path)
        verify(path, digest)
        if output is None:
            continue
        with tarfile.open(path, "r:xz") as tar:
            for info in tar:
                if not info.isfile() or not info.name.startswith("arm-vita-eabi/"):
                    continue
                rel = Path(info.name).relative_to("arm-vita-eabi")
                if ".." in rel.parts:
                    raise ValueError(info.name)
                if rel.parent == Path("lib") and rel.name in LIBS:
                    found.add(rel.name)
                elif rel.parts[:2] != ("include", "curl"):
                    continue
                target = output / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(info) as src, target.open("wb") as dst:
                    shutil.copyfileobj(src, dst)
    if output is not None and found != LIBS:
        raise ValueError(f"Missing updater libraries: {LIBS - found}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path)
    parser.add_argument("--extract", type=Path, help="offline mode used by build.rs")
    args = parser.parse_args()
    prepare(args.cache, args.extract)
