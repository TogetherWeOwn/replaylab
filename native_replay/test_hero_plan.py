import unittest
from dataclasses import replace

from hero_plan import Sampling, chunks, selected, validate_frame, validate_header


def hero(entity=75, hero_id=52):
    return dict(
        entity=entity,
        serial=12,
        hero=hero_id,
        team=2,
        origin=[120, 80, 40],
        eye=[358.0, 359.0],
    )


def frame(tick):
    return dict(tick=tick, engine_tick=tick + 70, heroes=[hero(), hero(91, 13)])


def header():
    return dict(
        schema=1,
        match=7,
        client=6965,
        recording="a" * 64,
        play=dict(start=2, end_exclusive=140, winner=3),
        stride=1,
        offset=0,
        tick_rate=64,
    )


class PlanTests(unittest.TestCase):
    def test_selects_all_heroes_on_requested_grid_until_exclusive_end(self):
        opts = Sampling(every=4, offset=1, start=10, stop=21)
        rows = [frame(t) for t in range(9, 24)]
        events = list(selected(rows, opts))
        self.assertEqual(
            [(t["tick"], t["hero"]) for t in events],
            [(13, 52), (13, 13), (17, 52), (17, 13)],
        )
        self.assertEqual(
            list(selected(rows, replace(opts, heroes=(13,), limit=1))), [events[1]]
        )

    def test_one_step_and_serial_change(self):
        rows = [frame(t) for t in range(10, 15)]
        rows[3]["heroes"][0]["serial"] = 16
        rows[4]["heroes"][0]["serial"] = 16
        opts = Sampling(every=1, heroes=(52,))
        batches = list(chunks(selected(rows, opts), opts))
        self.assertEqual(
            [[x["tick"] for x in group] for group in batches], [[10, 11, 12], [13, 14]]
        )

    def test_breaks_at_gaps_and_at_chunk_size(self):
        opts = Sampling(every=1, heroes=(52,), chunk=2)
        events = selected(map(frame, [11, 12, 13, 16, 17]), opts)
        self.assertEqual(
            [[x["tick"] for x in group] for group in chunks(events, opts)],
            [[11, 12], [13], [16, 17]],
        )

    def test_invalid_times_identity_and_repeated_player(self):
        h = header()
        validate_header(h)
        validate_frame(frame(9), h, 0)
        for f in [
            frame(8),
            frame(140),
            frame(11) | {"heroes": [hero(), hero()]},
            frame(12) | {"heroes": [hero() | {"eye": [float("nan"), 0]}]},
            frame(12) | {"heroes": [hero() | {"entity": 65537}]},
        ]:
            with self.assertRaises(ValueError):
                validate_frame(f, h, 0)
        with self.assertRaises(ValueError):
            validate_frame(frame(9), h, 9)
        for kw in [
            dict(every=0),
            dict(every=4, offset=4),
            dict(chunk=0),
            dict(limit=-1),
            dict(start=12, stop=12),
        ]:
            with self.assertRaises(ValueError):
                Sampling(**kw)
        with self.assertRaises(ValueError):
            Sampling(every=1).check_grid(h | dict(stride=2))
