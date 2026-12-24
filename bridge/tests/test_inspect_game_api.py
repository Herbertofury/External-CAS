"""Test the offline inspector only with authored synthetic bytecode, never game files."""
# SPDX-License-Identifier: GPL-3.0-or-later
import hashlib
import importlib.util
import json
import marshal
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import warnings
import zipfile

INSPECTOR = Path(__file__).resolve().parents[1] / "compatibility" / "inspect_game_api.py"
MEMBER = "sims/sim_info.pyc"
HEADER = importlib.util.MAGIC_NUMBER + bytes(12)


def fixture_code(argument):
    # This throw would fail if the inspector imported the fixture instead of
    # reading its metadata. No commercial game material is involved.
    text = f'def save_sim({argument}):\n    return None\nraise RuntimeError("must not execute")\n'
    return HEADER + marshal.dumps(compile(text, "synthetic.py", "exec"))


class InspectorTests(unittest.TestCase):
    def inspect(self, entries):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / "synthetic.zip"
            with warnings.catch_warnings(), zipfile.ZipFile(archive, "w") as fixture:
                warnings.simplefilter("ignore", UserWarning)
                for path, data in entries:
                    fixture.writestr(path, data)
            return subprocess.run([sys.executable, "-I", "-B", str(INSPECTOR), str(archive)],
                                  capture_output=True, text=True, timeout=10)

    def test_single_target_reports_exact_hash_and_never_executes(self):
        raw = fixture_code("visible")
        result = self.inspect([(MEMBER, raw)])
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertFalse(report["game_code_executed"])
        self.assertFalse(report["runtime_qualified"])
        row = report["modules"][0]
        self.assertEqual(row["member"], MEMBER)
        self.assertEqual(row["sha256"], hashlib.sha256(raw).hexdigest())
        self.assertEqual(row["signatures"], [{"name": "save_sim", "args": ["visible"],
                                             "referenced_api_names": []}])
        self.assertTrue(all(item["status"] == "missing" for item in report["modules"][1:]))
        self.assertNotIn("must not execute", result.stdout)

    def test_conflicting_or_identical_duplicate_targets_refuse_without_report(self):
        first = fixture_code("first")
        for duplicate in (first, fixture_code("second")):
            with self.subTest(identical=duplicate == first):
                result = self.inspect([(MEMBER, first), (MEMBER, duplicate)])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn("Duplicate targeted module", result.stderr)

    def test_header_and_marshaled_extent_are_exact(self):
        raw = fixture_code("visible")
        for payload, error in (
            (raw[:12], "Invalid module bytecode header"),
            (raw[:4] + (4).to_bytes(4, "little") + raw[8:], "Invalid module bytecode header"),
            (raw + b"extra", "Invalid module bytecode extent"),
            (HEADER + marshal.dumps("not code"), "Invalid module bytecode extent"),
            (bytes(4) + raw[4:], "Matching game Python interpreter required"),
        ):
            with self.subTest(error=error, length=len(payload)):
                result = self.inspect([(MEMBER, payload)])
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn(error, result.stderr)


if __name__ == "__main__":
    unittest.main()
