"""Suggest free cameras near recorded player paths. Visibility still needs capture."""

import math
from itertools import combinations
from typing import NamedTuple

from client_demo import WARMUP
from client_plan import Shot, natural
from practice_plan import BEGIN, RATE, Practice, pair_camera


class _View(NamedTuple):
    tick: int
    players: tuple[int, int]
    heroes: tuple[int, int]
    pose: list[float]
    score: float


def _camera(a, b, trail):
    middle = [(x + y) / 2 for x, y in zip(a, b)]
    best = -1
    pose = pair_camera(a, b)
    for x, y, z in trail:
        dx, dy = middle[0] - x, middle[1] - y
        depth = math.hypot(dx, dy)
        if not 170 <= depth <= 500 or abs(z - middle[2]) > 48:
            continue
        yaw = math.atan2(dy, dx)
        left, right = sorted(
            math.remainder(math.atan2(p[1] - y, p[0] - x) - yaw, math.tau)
            for p in (a, b)
        )
        if left < -0.75 or right > 0.75 or right - left < 0.48:
            continue
        score = 1 - abs(depth - 265) / 500 - abs(right - left - 1) / 2
        if score > best:
            best = score
            pitch = math.atan2(z + 132 - middle[2] - 44, depth)
            pose = [x, y, z + 132, math.degrees(pitch), math.degrees(yaw)]
    return pose, best


def _candidates(practice):
    for tick in range(BEGIN + WARMUP, practice.last, RATE // 4):
        t = tick - WARMUP
        early = {p["entity"]: p for p in practice.sample(t)["players"]}
        trails = {i: [] for i in early}
        for back in (RATE // 2, RATE, 3 * RATE // 2):
            if t - back >= BEGIN:
                for p in practice.sample(t - back)["players"]:
                    prior = early.get(p["entity"])
                    if (
                        prior
                        and p["alive"]
                        and p["model_loaded"]
                        and p["serial"] == prior["serial"]
                        and p["hero_id"] == prior["hero_id"]
                        and p["team"] == prior["team"]
                    ):
                        trails[p["entity"]].append(p["origin"])
        ready = sorted(i for i, p in early.items() if p["alive"] and p["model_loaded"])
        for i, j in combinations(ready, 2):
            a, b = early[i], early[j]
            u, v = a["origin"], b["origin"]
            gap = math.dist(u[:2], v[:2])
            if not 110 <= gap <= 600 or abs(u[2] - v[2]) > 75:
                continue
            pose, score = _camera(u, v, trails[i] + trails[j])
            score += 1.5 * (a["team"] != b["team"]) - abs(gap - 310) / 400
            yield _View(tick, (i, j), (a["hero_id"], b["hero_id"]), pose, score)


def select_views(practice: Practice, limit: int) -> list[Shot]:
    if not natural(limit):
        raise ValueError("Expected a nonnegative view limit")
    if not limit:
        return []
    pool = list(_candidates(practice))
    shots, seen, seconds = [], set(), set()
    offsets = ((0, 0), (10, -6), (-10, 6))

    def priority(view):
        fresh = sum(h not in seen for h in view.heroes)
        return view.score + 2 * fresh + 2 * (view.tick // RATE not in seconds)

    while pool and len(shots) < limit:
        pool.sort(key=priority)
        while pool:
            view = pool.pop()
            x, y, z, pitch, yaw = view.pose
            tilt, pan = offsets[len(shots) % len(offsets)]
            pose = [x, y, z, pitch + tilt, yaw + pan]
            try:
                shot = practice.request(view.tick, view.players, pose)
            except ValueError:
                continue
            shots.append(shot)
            seen.update(view.heroes)
            seconds.add(view.tick // RATE)
            pool = [v for v in pool if v.tick != view.tick]
            break
    return shots


def ranked_views(
    practice: Practice, rank: int, side: str, tilt: float
) -> dict[str, Shot]:
    if not 1 <= rank < practice.last:
        raise ValueError("Invalid one-based camera rank")
    ranked = select_views(practice, rank)
    if len(ranked) != rank:
        raise ValueError(f"Only {len(ranked)} suggested views")
    shot = ranked[-1]
    pair = (shot.hero.entity, shot.unit.entity)
    x, y, z, pitch, yaw, _ = shot.pose
    front = (
        shot
        if not tilt
        else practice.request(shot.tick, pair, [x, y, z, pitch + tilt, yaw])
    )
    if side == "suggested":
        return {".": front}
    players = practice.sample(shot.tick - WARMUP)["players"]
    a, b = [p["origin"] for p in players if p["entity"] in pair]
    reverse = practice.request(
        shot.tick,
        pair,
        [
            a[0] + b[0] - x,
            a[1] + b[1] - y,
            z,
            pitch + tilt,
            math.remainder(yaw + 180, 360),
        ],
    )
    if side == "reverse":
        return {".": reverse}
    if side != "both":
        raise ValueError("Unknown camera side")
    return {"view-000": front, "view-001": reverse}
