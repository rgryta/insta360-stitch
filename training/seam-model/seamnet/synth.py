"""The synthetic generator: a pair of strips with a known flow.

A scene is made at the size of the belt render (180 x 3240): a background with a smooth, small disparity, and near
objects in front of it. Lens 0 sees the scene as it is. Lens 1 sees each surface moved across the seam by its
disparity, and a nearer surface covers a farther one. Then each view gets the differences of a lens (gain, gamma,
blur, noise, codec blocks) and the area reduction of the library to the network input.

python -m seamnet.synth --sheet sheet.png [--data /root/seam/data/real]   # a page of examples
"""

import argparse
import json
from dataclasses import dataclass, fields
from pathlib import Path

import cv2
import numpy as np

from .contract import IN_H, IN_W, OUT_H, OUT_W, RENDER_H, RENDER_W

# Render pixels for each output cell, across and along the seam.
PX_U = RENDER_W / OUT_W
PX_V = RENDER_H / OUT_H
# The library uses a mask value above this as "the lens sees it".
SEEN = 192


@dataclass(frozen=True)
class SynthRanges:
    gain: tuple[float, float] = (0.85, 1.18)  # of lens 1 against lens 0
    gamma: tuple[float, float] = (0.9, 1.1)
    blur_sigma: tuple[float, float] = (0.0, 1.5)  # render pixels
    noise_sigma: tuple[float, float] = (0.0, 3.0)  # grey levels at the render size
    near_objects: tuple[int, int] = (0, 5)
    thin_share: float = 0.4
    max_near_cells: float = 12.0  # the valid range of the library for flow_f
    jpeg: float = 0.3  # the probability that a view gets the blocks of a codec
    # The change of the gain ratio lens 1 / lens 0 from the lens 0 side of the belt to the lens 1 side: each lens is
    # darker toward the other lens. (1, 1): no change.
    vignette: tuple[float, float] = (1.0, 1.0)
    # The blur (render pixels) of each lens at the side of the other lens; 0 at its own side.
    blur_ramp: tuple[float, float] = (0.0, 0.0)
    # The probability that a near object is one shade with a linear shading (a pole, a stick), not a texture.
    plain_share: float = 0.0
    bar_width: int = 13  # render pixels: the widest thin bar (exclusive)
    # The probability that a pair has the lens guard: each lens is dark at the side of the other lens.
    guard_share: float = 0.0
    # The largest |log| of the width ratio lens 1 / lens 0 of a near object, at 5 cells and nearer: a very near round
    # object shows another side, and another width, to each lens. 0: each object moves as one rigid piece.
    stretch: float = 0.0

    @staticmethod
    def from_lens_stats(stats: dict) -> "SynthRanges":
        """The ranges that cover the lens differences of the real dumps (`lens_stats.json`), with a margin."""
        gain, sharp = stats["gain"], stats["sharpness"]
        noise = max(stats["noise_0"]["p95"], stats["noise_1"]["p95"])
        least = min(sharp["p5"], 1.0 / sharp["p95"], 1.0)
        blur = 1.0 + 1.5 * (1.0 - least)
        ramps = {}
        if stats.get("gain_ramp"):  # older statistics have no ramps
            ramps["vignette"] = (1.0, max(1.0, stats["gain_ramp"]["p95"]))
        if stats.get("sharpness_ramp") and stats["sharpness_ramp"]["p95"] > 1.1:
            ramps["blur_ramp"] = (0.0, blur)
        return SynthRanges(
            gain=(min(0.9, gain["p5"] - 0.05), max(1.1, gain["p95"] + 0.05)),
            blur_sigma=(0.0, blur),
            noise_sigma=(0.0, max(1.0, 1.5 * noise)),
            **ramps,
        )


@dataclass(frozen=True)
class Pair:
    input_0: np.ndarray  # uint8 [544, 64]
    input_1: np.ndarray
    mask_0: np.ndarray  # uint8 [544, 64], 0 to 255
    mask_1: np.ndarray
    flow_f: np.ndarray  # float32 [2, 136, 16], cells
    flow_b: np.ndarray
    seen_f: np.ndarray  # bool [136, 16]: the other lens sees this cell
    seen_b: np.ndarray
    kind: np.ndarray  # uint8 [136, 16]: 0 background, 1 near object, 2 thin object


