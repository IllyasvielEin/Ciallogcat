"""Adversarial checks for benchmark evidence, using an independent wire fixture."""
import contextlib
import io
import sys
from unittest.mock import patch
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest


spec = importlib.util.spec_from_file_location(
    "transport_benchmark", Path(__file__).with_name("transport-benchmark.py"))
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)

# Handwritten input independent of benchmark encoding and CLI serialization.
BODY = b"event=00000000 request=checkout status=ok xxxxxx"
FRAME = b"10-23 20:53:20.123  1234  1235 I Perf: " + BODY + b"\n"
ARTIFACT = "708273bc-cd13-4d04-a778-b6d537c89ea1"
SESSION = "9d734763-7973-494f-9dc1-78094d46dbfb"


def fixture():
    version = 3
    header = {"schema_version": version, "type": "document", "artifact_id": ARTIFACT,
              "session_id": SESSION, "source": {"device_serial": "PERF-MOCK",
                                                "transport_format": "threadtime"}}
    row = {"schema_version": version, "type": "entry", "seq": 1,
           "provenance": {"session_id": SESSION, "seq": 1, "segment": 1, "attempt": 1},
           "device_time": {"text": "10-23 20:53:20.123"}, "message": BODY.decode(),
           "pid": 1234, "tid": 1235, "tag": "Perf", "level": "I"}
    footer = {"schema_version": version, "type": "artifact_end", "artifact_id": ARTIFACT,
              "record_count": 1, "first_seq": 1, "last_seq": 1, "finalized": True,
              "scope": {"kind": "retained", "source_record_count": 1,
                        "source_first_seq": 1, "source_last_seq": 1, "omitted_before": 0},
              "capture": {"state": "stopped", "stop_reason": "snapshot_complete", "attempts": 1,
                          "completeness": "unknown", "known_gaps": []}}
    return [header, row, footer]


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.root / "source"
        self.source.write_bytes(FRAME)

    def check(self, rows, trailer=""):
        artifact = self.root / "artifact.jsonl"
        artifact.write_text("".join(json.dumps(row) + "\n" for row in rows) + trailer)
        return bench.validate(artifact, 1, 48, self.source)

    def test_independent_fixture_and_exact_fields(self):
        good = self.check(fixture())
        self.assertTrue(good["success"], good)
        self.assertEqual(good["records_verified"], 1)
        for key, bad in (("level", "V"), ("message", "?"), ("tag", "Other"),
                         ("pid", 8), ("tid", 9), ("device_time", {"text": "0"}),
                         ("text_loss", {"truncated": True, "invalid_utf8_replaced": False})):
            rows = fixture()
            rows[1][key] = bad
            self.assertFalse(self.check(rows)["success"], key)
        for key in ["transport_format", "device_serial"]:
            rows = fixture()
            rows[0]["source"][key] = "other"
            self.assertFalse(self.check(rows)["success"])

    def test_sequence_provenance_and_mixed_version_fail(self):
        for section, key, bad in ((1, "seq", 2), (1, "seq", True), (1, "schema_version", 2),
                                  (0, "schema_version", 2), (2, "schema_version", 2)):
            rows = fixture()
            rows[section][key] = bad
            self.assertFalse(self.check(rows)["success"])
        for key, bad in (("seq", 2), ("session_id", ARTIFACT), ("attempt", 2)):
            rows = fixture()
            rows[1]["provenance"][key] = bad
            self.assertFalse(self.check(rows)["success"])

    def test_provenance_counters_require_json_integers(self):
        for key in ("seq", "attempt", "segment"):
            for value in (True, 1.0):
                with self.subTest(field=key, value=value):
                    rows = fixture()
                    rows[1]["provenance"][key] = value
                    self.assertFalse(self.check(rows)["success"])

    def test_missing_duplicate_extra_records_and_trailing_data_fail(self):
        rows = fixture()
        for broken in (rows[:-1], [rows[0], rows[2]], [*rows[:2], rows[1], rows[2]]):
            self.assertFalse(self.check(broken)["success"])
        for trailer in ("\n", "{}\n", "not json"):
            self.assertFalse(self.check(rows, trailer=trailer)["success"])

    def test_footer_identity_bounds_stop_and_gap_failures(self):
        for key, bad in (("record_count", 2), ("first_seq", 2), ("last_seq", 2),
                         ("artifact_id", SESSION), ("finalized", False)):
            rows = fixture()
            rows[2][key] = bad
            self.assertFalse(self.check(rows)["success"])
        for key, bad in (("stop_reason", "duration"), ("known_gaps", [{"kind": "stream_interruptions"}]),
                         ("attempts", 2), ("completeness", "partial")):
            rows = fixture()
            rows[2]["capture"][key] = bad
            self.assertFalse(self.check(rows)["success"])
        rows = fixture()
        rows[2]["scope"]["source_record_count"] = 2
        self.assertFalse(self.check(rows)["success"])

    def test_actual_replay_framing_and_bytes_are_checked(self):
        for broken in (FRAME[:7], FRAME[:-1], FRAME + b"x", b"\xff" * 8,
                       FRAME.replace(b"checkout", b"checkouX")):
            with self.subTest(wire=broken):
                self.source.write_bytes(broken)
                self.assertFalse(self.check(fixture())["success"])

    def test_malformed_evidence_is_a_failure_result_not_a_crash(self):
        for section in range(3):
            for bad in (None, "?", 42, [], {}):
                rows = fixture()
                rows[section] = bad
                self.assertFalse(self.check(rows)["success"])

    def test_current_and_baseline_use_identical_bounded_dump_arguments(self):
        current = bench.capture_command("current", "mock", "output", 1)
        baseline = bench.capture_command("historical", "mock", "output", 1)
        self.assertEqual(current[1:], baseline[1:])
        self.assertIn("--dump", current)
        self.assertNotIn("--record-format", current)
        self.assertEqual(current[current.index("--max-entries") + 1], "2")

    def test_current_only_run_completes_without_a_baseline_binary(self):
        self.check_current_only([], True)

    def test_summary_only_retains_failing_runs_and_exit_status(self):
        self.check_current_only(["--summary-only"], False)

    def check_current_only(self, options, success):
        output = self.root / "report"
        def capture(cli, replay, root, source, count, size, trial, combo):
            (root / "not-retained.jsonl").write_text("fixture")
            return {"combination": combo, "warmup": trial == 0, "success": success,
                    "artifact": "not-retained.jsonl", "wall_s": 1, "records_per_s": count,
                    "message_mib_per_s": 1, "cpu_s": 1, "cpu_user_s": .8,
                    "cpu_system_s": .2, "cli_sampled_peak_rss_kib": 4000,
                    "cli_sampled_peak_hwm_kib": 4000, "wait4_maxrss_kib": 4000,
                    "artifact_bytes": 1000}
        def inputs(source, count, size):
            source.write_bytes(b"text")
        with (patch.object(sys, "argv", ["benchmark", "--cli", sys.executable,
                                       "--output-dir", str(output), "--smoke", *options]),
              patch.object(bench.platform, "system", return_value="Linux"),
              patch.object(bench, "inputs", side_effect=inputs),
              patch.object(bench, "sha256", return_value="fixed"),
              patch.object(bench, "run_capture", side_effect=capture),
              contextlib.redirect_stdout(io.StringIO()) as stdout):
            self.assertEqual(bench.main(), 0 if success else 1)
        report = json.loads((output / "report.json").read_text())
        journal = [json.loads(line) for line in (output / "runs.jsonl").read_text().splitlines()]
        self.assertEqual(len(journal), 4)
        self.assertEqual(journal, [dict(case=c["name"], **r) for c in report["cases"] for r in c["runs"]])
        lines = [json.loads(line) for line in stdout.getvalue().splitlines()]
        self.assertEqual(lines[:-1], [] if "--summary-only" in options else journal)
        self.assertEqual(lines[-1]["success"], success)
        self.assertEqual(report["success"], success)
        self.assertEqual(report["state"], "completed" if success else "failed")
        self.assertIsNone(report["baseline_cli"])
        self.assertTrue(report["baseline_cli_unchanged"])

    def test_failed_and_warmup_measurements_cannot_contaminate_summary(self):
        good = {"combination": "current/text", "warmup": False, "success": True,
                "wall_s": 2, "records_per_s": 50, "message_mib_per_s": 1,
                "cpu_s": 1, "cpu_user_s": .6, "cpu_system_s": .4,
                "cli_sampled_peak_rss_kib": None, "cli_sampled_peak_hwm_kib": None,
                "wait4_maxrss_kib": 100, "artifact_bytes": 1000}
        warmup = dict(good, warmup=True, wall_s=100)
        failed = dict(good, success=False, wall_s=1000)
        result = bench.summarize([good, warmup, failed], ["current/text"], 2)["current/text"]
        self.assertEqual(result["median"]["wall_s"], 2)
        self.assertIsNone(result["median"]["cli_sampled_peak_rss_kib"])
        self.assertEqual((result["successful_runs"], result["failed_runs"]), (1, 1))
        self.assertFalse(result["complete"])
        failed["warmup"] = True
        self.assertFalse(bench.summarize([good, failed], ["current/text"], 1)["current/text"]["complete"])
        failed["warmup"] = False
        self.assertIsNone(bench.summarize([failed], ["current/text"], 1)["current/text"]["median"])


if __name__ == "__main__":
    unittest.main()
