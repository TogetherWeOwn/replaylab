"""Fixture-free tests for the standalone renderer's evidence rules."""

import ctypes
import json
import os
import struct
import unittest
from array import array
from contextlib import nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

from actors import REPLAY_BODY, REPLAY_OBJECT, mesh_groups
from engine_host import validate_game
from environment import SNOW_MATERIAL, cube_fog, environment, metadata, snow_material
from layers import (
    BLACK_MATERIAL,
    EXCLUDE_SNOW,
    FOG_MATERIAL,
    FORWARD_ONLY,
    LEGACY_BLACK,
    LIGHTMAP_CHANNELS,
    NPR_MATERIAL,
    ActorLighting,
    Layer,
    MaterialBool,
    MaterialDraws,
    actor_lighting,
    baked_buffer,
    bind_actor_lighting,
    light_settings,
    overhead_depth,
    projection_parameters,
    shader_settings,
    stringtoken,
    surface_depth,
    vector_slots,
    view_constants,
    world_surface,
)
from perspective import camera, dot, snow_camera
from render import (
    ColorOwnership,
    Display,
    breakables,
    color_channels,
    depth_words,
    groups,
    main,
    material_textures,
    ownership,
    verify_mount,
    world_material_gaps,
)
from scene import Backdrop, ReadbackError, snow_receipt
from scene import surface as read_surface