def _smooth(rng: np.random.Generator, rows: int, cols: int) -> np.ndarray:
    """A smooth random field of -1 to 1 at the render size."""
    nodes = rng.uniform(-1.0, 1.0, (rows, cols)).astype(np.float32)
    return np.clip(cv2.resize(nodes, (RENDER_W, RENDER_H), interpolation=cv2.INTER_CUBIC), -1.0, 1.0)


def procedural_texture(seed: int) -> np.ndarray:
    """A texture with detail at each scale and some straight edges. uint8 [3240, 180]."""
    rng = np.random.default_rng(seed)
    image = np.zeros((RENDER_H, RENDER_W), np.float32)
    for sigma, weight in ((1.0, 0.5), (3.0, 0.7), (9.0, 1.0), (30.0, 1.0)):
        noise = cv2.GaussianBlur(rng.standard_normal((RENDER_H, RENDER_W), dtype=np.float32), (0, 0), sigma)
        image += weight * noise / noise.std()
    for _ in range(int(rng.integers(10, 40))):
        x, y = int(rng.integers(0, RENDER_W)), int(rng.integers(0, RENDER_H))
        w, h = int(rng.integers(5, 120)), int(rng.integers(20, 600))
        image[y : y + h, x : x + w] += float(rng.uniform(-1.5, 1.5))
    image = (image - image.mean()) / image.std()
    return np.clip(128.0 + 45.0 * image, 0, 255).astype(np.uint8)


def base_from_dump(dump, rng: np.random.Generator, skip_dark: bool = False) -> np.ndarray:
    """A base image from a real dump: the part of one belt that its lens sees, made as wide as a belt.
    With `skip_dark`, also without the dark columns of the guard band. uint8 [3240, 180]."""
    lens = int(rng.integers(0, 2))
    belt = np.asarray(dump.belts[int(rng.integers(0, len(dump.belts))), lens])
    columns = np.flatnonzero((dump.belt_masks[lens] == 255).mean(0) > 0.5)
    if skip_dark:  # the guard band is dark in the frame of its lens, not in the scene: it must not move with it
        light = belt.astype(np.float32).mean(0).reshape(-1, 3).mean(1)
        columns = columns[light[columns] >= 0.5 * light[columns].max()]
    first, last = 3 * int(columns[0]), 3 * int(columns[-1]) + 3
    base = cv2.resize(belt[:, first:last], (RENDER_W, RENDER_H), interpolation=cv2.INTER_LINEAR)
    if rng.random() < 0.5:
        base = base[:, ::-1]
    return np.ascontiguousarray(np.roll(base, int(rng.integers(0, RENDER_H)), 0))


def _translate(image: np.ndarray, u: float, v: float, border: int) -> np.ndarray:
    """The image moved by (u, v): the result at (x, y) is the image at (x - u, y - v)."""
    matrix = np.float32([[1, 0, u], [0, 1, v]])
    return cv2.warpAffine(image, matrix, (RENDER_W, RENDER_H), flags=cv2.INTER_LINEAR, borderMode=border)


def _object(rng: np.random.Generator, thin: bool, widest: int = 13) -> tuple[np.ndarray, np.ndarray]:
    """The coverage (0 to 1) of one object at the render size, and of its thin parts. `widest`: the widest bar
    (render pixels, exclusive)."""
    shape = np.zeros((RENDER_H, RENDER_W), np.float32)
    thin_part = np.zeros_like(shape)
    cx, cy = float(rng.uniform(-20, RENDER_W + 20)), float(rng.uniform(0, RENDER_H))

    def bar(x: float, y: float, length: float) -> None:
        angle = np.deg2rad(rng.uniform(-40, 40) + (90 if rng.random() < 0.25 else 0))
        end = (int(x + length * np.sin(angle)), int(y + length * np.cos(angle)))
        cv2.line(thin_part, (int(x), int(y)), end, 1.0, int(rng.integers(3, widest)), cv2.LINE_AA)

    if thin:
        bar(cx, cy, float(rng.uniform(150, 1500)))
    else:
        for _ in range(int(rng.integers(1, 4))):
            centre = (int(cx + rng.uniform(-25, 25)), int(cy + rng.uniform(-120, 120)))
            axes = (int(rng.uniform(10, 70)), int(rng.uniform(40, 500)))
            cv2.ellipse(shape, centre, axes, float(rng.uniform(-25, 25)), 0, 360, 1.0, -1, cv2.LINE_AA)
        if rng.random() < 0.25:  # as a hand: thin parts on a larger part
            for _ in range(int(rng.integers(2, 5))):
                bar(cx + rng.uniform(-20, 20), cy + rng.uniform(-60, 60), float(rng.uniform(80, 300)))
    return np.maximum(shape, thin_part), thin_part


