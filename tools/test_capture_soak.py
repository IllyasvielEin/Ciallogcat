"""Linux integration test. Build with cargo build --locked -p ciallogcat-cli first."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class SyntheticSoakTests(unittest.TestCase):
    def test_synthetic_source_accepts_custom_serial(self):
        with tempfile.TemporaryDirectory(dir=ROOT / "target") as tmp:
            output = Path(tmp) / "soak"
            result = subprocess.run(
                [sys.executable, ROOT / "tools/capture-soak.py",
                 "--cli", ROOT / "target/debug/ciallogcat-cli",
                 "--output-dir", output, "--serial", "LAB-02", "--seconds", "5"],
                capture_output=True, timeout=60)
            report_file = output / "report.json"
            self.assertTrue(report_file.is_file(), result.stderr)
            report = json.loads(report_file.read_bytes())
            self.assertEqual(report["kind"], "synthetic_host_only")
            self.assertGreater(report["final_status"]["entries"], 0, report["error"])
            self.assertEqual(result.returncode, 0, report["error"])


if __name__ == "__main__":
    unittest.main()
