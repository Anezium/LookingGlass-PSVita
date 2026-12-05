#!/usr/bin/env python3
"""Static checks on a Vita release build. Standard library only.

Checks the linked ELF (process parameters, metadata margin, LOAD layout, absence of a
given path prefix), the SELF's converted LOAD layout, the SFO fields, and that the VPK holds
the SELF byte for byte. Prints one line per
check and exits non-zero if any fails.

Usage: vita_release_check.py --elf F --self F --sfo F --vpk F --heap BYTES --forbid PREFIX
       [--sfo-field NAME=VALUE ...]
"""
import argparse
import hashlib
import struct
import sys
import zipfile

# Slack between the RX end and the RW start. vita-elf-create appends SCE module metadata to
# the RX segment (3,348 B on the 2026-11 profiling ELF, 3,712 B on v1.2 int10); 20,000 B is the
# project's integration floor. With RW placed by the SDK script (__sce_headroom), this check is
# the only guard against a layout that leaves the converter no room.
ELF_MARGIN = 20000
RW_ALIGN = 0x10000


def elf_header(data, offset=0):
    if data[offset:offset + 7] != b"\x7fELF\x01\x01\x01":
        raise ValueError("expected a 32-bit little-endian ELF")
    header = struct.unpack_from("<HHIIIIIHHHHHH", data, offset + 16)
    if header[1] != 40:
        raise ValueError("expected an ARM ELF")
    return header


def program_headers(data, offset, size, count):
    if size != 32 or offset + size * count > len(data):
        raise ValueError("invalid ELF program header table")
    return [struct.unpack_from("<8I", data, offset + i * size) for i in range(count)]


def load_segments(headers):
    return [(vaddr, memsz, flags)
            for kind, _, vaddr, _, _, memsz, flags, _ in headers if kind == 1]


def elf_sections(data):
    (_, _, _, _, phoff, shoff, _, _, phsize, phcount,
     shsize, shcount, shstrindex) = elf_header(data)
    loads = load_segments(program_headers(data, phoff, phsize, phcount))
    sections = [struct.unpack_from("<IIIIIIIIII", data, shoff + i * shsize) for i in range(shcount)]
    names = sections[shstrindex]
    blob = data[names[4]:names[4] + names[5]]
    named = {blob[s[0]:blob.index(b"\0", s[0])].decode(): s for s in sections}
    return loads, sections, named


def symbol_word(data, sections, named, wanted):
    """Value stored at a global data symbol, read through its section's file offset."""
    symtab, strtab = named.get(".symtab"), named.get(".strtab")
    if not symtab or not strtab:
        raise ValueError("ELF has no symbol table")
    names = data[strtab[4]:strtab[4] + strtab[5]]
    # Find the name once in the string table, then look for the symbol entry that points at it.
    key = b"\0" + wanted.encode() + b"\0"
    position = names.find(key)
    if position < 0:
        raise ValueError(f"symbol {wanted} not found")
    for off in range(symtab[4], symtab[4] + symtab[5], 16):
        name, value, size, _, _, shndx = struct.unpack_from("<IIIBBH", data, off)
        if name == position + 1:
            if not 0 < shndx < len(sections) or sections[shndx][1] != 1:  # SHT_PROGBITS
                raise ValueError(f"symbol {wanted} is not in a PROGBITS section")
            section = sections[shndx]
            relative = value - section[3]
            if size < 4 or not 0 <= relative <= section[5] - 4:
                raise ValueError(f"symbol {wanted} is outside its section")
            return struct.unpack_from("<I", data, section[4] + relative)[0]
    raise ValueError(f"symbol {wanted} not found")


def load_layout(loads):
    rx = [(a, s) for a, s, f in loads if f & 7 == 5]
    rw = sorted((a, s) for a, s, f in loads if f & 7 == 6)
    rwx = sum(f & 7 == 7 for _, _, f in loads)
    return rx, rw, rwx


def load_checks(loads, report, prefix=""):
    rx, rw, rwx = load_layout(loads)
    rx_end = None
    gap = None
    if len(rx) == 1:
        rx_start, rx_size = rx[0]
        rx_end = rx_start + rx_size
        other_starts = [a for a, _, f in loads if f & 7 != 5 and a >= rx_start]
        if other_starts:
            gap = min(other_starts) - rx_end

    report(gap is not None and gap >= ELF_MARGIN,
           f"{prefix}RX-to-RW margin={gap} bytes (minimum {ELF_MARGIN})")
    report(len(rx) == 1 and bool(rw) and len(loads) == len(rx) + len(rw),
           f"{prefix}LOAD segments: {len(rx)} RX, {len(rw)} RW, {rwx} RWX (expected 1 RX, >=1 RW, 0 RWX)")
    if rx_end is not None and rw:
        rw_start = rw[0][0]
        report(all(start % RW_ALIGN == 0 for start, _ in rw),
               f"{prefix}RX end={rx_end:#x} RW start={rw_start:#x} (RW aligned to {RW_ALIGN:#x})")
        report(rw_start >= rx_end and all(
            start + size <= following for (start, size), (following, _) in zip(rw, rw[1:])),
            f"{prefix}LOAD ranges are ordered and non-overlapping")


