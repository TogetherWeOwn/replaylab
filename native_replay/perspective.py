"""Native free camera and the overhead view for Midtown winter materials."""

import ctypes as C
import math
import struct
from math import cos, radians, sin


def dot(a, b):
    return sum(x * y for x, y in zip(a, b))


def product(a, b):
    return [[dot(row, col) for col in zip(*b)] for row in a]


def inverse(m):
    a = [list(r) + [float(i == j) for j in range(4)] for i, r in enumerate(m)]
    for i in range(4):
        k = max(range(i, 4), key=lambda j: abs(a[j][i]))
        a[k], a[i] = a[i], a[k]
        a[i] = [x / a[i][i] for x in a[i]]
        for j in range(4):
            if j != i:
                a[j] = [x - a[j][i] * y for x, y in zip(a[j], a[i])]
    return [r[4:] for r in a]


def camera(pos, angles, w, h, near=4.0, far=32768.0):
    f = C.create_string_buffer(0x420)

    def put(off, *v):
        struct.pack_into("<" + "f" * len(v), f, off, *v)

    def mat(off, m):
        put(off, *sum(m, []))

    ratio = w / h
    tx = 4.0 / 3
    ty = tx / ratio
    fov = math.degrees(2 * math.atan(tx))
    put(0, *pos, *angles, 0, fov, ratio, near, far, w, h)
    put(0x170, -1, -1, 1, 1)
    struct.pack_into("<H", f, 0x180, 0x100)
    p, y = map(radians, angles)
    forward = [cos(p) * cos(y), cos(p) * sin(y), -sin(p)]
    left = [-sin(y), cos(y), 0.0]
    up = [sin(p) * cos(y), sin(p) * sin(y), cos(p)]
    mat(0x184, [forward, left, up])
    mat(0x1A8, [list(r) for r in zip(forward, left, up, pos)])
    view = [[*v, -dot(v, pos)] for v in ([-x for x in left], up, [-x for x in forward])]
    mat(0x1D8, view)
    view.append([0.0, 0.0, 0.0, 1.0])
    projection = [
        [1 / tx, 0.0, 0.0, 0.0],
        [0.0, 1 / ty, 0.0, 0.0],
        [0.0, 0.0, far / (near - far), far * near / (near - far)],
        [0.0, 0.0, -1.0, 0.0],
    ]
    world = product(projection, view)
    invproj = [projection[0], projection[1], [0.0, 0.0, 0.0, near], projection[3]]
    for off, m in (
        (0x208, projection),
        (0x288, world),
        (0x308, invproj),
        (0x388, product(invproj, view)),
    ):
        mat(off, m)
        mat(off + 64, inverse(m))
    put(0x408, 1.0, tx, 1 / tx, 0.0, 0.0)
    planes = []
    for i, sign in ((0, -1), (0, 1), (1, -1), (1, 1), (2, 1), (2, -1)):
        a, b, c, d = [v + sign * t for v, t in zip(world[3], world[i])]
        length = math.sqrt(a * a + b * b + c * c)
        planes.append([a / length, b / length, c / length, -d / length])
    planes.extend([[0.0] * 4, [0.0] * 4])
    for start in (0, 4):
        off = 0x30 + start * 40
        for axis, values in enumerate(zip(*planes[start : start + 4])):
            put(off + 16 * axis, *values)
            if axis < 3:
                struct.pack_into("<4i", f, off + 64 + 16 * axis, *[-int(x < 0) for x in values])
                put(off + 112 + 16 * axis, *map(abs, values))
    clip = [dot(row, [*pos, 1]) for row in world]
    if max(map(abs, [clip[0], clip[1], clip[3]])) >= 0.00001:
        raise ValueError("Camera center does not project onto its optical axis")
    for off in (0x30, 0x30 + 160):
        put(off + 48, *[-1000000.0] * 4)
    return f


class Viewport(C.Structure):
    _fields_ = [
        ("count", C.c_int),
        ("x", C.c_int),
        ("y", C.c_int),
        ("width", C.c_int),
        ("height", C.c_int),
        ("minimum", C.c_float),
        ("maximum", C.c_float),
    ]


# The winter controller looks straight down from one unit above Midtown.
SNOW_SIZE = 2048
SNOW_WIDTH = 21504.0
SNOW_BOTTOM = -500.0
SNOW_TOP = 14440.0


def snow_camera():
    near = 1.0
    z = SNOW_TOP + near
    span = SNOW_TOP - SNOW_BOTTOM
    view = camera([0.0, 0.0, z], [90.0, 90.0], SNOW_SIZE, SNOW_SIZE, near, span + near)
    struct.pack_into("<f", view, 0x18, -1.0)
    struct.pack_into("<2f", view, 0x28, SNOW_WIDTH, SNOW_WIDTH)
    struct.pack_into("<H", view, 0x180, 0)
    world = [[1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, -z], [0, 0, 0, 1]]
    k = 2 / SNOW_WIDTH
    standard = [[k, 0, 0, 0], [0, k, 0, 0], [0, 0, -1 / span, -near / span], world[3]]
    reverse = [standard[0], standard[1], [0, 0, 1 / span, (span + near) / span], world[3]]
    struct.pack_into("<12f", view, 0x1D8, *sum(world[:3], []))
    for offset, matrix in (
        (0x208, standard),
        (0x288, product(standard, world)),
        (0x308, reverse),
        (0x388, product(reverse, world)),
    ):
        struct.pack_into("<16f", view, offset, *sum(matrix, []))
        struct.pack_into("<16f", view, offset + 64, *sum(inverse(matrix), []))
    struct.pack_into("<5f", view, 0x408, 1, k, k, 0, 0)
    return view
