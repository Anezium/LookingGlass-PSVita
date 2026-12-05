import struct
import unittest

from tools import vita_release_check as check


class ReleaseLoadTests(unittest.TestCase):
    RX = (0x81000000, 0x1000, 5)
    RW = (0x81010000, 0x20000, 6)

    def checks(self, *segments):
        rows = {}
        check.load_checks(segments, lambda ok, line: rows.__setitem__(line, ok))
        return rows

    def test_layout_accepts_several_disjoint_aligned_rw_loads(self):
        self.assertTrue(all(self.checks(self.RX, self.RW, (0x81030000, 0x1000, 6)).values()))

    def test_read_only_load_counts_and_sets_the_gap(self):
        rows = self.checks(self.RX, (0x81001000, 0x1000, 4), self.RW)
        self.assertFalse(next(ok for line, ok in rows.items() if line.startswith("LOAD segments")))
        self.assertFalse(next(ok for line, ok in rows.items() if "margin=0 bytes" in line))

    def test_overlapping_or_misaligned_rw_load_fails(self):
        for extra, message in [
            ((0x81020000, 0x1000, 6), "non-overlapping"),
            ((0x81031000, 0x1000, 6), "RW aligned"),
        ]:
            with self.subTest(extra=extra):
                rows = self.checks(self.RX, self.RW, extra)
                self.assertFalse(next(ok for line, ok in rows.items() if message in line))

    def test_self_uses_embedded_headers_and_matches_conversion(self):
        data = bytearray(0x140)
        data[:4] = b"SCE\0"
        struct.pack_into("<QQ", data, 0x40, 0xA0, 0xE0)
        data[0xA0:0xA7] = b"\x7fELF\x01\x01\x01"
        struct.pack_into("<HHIIIIIHHHHHH", data, 0xB0,
                         0xFE04, 40, 1, self.RX[1], 52, 0, 0, 52, 32, 2, 0, 0, 0)
        grown = (self.RX[0], 0x2000, 5)
        for i, (addr, size, flags) in enumerate((grown, self.RW)):
            struct.pack_into("<8I", data, 0xE0 + 32 * i, 1, 0, addr, addr, size, size, flags, 0x1000)
        loads, entry = check.self_loads(data)
        self.assertEqual(loads, [grown, self.RW])
        self.assertTrue(all(self.checks(*loads).values()))
        self.assertTrue(check.conversion_matches([self.RX, self.RW], loads, entry))
        self.assertFalse(check.conversion_matches([self.RX, self.RW], loads, entry + 4))
        moved_rw = (self.RW[0] + check.RW_ALIGN, *self.RW[1:])
        self.assertFalse(check.conversion_matches([self.RX, moved_rw], loads, entry))
        self.assertFalse(all(self.checks((grown[0], 0xC000, 5), self.RW).values()))

    def test_symbol_word_requires_initialized_data(self):
        data = struct.pack("<IIIBBHI", 1, 0x1000, 4, 0, 0, 1, 42) + b"\0heap\0"
        symtab = (0, 2, 0, 0, 0, 16)
        strtab = (0, 3, 0, 0, 20, 6)
        named = {".symtab": symtab, ".strtab": strtab}
        sections = [(), (0, 1, 0, 0x1000, 16, 4)]
        self.assertEqual(check.symbol_word(data, sections, named, "heap"), 42)
        sections[1] = (0, 8, 0, 0x1000, 16, 4)  # SHT_NOBITS
        with self.assertRaisesRegex(ValueError, "PROGBITS"):
            check.symbol_word(data, sections, named, "heap")


if __name__ == "__main__":
    unittest.main()