def self_loads(data):
    if data[:4] != b"SCE\0":
        raise ValueError("expected an SCE SELF")
    elf_offset, ph_offset = struct.unpack_from("<QQ", data, 0x40)
    header = elf_header(data, elf_offset)
    elf_type, _, _, entry, _, _, _, _, phsize, phcount, *_ = header
    if elf_type != 0xFE04:
        raise ValueError("expected a relocatable Vita SELF ELF")
    headers = program_headers(data, ph_offset, phsize, phcount)
    return load_segments(headers), entry


def conversion_matches(elf_loads, converted_loads, module_entry):
    rx, rw, _ = load_layout(elf_loads)
    converted_rx, converted_rw, _ = load_layout(converted_loads)
    if len(rx) != 1 or len(converted_rx) != 1 or rw != converted_rw:
        return False
    start, size = rx[0]
    converted_start, converted_size = converted_rx[0]
    # vita-elf-create encodes the module-info segment index in the high bits and its
    # segment-relative offset in the low 30 bits. The entry segment is RX here, and the
    # module info starts at the RX size rounded up to 4 bytes.
    index, offset = divmod(module_entry, 1 << 30)
    return (converted_loads[index:index + 1] == [next(seg for seg in converted_loads if seg[2] & 7 == 5)]
            and start == converted_start and (size + 3) & ~3 == offset < converted_size)


def parse_sfo(data):
    magic, _, key_start, data_start, count = struct.unpack_from("<4sIIII", data, 0)
    if magic != b"\0PSF":
        raise ValueError("not an SFO")
    fields = {}
    for i in range(count):
        key_off, fmt, length, _, data_off = struct.unpack_from("<HHIII", data, 20 + i * 16)
        key = data[key_start + key_off:].split(b"\0", 1)[0].decode()
        raw = data[data_start + data_off:data_start + data_off + length]
        fields[key] = struct.unpack("<I", raw)[0] if fmt == 0x0404 else raw.rstrip(b"\0").decode()
    return fields


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--elf", required=True)
    p.add_argument("--self", dest="self_", required=True)
    p.add_argument("--sfo", required=True)
    p.add_argument("--vpk", required=True)
    p.add_argument("--heap", type=int, required=True)
    p.add_argument("--forbid", action="append", default=[])
    p.add_argument("--sfo-field", action="append", default=[])
    a = p.parse_args()

    failures = 0

    def report(ok, text):
        nonlocal failures
        failures += 0 if ok else 1
        print(f"{'PASS' if ok else 'FAIL'} {text}")

    elf = open(a.elf, "rb").read()
    loads, sections, named = elf_sections(elf)
    for name, expected in [("_newlib_heap_size_user", a.heap), ("sceUserMainThreadStackSize", None)]:
        try:
            value = symbol_word(elf, sections, named, name)
        except (ValueError, struct.error) as error:
            report(False, f"{name}: {error}")
            continue
        if expected is None:
            report(value > 0, f"{name}={value}")
        else:
            report(value == expected, f"{name}={value} expected={expected}")
    load_checks(loads, report)
    for prefix in a.forbid:
        hits = elf.count(prefix.encode())
        report(hits == 0, f"occurrences of the forbidden path prefix in the ELF={hits}")

    fields = parse_sfo(open(a.sfo, "rb").read())
    for key in sorted(fields):
        print(f"INFO sfo {key}={fields[key]}")
    for item in a.sfo_field:
        key, value = item.split("=", 1)
        report(str(fields.get(key)) == value, f"sfo {key}={fields.get(key)} expected={value}")

    self_bytes = open(a.self_, "rb").read()
    try:
        converted, module_entry = self_loads(self_bytes)
    except (ValueError, struct.error) as error:
        report(False, f"SELF program headers: {error}")
    else:
        load_checks(converted, report, "SELF ")
        report(conversion_matches(loads, converted, module_entry),
               "SELF LOAD layout corresponds to the linked ELF")
    with zipfile.ZipFile(a.vpk) as z:
        members = sorted(z.namelist())
        print(f"INFO vpk members={members}")
        report(z.read("eboot.bin") == self_bytes, "vpk eboot.bin equals the SELF")
        report(z.read("sce_sys/param.sfo") == open(a.sfo, "rb").read(), "vpk param.sfo equals the SFO")
    print(f"INFO sha256 self={hashlib.sha256(self_bytes).hexdigest()}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
