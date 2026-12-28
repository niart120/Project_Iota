"""Synthetic traces only. No devices or server required."""

import json
import tempfile
import unittest
from pathlib import Path

from report import report, trends
from soak import write_window
from soak_html import render


class ReportTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.logs = self.root / "logs" / "iota-100-1"
        self.logs.mkdir(parents=True)
        (self.logs / ".finished").touch()
        (self.root / "stderr.txt").write_text("[info] shutdown\n")
        (self.logs / "diagnostics.jsonl").write_text(
            '{"data":{"message":"shutdown","level":"info"}}\n'
        )
        self.line = (
            json.dumps(
                {
                    "data": {
                        "kind": "access",
                        "value": {
                            "path": "/api/v1/status",
                            "status": 200,
                            "padding": "a" * 95,
                        },
                    }
                }
            )
            + "\n"
        )
        (self.logs / "access.jsonl").write_bytes(self.line.encode())
        self.generate(61)

    def save(self):
        (self.root / "run.json").write_text(json.dumps(self.run))
        (self.root / "input.jsonl").write_text(
            "".join(json.dumps(x) + "\n" for x in self.inputs)
        )

    def generate(self, seconds):
        self.run = {
            "seconds": seconds,
            "pid": 1,
            "completed": True,
            "exit_code": 0,
            "start_us": 1000000,
            "end_us": 1000000 + seconds * 1000000 + 40000,
            "recording_errors": {},
            "baseline": {"cpu_s": 0},
            "sha256": "0" * 64,
            "video": {
                "width": 1920,
                "height": 1080,
                "fps": 60,
                "pixel_format": "bgr24",
            },
            "audio": {"rate": 48000, "channels": 2, "sample": "s16le"},
        }
        self.inputs = []
        for i in range(seconds):
            due = 1200000 + i * 1000000
            self.inputs.append(
                {
                    "s": i,
                    "delays": [100, 200],
                    "margin": 100000,
                    "cpu_s": i / 3,
                    "rss": 123,
                    "private_bytes": 123,
                    "handles": 10,
                    "at_us": due + 60000,
                    "request_id": str(i),
                    "due_us": due,
                    "sent_us": [due + 100, due + 50200],
                    "observation_id": i + 1,
                    "image_us": due - 120000,
                    "observe_us": 500,
                }
            )
        self.save()
        for name in ["video0", "video2", "audio1", "audio3"]:
            self.generate_stream(name, seconds)

    def generate_stream(self, name, seconds=61, *, missing=0, peak=False, sparse=False):
        hz = 60 if name.startswith("video") else 100
        with (
            (self.root / (name + ".jsonl")).open("w") as f,
            (self.root / (name + ".i64")).open("wb") as raw,
        ):
            for s in range(0, seconds, 60):
                end = min(s + 60, seconds)
                n = 1 if sparse else (end - s) * hz
                values = [10224 if peak and s else 1234] * (n - missing)
                write_window(f, raw, values, end, s * hz, end * hz - 1, missing, 20000)

    def collect(self):
        self.save()
        return report(self.root)["checks"]

    def test_exact_quantiles_and_short_run(self):
        r = report(self.root)
        self.assertTrue(r["checks"]["passed"], r["checks"])
        self.assertFalse(r["checks"]["passed_8h"])
        self.assertEqual(r["total"]["observations"], 61)
        self.assertEqual(r["total"]["streams"]["video0"]["median"], 1234)
        self.assertEqual(len(r["minutes"]), 2)

    def test_peak_cannot_hide_behind_passing_total(self):
        self.generate_stream("video2", peak=True)
        r = report(self.root)
        self.assertEqual(r["total"]["streams"]["video2"]["median"], 1234)
        self.assertEqual(r["total"]["streams"]["video2"]["worst_median"], 10224)
        self.assertFalse(r["checks"]["passed"])
        self.assertEqual(r["verdict"], "review_required")
        self.assertTrue(r["minutes"][1]["issues"])

    def test_synthetic_eight_hour_coverage(self):
        self.generate(28800)
        part = self.line.encode() * (65536 // len(self.line))
        for i in (4, 5):
            (self.logs / f"access.{i}.jsonl").write_bytes(part)
        checks = report(self.root)["checks"]
        self.assertTrue(checks["passed_8h"], checks)
        (self.root / "audio3.jsonl").unlink()
        self.assertFalse(report(self.root)["checks"]["passed_8h"])

    def test_unreliable_coverage(self):
        self.generate_stream("video0", sparse=True)
        self.assertEqual(report(self.root)["verdict"], "incomplete")
        self.generate_stream("video0")
        path = self.root / "video0.jsonl"
        for patch in ({"s": 61}, {"seq": 22}, {"n": 2}):
            original = path.read_text()
            rows = original.splitlines()
            rows[0] = json.dumps(dict(json.loads(rows[0]), **patch))
            path.write_text("\n".join(rows) + "\n")
            self.assertFalse(report(self.root)["checks"]["passed"])
            path.write_text(original)
        (self.root / "video0.i64").write_bytes(b"")
        self.assertFalse(report(self.root)["checks"]["passed"])

    def test_incorrect_load_does_not_qualify(self):
        self.run["video"]["width"] = 320
        self.assertFalse(self.collect()["passed"])

    def test_incomplete_observations_elapsed_and_shutdown(self):
        self.run.update(end_us=6200000, completed=False, exit_code=2)
        self.inputs[1]["observation_id"] = 1
        (self.logs / ".finished").unlink()
        results = self.collect()
        self.assertIn("observation coverage", results["failures"])
        self.assertIn("elapsed", results["failures"])
        self.assertIn("missing .finished", results["failures"])
        self.assertFalse(results["passed"])

    def test_input_and_audio_are_strict(self):
        self.generate_stream("audio1", missing=1)
        self.inputs[0]["delays"][0] = -1
        self.inputs[0]["sent_us"][0] -= 101
        self.inputs[1]["margin"] = 0
        checks = self.collect()
        self.assertIn("early input", checks["failures"])
        self.assertIn("input margin", checks["failures"])
        self.assertIn("audio1 missed", checks["failures"])

    def test_log_retention_and_memory_review(self):
        self.inputs[0]["private_bytes"] = 1000000001
        self.save()
        self.assertEqual(report(self.root)["verdict"], "review_required")
        for i in range(1, 4):
            (self.logs / f"access.{i}.jsonl").write_bytes(self.line.encode())
        self.assertIn("log rotation", self.collect()["failures"])

    def test_sequence_gap_and_last_write_fault(self):
        path = self.root / "audio1.jsonl"
        original = path.read_text()
        rows = original.splitlines()
        for patch in ({"first_seq": 6099}, {"max_gap_us": 50000000}):
            rows[1] = json.dumps(dict(json.loads(original.splitlines()[1]), **patch))
            path.write_text("\n".join(rows) + "\n")
            self.assertFalse(report(self.root)["checks"]["passed"])
        path.write_text(original)
        (self.root / "stderr.txt").write_text("access: failed after final status")
        self.assertFalse(report(self.root)["checks"]["passed"])

    def test_invalid_measurement_timestamps(self):
        for key, bad in [("margin", 300000), ("observe_us", 5000000), ("image_us", 1)]:
            old = self.inputs[1][key]
            self.inputs[1][key] = bad
            self.assertFalse(self.collect()["passed"], key)
            self.inputs[1][key] = old

    def test_interrupted_and_old_records_cannot_pass(self):
        (self.root / "run.json").unlink()
        old = report(self.root)
        self.assertIsNone(old["checks"])
        self.assertEqual(old["verdict"], "incomplete")
        self.assertEqual(old["total"]["input_us"]["n"], 122)

    def test_html_escapes_environment_and_preserves_partial_measurement(self):
        self.run.update(platform="<test>", completed=False)
        self.save()
        html = render(report(self.root))
        self.assertIn("&lt;test&gt;", html)
        self.assertNotIn("<test>", html)

    def test_rising_only_uses_full_hours(self):
        hours = [
            {
                "handles": [v, v, v],
                "streams": {},
                "cpu_cores": 0.5,
                "input_us": {"p99": 600},
            }
            for v in [7, 8, 9, 10, 1]
        ]
        values = trends(hours, 4 * 3600 + 15)
        self.assertTrue(values["handles min"]["rising"])
        self.assertEqual(values["handles min"]["first_half"], 7.5)
        self.assertEqual(values["handles min"]["last_half"], 9.5)

    def test_video_skip_needs_review_not_product_failure(self):
        self.generate_stream("video2", missing=1)
        result = report(self.root)
        self.assertEqual(result["verdict"], "review_required")
        self.assertEqual(result["checks"]["failed"], [])

    def test_live_report_accepts_only_complete_records(self):
        self.run.update(completed=False, exit_code=None)
        self.save()
        with (self.root / "input.jsonl").open("a") as f:
            f.write('{"partial":')
        r = report(self.root)
        self.assertEqual(r["seconds"], 61)
        self.assertEqual(r["verdict"], "incomplete")


if __name__ == "__main__":
    unittest.main()
