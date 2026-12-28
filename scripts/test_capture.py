"""Device-free acceptance checks. Never enumerate host devices."""

import unittest
from unittest.mock import patch

import capture_check as c


class CaptureTest(unittest.TestCase):
    def test_exact_ids_and_ambiguous_or_absent_devices(self):
        item = {"device": "camera:1", "name": "Same"}
        other = dict(item, device="camera:10")
        self.assertEqual(c.select([item, other], "camera:1"), "camera:1")
        for items in ([], [other], [item, item]):
            with self.assertRaises(c.Incomplete):
                c.select(items, "camera:1")

    def test_lists_compare_kind_ids_and_warnings_ignoring_order(self):
        devices = [{"device": d} for d in ["a", "b"]]
        http = {"devices": devices, "warnings": ["warn"]}
        mcp = dict(http, kind="video", devices=devices[::-1])
        self.assertTrue(c.agree("video", http, mcp))
        for change in ({"kind": "audio"}, {"devices": []}, {"warnings": []}):
            self.assertFalse(c.agree("video", http, dict(mcp, **change)))
        ports = {"devices": [{"port": "COM1"}], "mock_available": True}
        self.assertTrue(c.agree("input", ports, dict(ports, kind="input")))

    def test_reject_transient_and_failed_disconnect(self):
        for status in ("connected", "releasing", "failed", "connecting"):
            with self.assertRaises(AssertionError):
                c.disconnected(
                    {"status": status, "format": None, "error": None, "device": None}
                )

    def test_mock_mode_never_calls_lists_or_input_commands(self):
        with (
            patch.object(c, "post", side_effect=AssertionError("unexpected request")),
            patch.object(c, "exercise") as exercise,
        ):
            c.verify(100, {}, mock_only=True)
            exercise.assert_called_once()

    def test_ponkan_must_be_the_same_physical_device(self):
        def http(_, op):
            devices = [] if op == "input/list" else [{"device": "ponkan:" + op}]
            return {"devices": devices, "mock_available": False, "warnings": []}

        def mcp(_, name, args):
            kind = args["kind"]
            return {"structuredContent": dict(http(None, kind + "/list"), kind=kind)}

        with (
            patch.object(c, "post", http),
            patch.object(c, "tool", mcp),
            patch("builtins.print"),
            self.assertRaises(c.Incomplete),
        ):
            c.verify(0, {}, video="ponkan:video/list", audio="ponkan:audio/list")

    def test_missing_mcp_candidate_blocks_capture(self):
        def http(_, op):
            kind = op.split("/")[0]
            if kind == "input":
                return {"devices": [], "mock_available": False}
            return {"devices": [{"device": "ponkan:index:0"}], "warnings": []}

        def mcp(_, name, args):
            kind = args["kind"]
            return {
                "structuredContent": dict(
                    http(None, kind + "/list"), kind=kind, devices=[]
                )
            }

        with (
            patch.object(c, "post", http),
            patch.object(c, "tool", mcp),
            patch("builtins.print"),
            patch.object(c, "exercise") as exercise,
            self.assertRaises(c.Incomplete),
        ):
            c.verify(0, {}, video="ponkan:index:0", audio="ponkan:index:0")
        exercise.assert_not_called()

    def test_changing_generation_is_mandatory(self):
        with self.assertRaises(AssertionError):
            c.check_format(
                "video",
                {
                    "width": 1,
                    "height": 1,
                    "fps": 60,
                    "pixel_format": "bgr24",
                    "generation": "old",
                },
                ["old", "recent"],
            )


if __name__ == "__main__":
    unittest.main()