def _guard_band(view: np.ndarray, rng: np.random.Generator, away: np.ndarray) -> np.ndarray:
    """The lens guard: the lens is dark at the side of the other lens, with a smooth change and more blur where it
    is dark. The guard clips have 17-39% of the light in the outer 30 render columns."""
    dark, soft = float(rng.uniform(0.12, 0.22)), float(rng.uniform(0.08, 0.18))
    floor, sigma = float(rng.uniform(0.1, 0.4)), float(rng.uniform(0.5, 3.0))
    t = np.clip((away - (1.0 - dark - soft)) / soft, 0.0, 1.0)
    t = t * t * (3.0 - 2.0 * t)
    view = view * (1.0 - t) + cv2.GaussianBlur(view, (0, 0), sigma) * t
    return view * (1.0 - (1.0 - floor) * t)


def _lens(view: np.ndarray, rng: np.random.Generator, ranges: SynthRanges, gain: float, lens: int,
          vignette: float, guard: bool = False) -> np.ndarray:
    """One view after the differences of its lens, at the size of the network input. `vignette` is the change of
    the gain ratio lens 1 / lens 0 across the belt; each lens takes half of it."""
    # 0 at the side of this lens, 1 at the side of the other lens. Column 0 is on the lens 0 side.
    away = np.linspace(0.0, 1.0, view.shape[1], dtype=np.float32)
    if lens == 1:
        away = away[::-1]
    view = view * gain
    if vignette != 1.0:
        view = view * vignette ** (-away / 2)
    if guard:
        view = _guard_band(view, rng, away)
    gamma = float(rng.uniform(*ranges.gamma))
    if gamma != 1.0:
        view = 255.0 * np.power(np.clip(view, 0, 255) / 255.0, gamma)
    sigma = float(rng.uniform(*ranges.blur_sigma))
    if sigma > 0.05:
        view = cv2.GaussianBlur(view, (0, 0), sigma)
    if ranges.blur_ramp != (0.0, 0.0):
        ramp = float(rng.uniform(*ranges.blur_ramp))
        if ramp > 0.05:
            view = view * (1 - away) + cv2.GaussianBlur(view, (0, 0), ramp) * away
    noise = float(rng.uniform(*ranges.noise_sigma))
    if noise > 0:
        view = view + noise * rng.standard_normal(view.shape, dtype=np.float32)
    view = np.clip(view, 0, 255)
    if rng.random() < ranges.jpeg:
        quality = int(rng.integers(35, 90))
        _, data = cv2.imencode(".jpg", view.round().astype(np.uint8), [cv2.IMWRITE_JPEG_QUALITY, quality])
        view = cv2.imdecode(data, cv2.IMREAD_GRAYSCALE).astype(np.float32)
    small = cv2.resize(view, (IN_W, IN_H), interpolation=cv2.INTER_AREA)
    return np.clip(small.round(), 0, 255).astype(np.uint8)


