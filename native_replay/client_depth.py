import ctypes as C
import struct

from engine_host import I, P, require

from client_start import B, integer, invoke, ptr

D24S8 = 42


def binding_at(scene, width, height):
    require(
        integer(scene + 0x2B88) == C.windll.kernel32.GetCurrentThreadId(),
        "Depth read without the scene lock",
    )
    n = integer(scene + 0xB48)
    base = ptr(scene + 0xB50)
    require(0 < n <= 256 and base, "No active scratch targets")
    matches = []
    for i in range(n):
        p = base + i * 0x48
        if (
            struct.unpack("<III", C.string_at(p + 0x18, 12)) == (D24S8, 0, 13)
            and struct.unpack("<iiii", C.string_at(p + 0x28, 16))
            == (width, height, 3, 4)
            and integer(p + 0x40) == 0x42A7ED89
        ):
            matches.append(ptr(p + 0x38))
    require(
        len(matches) == 1 and matches[0],
        "Expected one full-size scene depth attachment",
    )
    return matches[0]


def surface_at(dx, binding, width, height):
    manager = ptr(dx + 0x4993D8)
    obj = ptr(binding)
    require(obj and manager and integer(binding + 0x20) > 0, "Unbound scene depth")
    key = integer(obj + 8)
    group, slot = divmod(key, 256)
    require(0 <= group < integer(manager + 0x598) <= 128, "Unknown depth handle")
    page = ptr(manager + 0x198 + group * 8)
    require(
        page
        and ptr(page + slot * 8) == obj
        and ptr(page + 0x10E00 + slot * 8) == binding
        and integer(page + 0x10A00 + slot * 4) == integer(dx + 0x494DD8),
        "Expired or changed depth handle",
    )
    spec = struct.unpack("<HHHHIII", C.string_at(page + 0x800 + slot * 0x78, 20))
    require(
        spec == (width, height, 1, 1, 0, D24S8, 13),
        "Depth surface description mismatch",
    )
    texture = ptr(page + 0xF800 + slot * 8)
    require(texture and ptr(texture), "Absent D3D texture")
    return texture


def read_depth(rt):
    gpu = rt.host.interfaces["RenderDevice003"]
    dx = rt.modules["rendersystemdx11"]._handle
    scene = rt.host.interfaces["SceneSystem_002"]
    width, height = rt.surface.width, rt.surface.height
    chain = rt.surface.chain
    require(
        ptr(ptr(gpu) + 74 * 8) == dx + 0x3FA20
        and chain
        and chain <= integer(gpu + 0x6D0)
        and width in (640, 1280)
        and height * 16 == width * 9,
        "Invalid depth readback context",
    )
    binding = binding_at(scene, width, height)
    texture = surface_at(dx, binding, width, height)
    swap = ptr(ptr(gpu + 0x6D8) + (chain - 1) * 16)
    require(
        ptr(swap) == dx + 0x3F5FA8
        and ptr(swap + 8) == rt.surface.window
        and ptr(swap + 0x10) == rt.surface.hwnd,
        "Unexpected swap chain",
    )
    color = ptr(swap + 0x188)
    require(
        color
        and ptr(color)
        and all(ptr(ptr(texture) + i * 8) == ptr(ptr(color) + i * 8) for i in (7, 10)),
        "Texture interface mismatch",
    )
    kind = I()
    invoke(texture, 7, None, (P, C.addressof(kind)))
    require(kind.value == 3, "Expected a 2D texture")
    desc = (I * 16)()
    invoke(texture, 10, None, (P, C.addressof(desc)))
    require(
        tuple(desc[:11]) == (width, height, 1, 1, 44, 1, 0, 0, 72, 0, 0),
        "Unexpected depth texture",
    )
    rect = (I * 4)(0, 0, width, height)
    pitch = width * 4
    buf = (C.c_ubyte * (pitch * height + 32))()
    C.memset(C.addressof(buf), 0xD3, C.sizeof(buf))
    ok = invoke(
        gpu,
        74,
        B,
        (P, binding),
        (P, C.addressof(rect)),
        (I, 0),
        (I, 0),
        (P, C.addressof(rect)),
        (P, C.addressof(buf)),
        (I, D24S8),
        (I, pitch),
    )
    require(
        ok
        and bytes(buf[-32:]) == b"\xd3" * 32
        and binding_at(scene, width, height) == binding
        and surface_at(dx, binding, width, height) == texture,
        "Depth readback failed",
    )
    raw = C.string_at(buf, pitch * height)
    require(raw != b"\xd3" * len(raw) and any(raw[::4]), "Empty depth read")
    return raw