class EngineTests(unittest.TestCase):
    def test_deferred_markings_keep_the_opaque_color_and_depth(self):
        for handles in ([10], [10, 11, 12, 13]):
            city, markings = Layer(), Layer()
            app = SimpleNamespace(interfaces={}, invoke=lambda *args: None)
            with patch("layers.layer", side_effect=[city, markings]):
                world_surface(app, None, 7, b"Surface", handles)
            self.assertEqual(city.clear, (1 << len(handles)) - 1)
            self.assertEqual(markings.clear, 0)
            for draw in (city, markings):
                self.assertEqual(draw.depth, 7)
                self.assertEqual(draw.colors[: draw.color_count], handles)
            self.assertEqual(markings.include & city.include, 0)
            self.assertTrue(markings.require_draw & 0x10)

    def test_snow_follows_the_mounted_winter_sky(self):
        for name in ("dl_midtown_winter_01", "dl_midtown_winter_12"):
            self.assertEqual(snow_material(f"materials/skybox/{name}.vmat"), SNOW_MATERIAL)
        for name in ("dl_midtown_01", "dl_midtown_winter_01_off", "other_winter_01"):
            self.assertIsNone(snow_material(f"materials/skybox/{name}.vmat"))

    def test_wrong_winter_material_stops_before_drawing(self):
        sky = {"classname": "env_sky", "skyname": "materials/skybox/dl_midtown_winter_01.vmat"}
        probes = dict(
            classname="env_combined_light_probe_volume",
            lightprobetexture="light", lightprobetexture_dlshd="direct", cubemaptexture="cube",
        )
        binding = ctypes.c_void_p(1)
        app = SimpleNamespace(interfaces={}, invoke=lambda *_: b"error.vmat")
        with patch("environment.resource", return_value=nullcontext(ctypes.addressof(binding))):
            with self.assertRaisesRegex(ValueError, "Snow material"):
                with environment(app, [sky, probes], {}):
                    self.fail("An unrelated material reached the scene")

    def test_overhead_includes_glass_but_ignores_recorded_bodies(self):
        roof = Layer()
        app = SimpleNamespace(interfaces={}, invoke=lambda *args: None)
        with patch("layers.layer", return_value=roof), patch("layers.target", return_value=9):
            overhead_depth(app)
        self.assertEqual(roof.depth, 9)
        self.assertEqual(roof.color_count, 0)
        self.assertTrue(roof.include & 0xD000000000)
        self.assertFalse(roof.include & 1)
        self.assertTrue(roof.require_draw & 0x20)
        self.assertTrue(roof.exclude & REPLAY_OBJECT)
        self.assertTrue(roof.exclude_draw & EXCLUDE_SNOW)

    def test_overhead_projects_the_map_extents_and_street_height(self):
        view = snow_camera()
        matrix = struct.unpack_from("<16f", view, 0x388)
        for point, expected in (
            ((-10752, -10752, -500), (-1, -1, 0)),
            ((10752, 10752, 14440), (1, 1, 1)),
            ((0, 0, 256), (0, 0, 756 / 14940)),
        ):
            for i, value in enumerate((*expected, 1)):
                self.assertAlmostEqual(dot(matrix[4 * i : 4 * i + 4], (*point, 1)), value, 6)

    def test_snow_depth_and_normals_ignore_the_cast_but_keep_prop_depth(self):
        main, ground, normals, overlay = (Layer() for _ in range(4))
        app = SimpleNamespace(interfaces={}, invoke=lambda *args: None)
        with patch("layers.layer", side_effect=[main, ground, normals, overlay]):
            surface_depth(app, None, 7, b"Main")
            surface_depth(app, None, 8, b"Scenery", exclude=REPLAY_BODY)
            world_surface(app, None, 8, b"Normals", [9], exclude=REPLAY_BODY)
        self.assertEqual(main.depth, 7)
        self.assertFalse(main.exclude & REPLAY_BODY)
        for draw in (ground, normals):
            self.assertEqual(draw.depth, 8)
            self.assertTrue(draw.exclude & REPLAY_BODY)
            self.assertFalse(draw.exclude & REPLAY_OBJECT)
        self.assertEqual(main.clear, ground.clear)
        self.assertEqual(main.include, ground.include)

    @patch("scene.SNOW_SIZE", 2)
    def test_snow_holds_either_depth_change_even_after_restoration(self):
        initial = {"state": "inactive"}
        raw = struct.pack("<fI", 0.125, 3) * 4
        ground = struct.pack("<fI", 0.5, 2)
        evidence = snow_receipt(initial, raw, ground, 1)
        self.assertEqual(evidence["state"], "active")
        self.assertTrue(evidence["stable"])
        padding = struct.pack("<fI", 0.125, 9) * 4
        self.assertEqual(snow_receipt(evidence, padding, ground, 1), evidence)
        for top, floor in ((ground + raw[8:], ground), (raw, bytes(8))):
            changed = snow_receipt(evidence, top, floor, 1)
            self.assertFalse(snow_receipt(changed, raw, ground, 1)["stable"])
        nan = struct.pack("<fI", float("nan"), 0)
        for bad in (raw[:-1], bytes(32), nan * 4):
            with self.assertRaises(ValueError):
                snow_receipt(initial, bad, ground, 1)
        for bad in (ground[:-1], nan):
            with self.assertRaises(ValueError):
                snow_receipt(initial, raw, bad, 1)

    def test_only_selected_materials_of_a_mixed_mesh_enter_the_forward_pass(self):
        class Mesh:
            tables = {}

            def invoke(self, name, method, result, callback):
                self.classify = callback[1]

        mesh = Mesh()
        material = ctypes.c_void_p(1)
        address = ctypes.addressof(material)
        draws = MaterialDraws(mesh)

        @MaterialBool
        def read_boolean(m, dst, token):
            ctypes.c_bool.from_address(dst).value = lit
            if token == stringtoken("NoSnowOcclusion"):
                ctypes.c_bool.from_address(dst).value = no_roof
                return True
            return present and token == 0x2BCF29C4

        material_name = ctypes.create_string_buffer(80)

        @ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p)
        def name(m):
            return ctypes.addressof(material_name)

        mesh.tables["material", 1] = {
            0: ctypes.cast(name, ctypes.c_void_p).value,
            9: ctypes.cast(read_boolean, ctypes.c_void_p).value,
        }
        no_roof = False
        for present, lit in [(False, True), (True, False)]:
            self.assertEqual(mesh.classify(address, 0xA1), 0xA1)
        with self.assertRaisesRegex(ValueError, "No forward"):
            draws.verify()
        lit = present = True
        self.assertEqual(mesh.classify(address, 0xA1), FORWARD_ONLY | 0xA1)
        self.assertEqual(mesh.classify(address, 0xA4), FORWARD_ONLY | 0xA4)
        draws.verify()
        no_roof = True
        self.assertEqual(mesh.classify(address, 0xA1), EXCLUDE_SNOW | FORWARD_ONLY | 0xA1)
        material_name.value = BLACK_MATERIAL
        self.assertEqual(mesh.classify(address, 0xA1), LEGACY_BLACK | 0xA1)
        draws.verify()
        material.value = 2
        self.assertEqual(mesh.classify(address, 0x21), 0x21)
        with self.assertRaisesRegex(ValueError, "Material classification failed"):
            draws.verify()

    def test_core_surface_behind_a_stair_cannot_erase_the_stair(self):
        black = struct.pack("<4e", 0, 0, 0, 1)
        sky = struct.pack("<4e", 0.6, 0.4, 0.2, 1)
        plane = Backdrop(struct.pack("<3f", 0, 125, 0), bytes(8) + black + bytes(8), 3, 1)
        near = struct.pack("<fI", 4 / 100, 8)
        distant = struct.pack("<fI", 4 / 6000, 8)
        self.assertEqual(plane.resolve(sky * 3, near * 3), (sky * 3, near * 3))
        expected = distant + struct.pack("<fI", 4 / 125, 8) + distant
        self.assertEqual(plane.resolve(sky * 3, distant * 3), (sky + black + sky, expected))
        self.assertEqual(plane.resolve(None, distant * 3), (None, expected))
        self.assertEqual(plane.resolve(sky * 3, near * 3), (sky * 3, near * 3))

    def test_core_shader_reports_range_along_a_ray(self):
        black = struct.pack("<4e", 0, 0, 0, 1)
        # One pixel off center at a focal length of 9/8.
        ranges = struct.pack("<3f", 120.415946, 0, 0)
        plane = Backdrop(ranges, black + bytes(16), 3, 1)
        _, z = plane.resolve(None, bytes(24))
        self.assertAlmostEqual(struct.unpack_from("<f", z)[0], 4 / 90, places=6)
        for malformed in (0, -1, 0.5, float("inf"), float("nan")):
            with self.assertRaises(ValueError):
                Backdrop(struct.pack("<f", malformed), black, 1, 1)
        with self.assertRaises(ValueError):
            Backdrop(ranges, bytes(8) + black + bytes(8), 3, 1)
        with self.assertRaises(ValueError):
            Backdrop(ranges, black + struct.pack("<4e", 1, 0, 0, 0) + bytes(8), 3, 1)

    def test_surface_distinguishes_empty_pixels_from_missing_readback(self):
        class Device:
            def __init__(self, mode):
                self.mode = mode

            def invoke(self, name, method, result, *args):
                if method == 45:
                    ctypes.c_void_p.from_address(args[0][1]).value = 1
                    return args[0][1]
                if method == 74:
                    if self.mode == "black":
                        ctypes.memset(args[5][1], 0, 16)
                    return self.mode != "failed"
                raise AssertionError(method)

        for mode in ("untouched", "failed"):
            with self.assertRaises(ReadbackError):
                read_surface(Device(mode), 10, 2, 1, 15)
        self.assertEqual(read_surface(Device("black"), 10, 2, 1, 15), bytes(16))

    def test_bad_segment_is_permanent_but_a_gpu_interruption_allows_a_retry(self):
        with TemporaryDirectory() as name:
            root = Path(name).resolve()
            (root / "segment").mkdir()
            (root / "job.json").write_text(json.dumps({"schema": 1, "rows": [{}]}))
            for args in (
                ["segment", "0", "0"],
                ["segment", "-1", "1"],
                ["segment", "0", "2"],
                [".", "0", "1"],
            ):
                with self.assertRaises(ValueError):
                    main(root, args)
            args = ["segment", "0", "1"]
            with patch("render.run", side_effect=ValueError("Invalid asset")):
                with self.assertRaises(ValueError):
                    main(root, args)
            with (
                patch("render.run", side_effect=ReadbackError("Empty surface")),
                patch("sys.stderr"),
            ):
                with self.assertRaises(SystemExit) as exc:
                    main(root, args)
                self.assertEqual(exc.exception.code, 74)

    def test_color_ownership_uses_displayed_rgb_without_depth_or_alpha(self):
        def surface(*red):
            return b"".join(struct.pack("<4H", r, 0, 0, i + 1) for i, r in enumerate(red))

        levels = array("d", [0]) * 65536
        levels[2] = 127
        levels[3] = -1
        data = array("d", [c + 0.5 for c in range(255)]) + levels + array("d", [1] * 8)
        table = Display(data, 8)
        original = surface(2, 2, 2, 0, 2, 1, 0, 0)
        grouped = ColorOwnership(original, [3, 5, 6], table)
        grouped.observe(surface(0, 0, 2, 0, 0, 0, 0, 3))
        grouped.observe(surface(0, 2, 0, 0, 0, 1, 0, 0))
        grouped.observe(surface(2, 0, 0, 0, 0, 0, 0, 0))
        result, ambiguous = grouped.decode()
        self.assertEqual(list(result), [1, 2, 3, 0, 0, 0, 0, 0])
        self.assertEqual((ambiguous, grouped.nonfinite), (2, 1))
        single = ColorOwnership(original, [], table)
        single.observe(surface(0, 2, 2, 0, 0, 0, 0, 0))
        single.observe(surface(2, 0, 2, 0, 0, 0, 0, 0))
        single.observe(surface(2, 2, 0, 0, 2, 1, 0, 0)[:-2] + b"\x11\x12")
        self.assertEqual(single.decode(), (result, 1))
        with self.assertRaises(ValueError):
            single.observe(b"")
        with self.assertRaises(ValueError):
            Display(data[:100], 8)
        with self.assertRaises(ValueError):
            ColorOwnership(original, [], Display(data[:-1], 7))
        with self.assertRaises(ValueError):
            ColorOwnership(original, [3, 5, 6], table).decode()

    def test_visible_change_depends_on_position_and_quantization(self):
        curves = array("d", [c + 0.5 for c in range(255)])
        levels = array("d", [0]) * 65536
        levels[1] = 0.6
        table = Display(curves + levels + array("d", [0.1, 1]), 2)
        original = struct.pack("<4H", 1, 0, 0, 0) * 2
        grouped = ColorOwnership(original, [], table)
        grouped.observe(bytes(16))
        found, ambiguous = grouped.decode()
        self.assertEqual(list(found), [0, 1])
        self.assertEqual(ambiguous, 0)

    def test_styled_actor_uses_the_mounted_material_and_camera_direction(self):
        names = ("g_bNPRBounceDiffuse", "g_bNPRExposureControl", "g_bNPRRimLighting")
        flags = {stringtoken(k): 1 for k in names}
        v = {i + 1: (float(i), 0, 0, 0) for i in range(20)}
        v[stringtoken("g_vNPRExposureTargets")] = (1, 0.5, 0.25, 0)
        v[stringtoken("g_flNPRPrimaryLightCameraWeight")] = (0.5,) * 4
        blocks = []

        def allocate(size):
            storage = ctypes.create_string_buffer(size + 16)
            blocks.append(storage)
            return (ctypes.addressof(storage) + 15) & ~15

        source = ActorLighting(v, flags)
        view = allocate(0x3A0)
        # Keep the existing camera projection vector intact.
        struct.pack_into(
            "<I", (ctypes.c_ubyte * 4).from_address(view), 0, stringtoken("PixelToProj")
        )
        bind_actor_lighting(view, source, 90, allocate)
        values = actor_lighting(view)
        self.assertIn(stringtoken("PixelToProj"), values.vectors)
        self.assertEqual(flags, values.flags)
        self.assertEqual(v, {k: values.vectors[k] for k in v})
        x, y, z, w = values.vectors[stringtoken("g_vNPRPrimaryLightDirection")]
        self.assertAlmostEqual(x, 0.0)
        self.assertAlmostEqual(y, -(0.5**0.5))
        self.assertAlmostEqual(z, 0.5**0.5)
        self.assertEqual(w, 0)
        self.assertEqual(struct.unpack_from("<I", view_constants(), 42 * 16 + 12), (1,))

    def test_bad_character_lighting_is_rejected(self):
        obj = ctypes.create_string_buffer(0x3A0)
        p = ctypes.addressof(obj)
        with self.assertRaisesRegex(ValueError, "direction weight"):
            actor_lighting(p)
        key, value = next(vector_slots(p))
        key.value = stringtoken("g_flNPRPrimaryLightCameraWeight")
        value[0] = 0.5
        with self.assertRaisesRegex(ValueError, "Incomplete"):
            actor_lighting(p)
        value[0] = float("nan")
        with self.assertRaisesRegex(ValueError, "Invalid actor"):
            actor_lighting(p)
        value[0] = 0.5
        ctypes.c_void_p.from_address(p + 0xA8).value = p
        with self.assertRaisesRegex(ValueError, "attribute chain"):
            list(vector_slots(p))

    def test_inactive_fog_culls_underground_surfaces_before_shader_log(self):
        buf = view_constants()
        distance, height = struct.unpack_from("<2f", buf, 256)
        cube_distance, cube_height = struct.unpack_from("<2f", buf, 384)
        for z in (-46.3389, 0.0, 5000):
            self.assertFalse(23530268 > distance and z < height)
            self.assertFalse(278763 > cube_distance or z > cube_height)
        self.assertEqual(struct.unpack_from("<2f", buf, 224), (1.0, 1.0))

    def test_cube_fog_uses_the_active_sky_and_authored_distances(self):
        sky = dict(
            classname="env_sky", skyname="sky.vmat", targetname="winter",
            angles=[0, 0, 0], tint_color=[255] * 3, brightnessscale=1,
        )
        fields = dict(
            source="1", skyentity="winter", startdistance=1000, enddistance=26000,
            falloffexponent=1, heightstart=240, heightwidth=480, heightexponent=0.5,
            lodbiase=1, texture="inactive.vtex",
        )
        entries = {"sky.vmat_c": {"references": ["new_sky.vtex_c"]}, "new_sky.vtex_c": {}}
        text = '====0====\nclassname "env_cubemap_fog"\nStartDisabled false\nangles [0,0,0]\n'
        text += "".join(f"cubemapfog{k} {json.dumps(v)}\n" for k, v in fields.items())
        rows = metadata(text)
        fog = cube_fog(rows, sky, entries)
        self.assertEqual(fog.texture, "new_sky.vtex")
        buf = view_constants(fog, 9)
        start, scale, bias, power = struct.unpack_from("<4f", buf, 18 * 16)
        self.assertAlmostEqual(start + scale * 1000, 0)
        self.assertAlmostEqual(start + scale * 26000, 1)
        self.assertEqual((bias, power), (1, 1))
        self.assertEqual(struct.unpack_from("<4f", buf, 19 * 16)[2:], (0.5, 8))
        self.assertEqual(struct.unpack_from("<2f", buf, 24 * 16), (1000000, 240))
        self.assertEqual(struct.unpack_from("<4f", buf, 25 * 16), (1,) * 4)
        self.assertIsNone(cube_fog([], sky, entries))
        for key, value in (
            ("source", "2"), ("skyentity", "summer"), ("heightwidth", 0),
            ("heightexponent", float("nan")), ("enddistance", 1000),
        ):
            with self.subTest(key=key), self.assertRaises(ValueError):
                cube_fog([{**rows[0], "cubemapfog" + key: value}], sky, entries)
        with self.assertRaises(ValueError):
            cube_fog(rows, sky, {"sky.vmat_c": entries["sky.vmat_c"]})
        with self.assertRaises(ValueError):
            cube_fog(rows + rows, sky, entries)
        with self.assertRaises(ValueError):
            view_constants(fog, 0)

    def test_cube_fog_dispatch_writes_to_the_lit_buffer(self):
        params = shader_settings("D_CUBEMAP_FOG", 211, {"CubeMapFogTexture": 601})
        self.assertEqual(struct.unpack_from("<I", params, 0x110), (stringtoken("D_CUBEMAP_FOG"),))
        self.assertEqual(struct.unpack_from("<I", params, 0x180), (0xFBB845F0,))
        self.assertEqual(struct.unpack_from("<Q", params, 0x1A0), (211,))
        self.assertEqual(struct.unpack_from("<Q", params, 0x1B0), (601,))

    def test_channel_hashes_locate_alpha_only_changes(self):
        hdr = struct.pack("<8H", 1, 2, 3, 4, 5, 6, 7, 8)
        a = color_channels(hdr)
        b = color_channels(hdr[:6] + b"NN" + hdr[8:])
        self.assertEqual(a[:3], b[:3])
        self.assertNotEqual(a[3], b[3])
        with self.assertRaises(ValueError):
            color_channels(hdr[:-1])

    def test_missing_world_input_is_traced_to_its_material(self):
        inputs = world_material_gaps(
            {
                "files": {
                    "props/smoke.vmat_c": {"references": ["base.vtex_c", "absent.vtex_c"]},
                    "lighting.vmat_c": {"references": ["base.vtex_c"]},
                    "scene.vwrld_c": {"references": ["unknown.vmdl_c"]},
                },
                "unresolved": ["absent.vtex_c", "unknown.vmdl_c"],
            }
        )
        self.assertEqual(inputs, {"props/smoke.vmat_c": ["absent.vtex_c"]})

    def test_integer_pixels_unproject_to_camera_relative_rays(self):
        def ray(angles, x, y):
            (dx, dy, x0, y0), columns = projection_parameters(angles, 640, 360)
            coords = (dx * x + x0, dy * y + y0, 1.0, 1.0)
            p = [sum(coords[i] * columns[4 * i + k] for i in range(4)) for k in range(4)]
            return [q / p[3] for q in p[:3]]

        front = ray([0.0, 0.0], 319.5, 179.5)
        self.assertAlmostEqual(front[0], 4.0)
        self.assertAlmostEqual(front[1], 0.0)
        self.assertAlmostEqual(front[2], 0.0)
        left = ray([0.0, 0.0], 0, 0)
        self.assertAlmostEqual(left[1], 4 * (319.5 / 240), places=5)
        self.assertAlmostEqual(left[2], 4 * (179.5 / 240), places=5)
        facing = ray([0.0, 90.0], 319.5, 179.5)
        self.assertAlmostEqual(facing[0], 0.0)
        self.assertAlmostEqual(facing[1], 4.0)

    def test_baked_room_uses_verified_channels_and_the_level_constant_buffer(self):
        level = ctypes.create_string_buffer(0x250)
        start = 0x150
        struct.pack_into("<B7xI", level, start, 1, 3)
        struct.pack_into("<3Q", level, start + 0x10, 66, 77, 88)
        struct.pack_into("<4I", level, start + 0x50, 3, 0xFBD30BC2, 0x46C626BA, 0xBFBB683F)
        struct.pack_into("<Q", level, start + 0x78, 99)
        address = ctypes.addressof(level)
        handles = dict(zip(LIGHTMAP_CHANNELS, [66, 77, 88]))
        constants = baked_buffer(address, handles)
        shader = light_settings(55, handles, constants)
        self.assertEqual(struct.unpack_from("<I", shader, 0x110)[0], 0xF09B8BF7)
        self.assertEqual(struct.unpack_from("<I", shader, 0x140)[0], 1)
        self.assertEqual(struct.unpack_from("<Q", shader, 0x388)[0], 0x834B54A29B42B47D)
        self.assertEqual(struct.unpack_from("<I", shader, 0x230)[0], 0xD43F1C22)
        self.assertEqual(struct.unpack_from("<Q", shader, 0x240)[0], 99)
        self.assertEqual(
            [struct.unpack_from("<Q", shader, 0x1A0 + i * 16)[0] for i in range(4)],
            [55, 66, 77, 88],
        )
        with self.assertRaises(ValueError):
            baked_buffer(address, {**handles, LIGHTMAP_CHANNELS[0]: 77})
        for offset in (0x78, 0x54, 8, 0x50, 0):
            missing = ctypes.create_string_buffer(level.raw)
            struct.pack_into("<I", missing, start + offset, 0)
            with self.assertRaises(ValueError):
                baked_buffer(ctypes.addressof(missing), handles)

    def test_baked_map_omits_duplicate_sun_and_disabled_sky(self):
        text = '====1====\nclassname "light_environment"\nenabled true\n====2====\nclassname "env_sky"\nStartDisabled false\nbrightnessscale 2.0\n====3====\nclassname "env_sky"\nStartDisabled true\n'
        self.assertEqual(metadata(text), [{"classname": "env_sky", "brightnessscale": 2.0}])

    def test_grouped_layers_match_one_at_a_time_even_under_occlusion(self):
        codes = [3, 5, 6, 9, 10, 12]
        ids = [42, 7, 800, 37, 240, 126]
        pixels = [
            (0, 60, 55, 0, 45, 0),
            (90, 100, 99, 63, 0, 1),
            (90, 0, 91, 99, 92, 96),
            (0, 0, 0, 0, 0, 0),
            (0, 0, 45, 12, 51, 60),
            (0, 0, 0, 0, 60, 59),
        ]

        def depth(gone):
            return array(
                "I", (max([30] + [v for k, v in zip(ids, row) if k not in gone]) for row in pixels)
            )

        full, empty = depth([]), depth(ids)
        slow = ownership(full, empty, [depth({k}) for k in ids])
        fast = ownership(full, empty, [depth(group) for group in groups(ids, codes)], codes)
        self.assertEqual(fast, slow)
        self.assertEqual(fast[0].tolist(), [2, 2, 4, 0, 6, 5])
        self.assertEqual(fast[1]["foreground"], 5)
        broken = groups(ids, codes)[:-1]
        with self.assertRaisesRegex(ValueError, "Missing omission"):
            ownership(full, empty, [depth(group) for group in broken], codes)

    def test_grouped_ambiguous_depth_is_held(self):
        full, empty = array("I", [33]), array("I", [12])
        # Tied owners with signatures 3 and 5 expose background only on bit 0.
        labels, stats = ownership(full, empty, [empty, full, full, full], [3, 5, 6, 9, 10, 12])
        self.assertEqual(labels.tolist(), [0])
        self.assertEqual(stats["overlaps"], 1)
        for codes in ([1, 1], [1, 3], [1, 0], [1, 1 << 22], [1, 2, 4]):
            with self.assertRaises(ValueError):
                groups([4, 7], codes)
        _, stats = ownership(full, empty, [array("I", [11])])
        self.assertTrue(stats["nearer"])

    def test_only_farther_pixels_belong_to_the_omitted_actor(self):
        full = [6, 7, 10, 8]
        mask, check = ownership(
            array("I", full),
            array("I", [2, 7, 3, 8]),
            [array("I", [4, 7, 10, 8]), array("I", [6, 7, 3, 8])],
        )
        self.assertEqual(list(mask), [1, 0, 2, 0])
        self.assertEqual(check, dict(nearer=0, overlaps=0, unowned=0, outside=0, foreground=2))

    def test_ambiguous_evidence_is_counted(self):
        _, check = ownership(
            array("I", [7, 7, 7, 7]),
            array("I", [7, 2, 3, 3]),
            [array("I", [3, 2, 7, 7]), array("I", [7, 3, 8, 7])],
        )
        self.assertEqual(check, dict(nearer=1, overlaps=1, unowned=2, outside=1, foreground=3))
        with self.assertRaises(ValueError):
            ownership(array("I", [1]), array("I", [1]), [array("I", [1, 2])])
        with self.assertRaises(ValueError):
            ownership([], [], [])

    def test_depth_keeps_the_first_word_and_rejects_bad_ranges(self):
        self.assertEqual(
            depth_words(struct.pack("<fIfI", 0.5, 0xFFFFFFFF, 0.0, 1), 2).tolist(), [0x3F000000, 0]
        )
        for x in (-1.0, 1.001, float("nan"), float("inf")):
            with self.assertRaises(ValueError):
                depth_words(struct.pack("<fI", x, 0), 1)
        with self.assertRaises(ValueError):
            depth_words(bytes(4), 1)

    def test_layout_and_camera_are_stable(self):
        self.assertEqual(stringtoken("Deferred"), 0xEB29AC9E)
        self.assertEqual(stringtoken("Depth"), 0x37233BA9)
        cam = camera([0.0, 0.0, 0.0], [0.0, 0.0], 2560, 1440)
        vp = struct.unpack_from("<16f", cam, 0x288)
        for xyz, expected in [
            ([100, 0, 0], [1280, 720]),
            ([100, -50, 0], [1760, 720]),
            ([100, 0, 25], [1280, 480]),
        ]:
            clip = [sum(a * b for a, b in zip(vp[i : i + 4], xyz + [1])) for i in range(0, 16, 4)]
            point = [1280 * (1 + clip[0] / clip[3]), 720 * (1 - clip[1] / clip[3])]
            for v, w in zip(point, expected):
                self.assertAlmostEqual(v, w, places=3)

    def test_mask_is_not_truncated_to_one_byte(self):
        obj = ctypes.create_string_buffer(0x100)
        details = ctypes.create_string_buffer(0x430)
        ctypes.c_void_p.from_buffer(obj, 0xC0).value = ctypes.addressof(details)
        mesh_groups(None, ctypes.addressof(obj), "0000000000000009")
        self.assertEqual(obj.raw[0xAF], 9)
        mesh_groups(None, ctypes.addressof(obj), "8000000000000001")
        self.assertEqual(obj.raw[0xAF], 0)
        self.assertEqual(struct.unpack_from("<Q", details, 0x420)[0], 2**63 + 1)
        with self.assertRaises(ValueError):
            mesh_groups(None, ctypes.addressof(obj), "10000000000000001")

    def test_profile_rejects_a_modified_binary_before_loading(self):
        if os.name != "nt":
            self.skipTest("Windows profiles only")
        with TemporaryDirectory() as td:
            root = Path(td)
            folder = root / "bin/win64"
            folder.mkdir(parents=True)
            profile = json.loads(Path(__file__).with_name("profile.json").read_bytes())
            for name in profile["modules"]:
                (folder / (name + ".dll")).write_bytes(b"different")
            with patch("ctypes.CDLL") as load:
                with self.assertRaisesRegex(ValueError, "Unverified engine module"):
                    validate_game(root)
                load.assert_not_called()

    def test_breakables_require_both_clocks_and_an_unambiguous_model(self):
        item = dict(entity=3, serial=89, model="f", mesh_mask="4")
        model = dict(model_id="f", mesh_mask="4", model="models/crate.vmdl", bind_pose=True)
        frame = dict(engine=201, active=[item], inactive=2, held=[], other_subclasses=1)

        def select(view, models=(model,), objects=(item,)):
            motion = dict(
                breakables=dict(frames={"187": dict(frame, active=list(objects))}, models=models)
            )
            return breakables(motion, view, [dict(entity=1)])

        row = dict(engine=201, tick=187)
        props, receipt = select(row)
        self.assertEqual(props, [("models/crate.vmdl", item)])
        self.assertEqual(
            receipt,
            dict(
                engine=201, active=1, vaults=0, vault_actors=[], bind_pose=1, inactive=2,
                held=0, other_subclasses=1,
            ),
        )
        vault = dict(item, entity=4, kind="vault")
        scenery, receipt = select(row, objects=[item, vault])
        self.assertEqual(scenery, [("models/crate.vmdl", item), ("models/crate.vmdl", vault)])
        self.assertEqual((receipt["active"], receipt["vaults"]), (2, 1))
        self.assertEqual(receipt["vault_actors"], [[4, 89]])
        with self.assertRaisesRegex(ValueError, "prop class"):
            select(row, objects=[dict(vault, kind="unknown")])
        with self.assertRaisesRegex(ValueError, "clock"):
            select(dict(row, engine=200))
        with self.assertRaises(KeyError):
            select(dict(row, tick=188))
        with self.assertRaisesRegex(ValueError, "Duplicate breakable model"):
            select(row, [model, model])
        with self.assertRaisesRegex(ValueError, "mesh group"):
            select(row, [dict(model, mesh_mask="8")])
        for bad in ([item, item], [dict(item, entity=1)]):
            with self.assertRaisesRegex(ValueError, "entity"):
                select(row, objects=bad)

    def test_material_graph_obeys_overrides_and_handles_cycles(self):
        with TemporaryDirectory() as td:
            ledger = Path(td) / "entries.jsonl"

            def line(pack, name, *refs):
                return (
                    json.dumps(
                        dict(
                            package=pack,
                            path=name + "_c",
                            preload=2,
                            size=45,
                            crc32=28,
                            resource=dict(references=refs),
                        )
                    )
                    + "\n"
                )

            ledger.write_text(
                line("map", "sky.vmat", "sky.vtex")
                + line("core", "sky.vmat", "other.vtex")
                + line("map", "sky.vtex")
                + line("base", "materials/dev/deferred_lighting.vmat")
                + line("base", NPR_MATERIAL)
                + line("base", FOG_MATERIAL)
                + line("base", "models/crate.vmdl", "models/crate.vtex")
                + line("base", "models/crate.vtex")
                + line("base", "actors/a.vmdl", "actors/a.vmat")
                + line("base", "actors/a.vmat", "actors/a.vmdl", "actors/missing.vtex")
            )
            files, missing, extra = material_textures(
                ledger,
                {"assets": {"key": {"model": "actors/a.vmdl"}}},
                {"package_order": ["map", "base", "core"], "world": {"files": {}}},
                [{"assets": "key"}],
                "sky.vmat",
                ["models/crate.vmdl"],
            )
            self.assertEqual(files, ["models/crate.vtex_c", "sky.vtex_c"])
            self.assertEqual(missing, ["actors/missing.vtex_c"])
            self.assertEqual(extra["actors/a.vmdl_c"], (47, 28))
            self.assertEqual(extra[FOG_MATERIAL + "_c"], (47, 28))

    def test_mount_proof_checks_map_sha_and_extra_crc(self):
        import hashlib
        from types import SimpleNamespace

        app = SimpleNamespace()
        name = "main.vmdl_c"
        world = {
            "files": {name: dict(size=4, preload=1, crc32=23, sha256="7a" * 32)},
            "bytes": 5,
            "sha256_files": hashlib.sha256(name.encode() + b"\x00" + b"z" * 32).hexdigest(),
        }
        extra = {"alt.vmdl_c": (5, 23)}
        with patch("render.load_hash", return_value=(5, 23, "7a" * 32)):
            result = verify_mount(app, world, extra)
            self.assertEqual((result["midtown"]["bytes"], result["additional"]["files"]), (5, 1))
            self.assertEqual(app.verified_models, {name, "alt.vmdl_c"})
            with self.assertRaisesRegex(ValueError, "payload"):
                verify_mount(app, world, {"alt.vmdl_c": (5, 20)})
            world["files"][name]["sha256"] = "77" * 32
            with self.assertRaisesRegex(ValueError, "entry changed"):
                verify_mount(app, world, extra)


if __name__ == "__main__":
    unittest.main()