def make_pair(base_belt: np.ndarray, masks: np.ndarray, ranges: SynthRanges, seed: int) -> Pair:
    """base_belt uint8 [3240, 180] (one lens of a real dump, or a procedural texture); masks uint8 [2, 544, 64],
    the masks of the two lenses."""
    rng = np.random.default_rng(seed)
    base = base_belt.astype(np.float32)
    xs, ys = np.meshgrid(np.arange(RENDER_W, dtype=np.float32), np.arange(RENDER_H, dtype=np.float32))

    # The background. Its flow_b (from lens 1 to lens 0) is smooth: u of -0.4 to 0.9 cells, v of -0.2 to 0.2.
    level = float(rng.uniform(-0.2, 0.6))
    back_u = PX_U * np.clip(level + 0.25 * _smooth(rng, 9, 3), -0.4, 0.9)
    back_v = PX_V * 0.2 * _smooth(rng, 9, 3)
    reflect = cv2.BORDER_REFLECT_101
    view_0 = base.copy()
    view_1 = cv2.remap(base, xs + back_u, ys + back_v, cv2.INTER_LINEAR, borderMode=reflect)
    flow_b = np.stack([back_u, back_v])
    # flow_f at a pixel of lens 0 is minus flow_b at its target in lens 1: a fixed point.
    flow_f = -flow_b
    for _ in range(3):
        at = (xs + flow_f[0], ys + flow_f[1])
        flow_f = -np.stack([cv2.remap(f, *at, cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE) for f in flow_b])

    # The near objects, the farthest first. Layer 0 is the background.
    layer_0 = np.zeros((RENDER_H, RENDER_W), np.int16)
    layer_1 = np.zeros_like(layer_0)
    thin_0 = np.zeros((RENDER_H, RENDER_W), np.float32)
    count = int(rng.integers(ranges.near_objects[0], ranges.near_objects[1] + 1))
    near = np.sort(np.exp(rng.uniform(np.log(1.2), np.log(ranges.max_near_cells), count)))
    for index, cells in enumerate(near, start=1):
        u, v = -PX_U * float(cells), PX_V * float(rng.uniform(-0.25, 0.25))
        alpha, thin = _object(rng, bool(rng.random() < ranges.thin_share), ranges.bar_width)
        # The surface of the object: another part of the base with its own brightness, sometimes without detail.
        texture = np.roll(base[:, ::-1], int(rng.integers(0, RENDER_H)), 0)
        if rng.random() < 0.3:
            texture = cv2.GaussianBlur(texture, (0, 0), float(rng.uniform(4, 12)))
        texture = np.clip(128.0 + rng.uniform(0.3, 1.0) * (texture - 128.0) + rng.uniform(-50, 50), 0, 255)
        if ranges.plain_share > 0 and rng.random() < ranges.plain_share:  # no draw at the default: same stream
            texture = np.clip(rng.uniform(30, 225) + rng.uniform(-30, 30) * (xs / RENDER_W - 0.5), 0, 255)
        alpha = cv2.GaussianBlur(alpha, (0, 0), 0.7)
        view_0 = view_0 * (1 - alpha) + texture * alpha
        solid = alpha > 0.5
        layer_0[solid] = index
        thin_0 = np.where(solid, thin, thin_0)
        if ranges.stretch > 0 and solid.any():  # no draw at the default: same stream
            # Lens 1 sees the object k times as wide, about the centre c of its columns: x1 = c + u + k (x0 - c).
            k = float(np.exp(rng.uniform(-1.0, 1.0) * ranges.stretch * min(1.0, float(cells) / 5.0)))
            columns = np.flatnonzero(solid.any(0))
            c, half = (columns[0] + columns[-1]) / 2.0, (columns[-1] - columns[0]) / 2.0
            u = -min(-u, PX_U * ranges.max_near_cells - abs(k - 1.0) * half)  # the edges stay in the valid range
            place = np.float32([[k, 0, c + u - k * c], [0, 1, v]])
            alpha_1 = cv2.warpAffine(alpha, place, (RENDER_W, RENDER_H), flags=cv2.INTER_LINEAR, borderMode=cv2.BORDER_CONSTANT)
            moved = cv2.warpAffine(texture, place, (RENDER_W, RENDER_H), flags=cv2.INTER_LINEAR, borderMode=reflect)
            flow_f[0][solid], flow_f[1][solid] = u + (k - 1.0) * (xs[solid] - c), v
            solid_1 = alpha_1 > 0.5
            flow_b[0][solid_1] = (xs[solid_1] - c - u) / k + c - xs[solid_1]
            flow_b[1][solid_1] = -v
        else:
            flow_f[0][solid], flow_f[1][solid] = u, v
            alpha_1 = _translate(alpha, u, v, cv2.BORDER_CONSTANT)
            moved = _translate(texture, u, v, reflect)
            solid_1 = alpha_1 > 0.5
            flow_b[0][solid_1], flow_b[1][solid_1] = -u, -v
        view_1 = view_1 * (1 - alpha_1) + moved * alpha_1
        layer_1[solid_1] = index

    # A pixel is seen when its target is in the other strip, on the same surface, and inside the mask of the
    # other lens.
    lens_masks = [cv2.resize(m, (RENDER_W, RENDER_H), interpolation=cv2.INTER_NEAREST) > SEEN for m in masks]

    def seen(flow: np.ndarray, own: np.ndarray, other: np.ndarray, other_mask: np.ndarray) -> np.ndarray:
        x, y = xs + flow[0], ys + flow[1]
        inside = (x >= 0) & (x <= RENDER_W - 1) & (y >= 0) & (y <= RENDER_H - 1)
        xi = np.clip(np.rint(x), 0, RENDER_W - 1).astype(np.intp)
        yi = np.clip(np.rint(y), 0, RENDER_H - 1).astype(np.intp)
        return inside & (other[yi, xi] == own) & other_mask[yi, xi]

    seen_f = seen(flow_f, layer_0, layer_1, lens_masks[1])
    seen_b = seen(flow_b, layer_1, layer_0, lens_masks[0])

    # The labels: the mean of each output cell, in cells.
    def cells(plane: np.ndarray) -> np.ndarray:
        return cv2.resize(plane.astype(np.float32), (OUT_W, OUT_H), interpolation=cv2.INTER_AREA)

    scale = np.float32([PX_U, PX_V])[:, None, None]
    kind = np.where(cells(thin_0 > 0.5) > 0.15, 2, np.where(cells(layer_0 > 0) > 0.5, 1, 0)).astype(np.uint8)

    # The differences of the lenses come last: they do not change the geometry.
    gain = float(rng.uniform(*ranges.gain))
    # Without the ramps, a pair takes the same random numbers as before them: stored sets stay valid.
    vignette = float(rng.uniform(*ranges.vignette)) if ranges.vignette != (1.0, 1.0) else 1.0
    guard = ranges.guard_share > 0 and rng.random() < ranges.guard_share  # no draw at the default: same stream
    return Pair(
        input_0=_lens(view_0, rng, ranges, 1.0 if rng.random() < 0.5 else 1.0 / np.sqrt(gain), 0, vignette, guard),
        input_1=_lens(view_1, rng, ranges, gain, 1, vignette, guard),
        mask_0=masks[0],
        mask_1=masks[1],
        flow_f=np.stack([cells(f) for f in flow_f]) / scale,
        flow_b=np.stack([cells(f) for f in flow_b]) / scale,
        seen_f=cells(seen_f) > 0.5,
        seen_b=cells(seen_b) > 0.5,
        kind=kind,
    )


