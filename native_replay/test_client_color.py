import unittest

from client_color import color_patches
from client_probes import omissions


class ColorPatches(unittest.TestCase):
    def setUp(self):
        self.entities = [3148, 2834, 3199]
        self.groups = list(omissions(len(self.entities)))
        self.reset(640)

    def reset(self, width):
        self.width = width
        self.depth = bytearray(width * 8 * 4)
        self.frames = [bytearray([100]) * len(self.depth) for _ in self.groups]

    def paint(self, actor, points, channel=0, gain=12):
        for frame, removed in zip(self.frames, self.groups, strict=True):
            if actor not in removed:
                for x, y in points:
                    frame[(y * self.width + x) * 4 + channel] += gain

    def scan(self):
        return color_patches(self.width, self.frames, self.depth, self.entities)

    def test_separate_qualifying_regions_share_bounds_for_the_same_owner(self):
        self.paint(1, [(x, 0) for x in range(4)])
        self.paint(1, [(5, 1), (6, 1), (6, 2), (6, 3), (7, 3)], channel=2)
        self.paint(1, [(10, 5), (11, 5), (12, 5)])
        self.paint(2, [(x, 3) for x in range(8, 12)], channel=1)
        self.paint(3, [(x, 7) for x in range(636, 640)])
        self.depth[3::4] = bytes([255]) * (self.width * 8)
        self.assertEqual(
            self.scan(),
            [
                {"entity": 2834, "pixels": 4, "bbox": [8, 3, 12, 4]},
                {"entity": 3148, "pixels": 9, "bbox": [0, 0, 8, 4]},
                {"entity": 3199, "pixels": 4, "bbox": [636, 7, 640, 8]},
            ],
        )

    def test_row_wrap_diagonals_and_separate_specks_never_combine(self):
        self.paint(2, [(638, 0), (639, 0), (0, 1), (1, 1), (2, 2), (3, 2)])
        self.assertEqual(self.scan(), [])

    def test_area_and_depth_clearance_scale_with_training_pixels(self):
        self.reset(1280)
        self.paint(1, [(x, 1) for x in range(19)])
        self.paint(2, [(x, 3) for x in range(100, 115)])
        self.depth[4 * (4 * self.width) + 2] = 1
        self.assertEqual(self.scan(), [])
        self.paint(1, [(19, 1)])
        self.assertEqual(
            self.scan(), [{"entity": 3148, "pixels": 16, "bbox": [4, 1, 20, 2]}]
        )

    def test_margin_clips_at_edges(self):
        self.paint(1, [(x, 0) for x in range(4)])
        self.depth[4 * 639] = 1
        self.depth[-4] = 1
        self.assertEqual(len(self.scan()), 1)

    def test_shadows_alpha_and_weak_changes_are_ignored(self):
        points = [(x, 0) for x in range(10)]
        self.paint(3, points, gain=-50)
        self.paint(3, points, channel=1, gain=11)
        self.paint(3, points, channel=3, gain=100)
        self.assertEqual(self.scan(), [])

    def test_same_channel_must_agree_across_every_pair_and_control(self):
        self.paint(3, [(x, 0) for x in range(4)])
        for frame in self.frames:
            with self.subTest(initial=frame[0]):
                before = frame[:4]
                frame[:4] = bytes([106, 250, 100, 100])
                self.assertEqual(self.scan(), [])
                frame[:4] = before

    def test_pairwise_contrast_alone_cannot_identify_a_stable_owner(self):
        self.paint(1, [(x, 0) for x in range(4)])
        self.frames[2][0] += 20
        self.frames[3][0] += 20
        self.assertEqual(self.scan(), [])

    def test_incomplete_measurement_is_an_error(self):
        with self.assertRaises(ValueError):
            color_patches(self.width, self.frames[:-1], self.depth, self.entities)
        self.frames[-1].pop()
        with self.assertRaises(ValueError):
            self.scan()
