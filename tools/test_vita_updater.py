#!/usr/bin/env python3
"""Offline checks for packaging the optional Vita release client."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import vita_lgpl_bundle as bundle
import vita_update_deps as deps
import vita_updater_audit as audit


class UpdaterPackaging(unittest.TestCase):
    def test_device_contract_matches_release_inventory(self):
        names = audit.inventory()
        self.assertIn("NOTICE", names)
        self.assertEqual(names[-2:], ["sce_sys/param.sfo", "eboot.bin"])
        for name in names:
            self.assertFalse(name.startswith("/") or ":" in name or "\\" in name)
            self.assertNotIn("..", name.split("/"))

    def test_relink_preserves_permissions_of_the_selected_edition(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            (root / "link").mkdir()
            for updater in (False, True):
                bundle.write_scripts(root, updater)
                script = (root / "link/package.sh").read_text(encoding="utf-8")
                mode = "" if updater else "-s "
                self.assertIn(f'"$sdk/bin/vita-make-fself" {mode}"$velf" "$eboot"', script)

    def test_no_fetch_or_extraction_on_bad_digest(self):
        with tempfile.TemporaryDirectory() as work, patch.object(deps.subprocess, "run") as call:
            root = Path(work)
            (root / (next(iter(deps.PACKAGES)) + ".tar.xz")).write_bytes(b"partial")
            for destination in (None, root / "build"):
                with self.assertRaisesRegex(ValueError, "SHA-256"):
                    deps.prepare(root, destination)
            call.assert_not_called()
            self.assertFalse((root / "build").exists())

    def test_package_audit_rejects_unexpected_files_and_zip_comments(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "looking-glass-updater.vpk"
            for extra in (False, True):
                with zipfile.ZipFile(path, "w") as z:
                    for name in audit.inventory():
                        z.writestr(name, b"x" * 50)
                    if extra:
                        z.writestr("../settings", b"no")
                    else:
                        z.comment = b"unexpected"
                with self.assertRaisesRegex(ValueError, "inventory"):
                    audit.audit(path, "01.10")


if __name__ == "__main__":
    unittest.main()