def sample_pair(seed: int, dumps: list, ranges: SynthRanges) -> Pair:
    """The pair of a seed. The base is a belt of one of the dumps (7 of 10 pairs, if a dump has belts) or a
    procedural texture. The masks are those of one of the dumps, or masks without a margin (3 of 20 pairs, and
    when there is no dump)."""
    # One stream of random numbers for each part. With one stream for all, the first number decides the type of
    # the base and the level of the background flow at the same time.
    choice, texture, scene = (int(state) for state in np.random.SeedSequence(seed).generate_state(3))
    rng = np.random.default_rng(choice)
    with_belts = [d for d in dumps if d.belts is not None and len(d.belts)]
    real = bool(with_belts) and rng.random() < 0.7
    dump = with_belts[int(rng.integers(len(with_belts)))] if real else None
    base = base_from_dump(dump, rng, ranges.guard_share > 0) if real else procedural_texture(texture)
    full = not dumps or rng.random() < 0.15
    masks = np.full((2, IN_H, IN_W), 255, np.uint8) if full else dumps[int(rng.integers(len(dumps)))].masks
    return make_pair(base, masks, ranges, scene)


def save_pairs(path: Path, pairs: list[Pair], part: str = "") -> None:
    """The pairs as one .npz file: a validation set that each run reads again. `part`: the part of the split
    that gave the base images."""
    arrays = {f.name: np.stack([getattr(p, f.name) for p in pairs]) for f in fields(Pair)}
    np.savez_compressed(path, part=np.array(part), **arrays)


def load_pairs(path: Path, part: str | None = None) -> list[Pair]:
    """The pairs of a file of `save_pairs`. With `part`: an error if the file was made from another part."""
    with np.load(path) as data:
        stored = str(data["part"]) if "part" in data else ""
        if part is not None and stored != part:
            raise ValueError(f"{path}: the pairs are of the part {stored!r}, not of the part {part!r}")
        return [Pair(*row) for row in zip(*(data[f.name] for f in fields(Pair)))]


