import unittest
from read_trace import HEADER, LANE, ROW, ROWS, SIZE, decode, summarize


def fixture():
    data = bytearray(SIZE)
    HEADER.pack_into(data, 0, b"ARIAT01", 20_000, 10_000, 1000)
    for core in range(4):
        off = HEADER.size + core * (LANE.size + ROWS * ROW.size)
        LANE.pack_into(data, off, core, ROWS, 0, 0)
        for i in range(ROWS):
            ROW.pack_into(data, off + LANE.size + ROW.size*i,
                          10_000+i*1000, i*250, i)
    return data


class TestTrace(unittest.TestCase):
    def test_full(self):
        for error, cpu_error, rows in decode(fixture()):
            self.assertEqual((error, cpu_error, len(rows)), (0, 0, 1801))
            self.assertEqual(rows[-1]["elapsed_ms"], 90_000)
            self.assertIn("busy 75.000%  sampler 0.100%", summarize(rows))
            self.assertEqual(rows[-1]["wake_delay_ms"], 0)

    def test_delayed(self):
        data = fixture()
        LANE.pack_into(data, HEADER.size, 0, 2, 0, 0)
        ROW.pack_into(data, HEADER.size + LANE.size + ROW.size, 13_100, 1550, 3)
        rows = decode(data)[0][2]
        self.assertEqual(rows[1]["missed"], 2)
        self.assertEqual(rows[1]["wake_delay_ms"], 105)
        self.assertEqual(rows[1]["busy_pct"], 50)

    def test_errors(self):
        data = fixture()
        LANE.pack_into(data, HEADER.size, 0, 0, 123, 0)
        LANE.pack_into(data, HEADER.size + LANE.size + ROWS*ROW.size, 1, ROWS, 0, 456)
        lanes = decode(data)
        self.assertEqual(lanes[0], (123, 0, []))
        self.assertIn("sampler n/a", summarize(lanes[1][2]))

    def test_bad_clock(self):
        data = fixture()
        ROW.pack_into(data, HEADER.size + LANE.size + ROW.size, 10_000, 0, 0)
        with self.assertRaises(ValueError):
            decode(data)

    def test_corrupt(self):
        data = fixture()
        for bad in (data[:-1], data+b"x", bytes(SIZE)):
            with self.assertRaises(ValueError):
                decode(bad)

    def test_counter_discontinuity(self):
        data = fixture()
        ROW.pack_into(data, HEADER.size + LANE.size + ROW.size, 11_000, 1001, 2)
        self.assertIsNone(decode(data)[0][2][1]["busy_pct"])


if __name__ == "__main__":
    unittest.main()
