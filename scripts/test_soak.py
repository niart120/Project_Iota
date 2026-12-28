import io
import struct
import unittest

from soak import write_window


class WindowTest(unittest.TestCase):
    def test_samples_preserve_acquisition_order_and_quantiles(self):
        output = io.BytesIO()
        rows = io.StringIO()
        write_window(rows, output, [60, 20, 40], 60.01, 110, 113, 1, 22000)
        self.assertEqual(struct.unpack("<3q", output.getvalue()), (60, 20, 40))
        import json

        row = json.loads(rows.getvalue())
        self.assertEqual((row["first_seq"], row["seq"], row["missed"]), (110, 113, 1))
        self.assertEqual(
            (row["median"], row["p95"], row["max_gap_us"]), (40, 60, 22000)
        )


if __name__ == "__main__":
    unittest.main()