def _flow_colour(u: np.ndarray, seen: np.ndarray, limit: float = 12.0) -> np.ndarray:
    """The u of a flow (cells) as colours at the size of the network input: blue is negative, red is positive,
    grey is 0. Cells that the other lens does not see are darker."""
    value = np.clip(u / limit, -1.0, 1.0)
    colour = np.full((*u.shape, 3), 128.0, np.float32)
    colour[..., 2] += 127.0 * np.sign(value) * np.sqrt(np.abs(value))  # red (BGR)
    colour[..., 0] -= 127.0 * np.sign(value) * np.sqrt(np.abs(value))
    colour[~seen] *= 0.45
    return cv2.resize(colour, (IN_W, IN_H), interpolation=cv2.INTER_NEAREST).astype(np.uint8)


def _panel(strips: list[np.ndarray], label: str) -> np.ndarray:
    """Strips side by side at two times their width (a strip row is two times the angle of a strip column)."""
    wide = [cv2.resize(s if s.ndim == 3 else cv2.cvtColor(s, cv2.COLOR_GRAY2BGR), (2 * IN_W, IN_H)) for s in strips]
    panel = np.concatenate(wide, 1)
    title = np.zeros((18, panel.shape[1], 3), np.uint8)
    cv2.putText(title, label, (2, 13), cv2.FONT_HERSHEY_SIMPLEX, 0.4, (255, 255, 255), 1, cv2.LINE_AA)
    return np.concatenate([title, panel], 0)


def sheet(path: Path, dumps: list, ranges: SynthRanges) -> None:
    """A page for a person: 12 synthetic pairs (lens 0, lens 1 with its mask edge, flow_f u, flow_b u) and 4 real
    pairs (lens 0, lens 1)."""
    rng = np.random.default_rng(0)
    full = np.full((2, IN_H, IN_W), 255, np.uint8)
    open_masks = [d.masks for d in dumps if not d.guard] or [full]
    guard_masks = [d.masks for d in dumps if d.guard] or [full]
    with_belts = [d for d in dumps if d.belts is not None and len(d.belts)]

    def dim(strip: np.ndarray, mask: np.ndarray) -> np.ndarray:
        return (strip * (0.35 + 0.65 * (mask > SEEN))).astype(np.uint8)

    panels = []
    for k in range(12):
        real = k < 8 and with_belts
        base = base_from_dump(with_belts[int(rng.integers(len(with_belts)))], rng, ranges.guard_share > 0) if real else procedural_texture(k)
        masks = (open_masks if k % 4 == 3 else guard_masks)[int(rng.integers(1 << 30)) % (len(open_masks) if k % 4 == 3 else len(guard_masks))]
        p = make_pair(base, masks, ranges, 1000 + k)
        strips = [dim(p.input_0, p.mask_0), dim(p.input_1, p.mask_1), _flow_colour(p.flow_f[0], p.seen_f), _flow_colour(p.flow_b[0], p.seen_b)]
        panels.append(_panel(strips, f"synthetic {k}: {'real base' if real else 'procedural'}"))
    for k in range(4):
        if not dumps:
            break
        d = dumps[int(rng.integers(len(dumps)))]
        pair = d.inputs[int(rng.integers(len(d.inputs)))]
        blank = np.zeros((IN_H, IN_W), np.uint8)
        panels.append(_panel([dim(pair[0], d.masks[0]), dim(pair[1], d.masks[1]), blank, blank], f"real {k}"))
    gap = np.zeros((panels[0].shape[0], 12, 3), np.uint8)
    rows = [np.concatenate([x for p in panels[i : i + 8] for x in (p, gap)], 1) for i in range(0, len(panels), 8)]
    width = max(r.shape[1] for r in rows)
    rows = [np.pad(r, ((0, 10), (0, width - r.shape[1]), (0, 0))) for r in rows]
    cv2.imwrite(str(path), np.concatenate(rows, 0))


if __name__ == "__main__":
    from .dumps import load_split

    parser = argparse.ArgumentParser()
    parser.add_argument("--sheet", type=Path, required=True)
    parser.add_argument("--data", type=Path)
    parser.add_argument("--splits", type=Path, default=Path("splits.toml"))
    parser.add_argument("--lens-stats", type=Path)
    args = parser.parse_args()
    stats = json.loads(args.lens_stats.read_text()) if args.lens_stats else None
    ranges = SynthRanges.from_lens_stats(stats) if stats else SynthRanges()
    print(ranges)
    sheet(args.sheet, load_split(args.splits, args.data, "train") if args.data else [], ranges)
