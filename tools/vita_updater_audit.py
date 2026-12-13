#!/usr/bin/env python3
"""Check that the optional in-place VPK matches the shipping client's contract."""
import argparse
import hashlib
from pathlib import Path
import stat
import struct
import sys
import zipfile

TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))
import vita_package
import vita_release_check


def inventory():
    names = (TOOLS.parent / "src/vita_update/files.txt").read_text(encoding="utf-8").splitlines()
    if sorted(names) != sorted(vita_package.REQUIRED_MEMBERS) or len(names) != len(set(names)):
        raise ValueError("the in-game manifest and release package differ")
    if names[-2:] != ["sce_sys/param.sfo", "eboot.bin"]:
        raise ValueError("install the SFO and executable last")
    return names


def audit(vpk, app_ver):
    if not 1024 <= vpk.stat().st_size <= 32 * 1024**2:
        raise ValueError("download exceeds the on-device size limit")
    with zipfile.ZipFile(vpk) as z:
        if sorted(z.namelist()) != sorted(inventory()) or z.comment:
            raise ValueError("unexpected archive inventory")
        if sum(m.file_size for m in z.infolist()) > 64 * 1024**2:
            raise ValueError("expanded application too large")
        for m in z.infolist():
            if (not m.file_size or m.flag_bits & 1 or
                    m.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED) or
                    stat.S_IFMT(m.external_attr >> 16) not in (0, stat.S_IFREG)):
                raise ValueError(f"unsupported member {m.filename}")
        sfo = vita_release_check.parse_sfo(z.read("sce_sys/param.sfo"))
        if sfo.get("TITLE_ID") != "ALICELG01" or sfo.get("APP_VER") != app_ver:
            raise ValueError("unexpected title or version")
        exe = z.read("eboot.bin")
        vita_release_check.self_loads(exe)
        # Standard extended-permission VitaSDK SELF, never a system identity.
        auth_offset, = struct.unpack_from("<Q", exe, 0x38)
        elf_offset, = struct.unpack_from("<Q", exe, 0x40)
        size, = struct.unpack_from("<Q", exe, 0x20)
        if (size != len(exe) or not 128 <= auth_offset <= elf_offset - 8 <= 65536 - 8 or
                struct.unpack_from("<Q", exe, auth_offset)[0] != 0x2F00000000000001):
            raise ValueError("this SELF cannot perform in-place updates")
        if b"https://api.github.com/repos/Anezium/LookingGlass-PSVita/releases?per_page=10" not in exe:
            raise ValueError("updater absent from executable")
        pin = (TOOLS / "vita_licenses/updater-notices.sha256").read_text(encoding="ascii").strip()
        if hashlib.sha256(z.read("THIRD_PARTY_NOTICES-vita.txt")).hexdigest() != pin or z.testzip():
            raise ValueError("notices or archive verification failed")
    return hashlib.sha256(vpk.read_bytes()).hexdigest()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("vpk", type=Path)
    parser.add_argument("app_ver")
    args = parser.parse_args()
    print("PASS updater VPK", args.app_ver, audit(args.vpk, args.app_ver))
