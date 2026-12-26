"""Find bright patches that track an actor's presence without changing depth."""

from collections import defaultdict

CONTRAST = 12


def _owner(frames, channel):
    included = min(frames[0][channel], frames[-1][channel])
    omitted = max(frames[1][channel], frames[-2][channel])
    owner = 0
    for bit, i in enumerate(range(2, len(frames) - 2, 2)):
        left, right = frames[i][channel], frames[i + 1][channel]
        if left < right:
            owner |= 1 << bit
        included = min(included, max(left, right))
        omitted = max(omitted, min(left, right))
        if included - omitted < CONTRAST:
            return 0
    return owner


def _components(points):
    while points:
        x, y = points.pop()
        stack = [(x, y)]
        left = right = x
        top = bottom = y
        area = 0
        while stack:
            x, y = stack.pop()
            area += 1
            left, right = min(left, x), max(right, x)
            top, bottom = min(top, y), max(bottom, y)
            for p in ((x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)):
                if p in points:
                    points.remove(p)
                    stack.append(p)
        yield area, [left, top, right + 1, bottom + 1]


def color_patches(width, frames, depth_delta, entities):
    size = len(depth_delta)
    if (
        width < 320
        or width % 320
        or not size
        or size % (4 * width)
        or not entities
        or len(frames) != 4 + 2 * len(entities).bit_length()
        or any(len(frame) != size for frame in frames)
    ):
        raise ValueError("Incomplete color measurement")
    height = size // (4 * width)
    scale = width // 320
    depth = memoryview(depth_delta).cast("I")
    full, hidden = frames[:2]
    points = defaultdict(set)
    for i, delta in enumerate(depth):
        if delta & 0xFFFFFF:
            continue
        j = i * 4
        if (
            full[j] - hidden[j] < CONTRAST
            and full[j + 1] - hidden[j + 1] < CONTRAST
            and full[j + 2] - hidden[j + 2] < CONTRAST
        ):
            continue
        channel = max(range(j, j + 3), key=lambda k: full[k] - hidden[k])
        owner = _owner(frames, channel)
        if not 1 <= owner <= len(entities):
            continue
        y, x = divmod(i, width)
        if any(
            depth[row * width + col] & 0xFFFFFF
            for row in range(max(0, y - scale + 1), min(height, y + scale))
            for col in range(max(0, x - scale + 1), min(width, x + scale))
        ):
            continue
        points[entities[owner - 1]].add((x, y))

    patches = []
    for entity, pixels in sorted(points.items()):
        total = 0
        left, top, right, bottom = width, height, 0, 0
        for area, (x0, y0, x1, y1) in _components(pixels):
            if area < scale**2:
                continue
            total += area
            left, top = min(left, x0), min(top, y0)
            right, bottom = max(right, x1), max(bottom, y1)
        if total:
            patches.append(
                {"entity": entity, "pixels": total, "bbox": [left, top, right, bottom]}
            )
    return patches
