"""GT1: the error of a seam flow on an object at a measured distance.

The camera is on a tripod. For each setup there is a clip of the empty scene, and clips with one object at the
seam: a flat board with fine detail, or a thin pole, at measured distances. The object mask is where a clip
differs from the empty clip. On the board, block matching of the two belts gives the parallax u (render pixels,
lens 0 to lens 1). The law u = c - k / d of two lenses at a fixed distance from each other checks these values
and gives the reference for the pole. Neither the reference nor the mask uses a network or Studio.
"""

import cv2
import numpy as np

from .contract import BELT_H, BELT_W, RENDER_H, RENDER_W

BLUR = 2.0  # render pixels: noise and codec blocks do not count as a difference
DIFFERENCE = 20.0  # grey levels: a pixel of the object
WINDOW = 15  # render pixels: the block of the matching
PEAK = 0.8  # the least normalized correlation of a match
DETAIL = 4.0  # grey levels: the least standard deviation of a block
MATCH_BLUR = 3.0  # render pixels: both belts before the matching; with the guard one lens is much blurrier
SEARCH = (-180, 12)  # render pixels: the L2R limits of the library (-60 to 4 belt pixels), times 3


def object_mask(clip: np.ndarray, empty: np.ndarray) -> np.ndarray:
    """bool [3240, 180]: the largest connected area where the belt of a clip differs from the belt of the empty
    clip of the same lens, with its holes filled. The gain of the empty belt is first made equal (another
    exposure)."""
    clip, empty = (cv2.GaussianBlur(b.astype(np.float32), (0, 0), BLUR) for b in (clip, empty))
    empty = empty * (np.median(clip) / max(float(np.median(empty)), 1e-6))
    different = (np.abs(clip - empty) > DIFFERENCE).astype(np.uint8)
    different = cv2.morphologyEx(different, cv2.MORPH_CLOSE, np.ones((15, 15), np.uint8))
    different = cv2.morphologyEx(different, cv2.MORPH_OPEN, np.ones((5, 5), np.uint8))
    count, labels, stats, _ = cv2.connectedComponentsWithStats(different, connectivity=8)
    if count < 2:
        return np.zeros(clip.shape, bool)
    largest = 1 + int(np.argmax(stats[1:, cv2.CC_STAT_AREA]))
    area = (labels == largest).astype(np.uint8)
    # Fill the holes: the background is what a flood from outside the area reaches.
    outside = np.pad(1 - area, 1, constant_values=1)
    flood = np.zeros((outside.shape[0] + 2, outside.shape[1] + 2), np.uint8)
    cv2.floodFill(outside, flood, (0, 0), 2)
    return (outside[1:-1, 1:-1] != 2)


def match_u(belt_0: np.ndarray, belt_1: np.ndarray, mask: np.ndarray) -> tuple[float, float]:
    """The parallax u (render pixels) of the area `mask` of belt 0: belt_1(x + u) = belt_0(x). Each pixel of the
    mask takes the shift with the highest normalized correlation of its block (sub-pixel from a parabola); a
    pixel counts if the peak is above PEAK and its block has detail. Returns the median u of the pixels that
    count (NaN if less than 30% of the mask count) and the share of the mask that counts."""
    rows = np.flatnonzero(mask.any(1))
    if not len(rows):
        return float("nan"), 0.0
    half = WINDOW // 2
    top, bottom = max(int(rows[0]) - half, 0), min(int(rows[-1]) + half + 1, mask.shape[0])
    a, b = (cv2.GaussianBlur(belt[top:bottom].astype(np.float64), (0, 0), MATCH_BLUR) for belt in (belt_0, belt_1))
    inside = mask[top:bottom]
    box = lambda image: cv2.boxFilter(image, -1, (WINDOW, WINDOW), normalize=True, borderType=cv2.BORDER_REFLECT)
    mean_a = box(a)
    var_a = box(a * a) - mean_a**2
    shifts = np.arange(SEARCH[0], SEARCH[1] + 1)
    scores = np.full((len(shifts), *a.shape), -1.0)
    width = a.shape[1]
    for i, s in enumerate(shifts):
        moved = np.zeros_like(b)  # moved(x) = b(x + s)
        valid = np.zeros(a.shape, bool)
        if s >= 0:
            moved[:, : width - s] = b[:, s:]
            valid[:, half : width - s - half] = True
        else:
            moved[:, -s:] = b[:, : width + s]
            valid[:, -s + half : width - half] = True
        mean_b = box(moved)
        var_b = box(moved * moved) - mean_b**2
        ncc = (box(a * moved) - mean_a * mean_b) / np.sqrt(np.maximum(var_a * var_b, 1e-9))
        scores[i] = np.where(valid & (var_b > DETAIL**2), ncc, -1.0)
    best = scores.argmax(0)
    peak = np.take_along_axis(scores, best[None], 0)[0]
    left = np.take_along_axis(scores, np.clip(best - 1, 0, len(shifts) - 1)[None], 0)[0]
    right = np.take_along_axis(scores, np.clip(best + 1, 0, len(shifts) - 1)[None], 0)[0]
    curve = left - 2 * peak + right
    step = np.where((curve < 0) & (best > 0) & (best < len(shifts) - 1), 0.5 * (left - right) / np.minimum(curve, -1e-9), 0.0)
    u = shifts[best] + np.clip(step, -0.5, 0.5)
    counts = inside & (peak > PEAK) & (var_a > DETAIL**2)
    share = float(counts.sum() / max(inside.sum(), 1))
    return (float(np.median(u[counts])) if share >= 0.3 else float("nan")), share


def fit_law(distances: np.ndarray, u: np.ndarray) -> dict[str, float]:
    """The least-squares fit of u = c - k / d (u in render pixels, d in metres), and its RMS residual."""
    distances, u = np.asarray(distances, float), np.asarray(u, float)
    design = np.stack([np.ones_like(distances), -1.0 / distances], 1)
    (c, k), *_ = np.linalg.lstsq(design, u, rcond=None)
    rms = float(np.sqrt(np.mean((design @ np.array([c, k]) - u) ** 2)))
    return {"c": float(c), "k": float(k), "rms": rms}


def references(rows: list[dict]) -> tuple[dict, dict]:
    """`rows`: one for each clip with an object ("clip", "object", "distance" in metres, "guard", and "u": the
    matched parallax of a board, NaN for a pole or a board without a match). Returns the fit of the law for each
    lens state (with and without the guard: other optics) over its boards, and the reference u of each clip: its
    matched u, or for an object without a match the value of the law of its lens state at its distance. The
    distances of a manifest are not exact; the law is a check of the matches (its RMS)."""
    fits = {}
    for guard in sorted({r["guard"] for r in rows}):
        boards = [r for r in rows if r["guard"] == guard and r["object"] == "board" and np.isfinite(r["u"])]
        if len(boards) >= 3:
            fits[guard] = fit_law(np.array([r["distance"] for r in boards]), np.array([r["u"] for r in boards]))
    reference = {r["clip"]: r["u"] for r in rows if np.isfinite(r["u"])}
    reference |= {r["clip"]: fits[r["guard"]]["c"] - fits[r["guard"]]["k"] / r["distance"] for r in rows
                  if not np.isfinite(r["u"]) and r["guard"] in fits}
    return fits, reference


def flow_error(flows: np.ndarray, mask: np.ndarray, u_reference: float) -> float:
    """The mean distance (belt pixels) of the L2R u of `flows` [N, 4, 1080, 60] (the median of the frames) to
    `u_reference` (render pixels), on the belt pixels that the object `mask` (render size) covers by half or
    more."""
    covered = cv2.resize(mask.astype(np.float32), (BELT_W, BELT_H), interpolation=cv2.INTER_AREA) > 0.5
    u = np.median(np.asarray(flows)[:, 0], 0)
    return float(np.abs(u[covered] - u_reference / 3.0).mean())


assert (RENDER_W, RENDER_H) == (3 * BELT_W, 3 * BELT_H)


def _dump(binary: str, clip, out, model, mix: bool) -> "Dump":
    import shutil
    import subprocess

    from .dumps import load_dump

    shutil.rmtree(out, ignore_errors=True)
    command = [binary, "seam-dump", str(clip), str(out), "--start", "1.0", "--every", "2", "--limit", "30",
               "--belts-every", "2", "--flows", "--gpu", "off"]
    command += ["--seam-model", str(model)] if model else []
    command += ["--seam-mix"] if model and mix else []
    subprocess.run(command, check=True, capture_output=True, text=True)
    return load_dump(out)


def main() -> None:
    """python -m seamnet.gt1 manifest.toml --clips DIR --bin insta360-stitch --work DIR [--model NAME=ONNX ...]

    The manifest has one [[clip]] table for each clip: file, object ("empty", "board" or "pole"), distance
    (metres; not for "empty") and guard (true or false), and optional rows = [top, bottom] and cols = [left, right]
    (render pixels of the belt of lens 0): the area of the object, used as its mask. Each lens state needs one empty clip. Prints one JSON
    line for each clip and flow, then the mean error of each flow (belt pixels) over the objects."""
    import argparse
    import json
    import shutil
    import tomllib
    from pathlib import Path

    parser = argparse.ArgumentParser()
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--clips", type=Path, required=True)
    parser.add_argument("--bin", default="insta360-stitch")
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--model", action="append", default=[], help="NAME=ONNX; the DIS flow is always measured")
    parser.add_argument("--seam-mix", action="store_true", help="mix the flow of each model with the DIS flow")
    args = parser.parse_args()
    clips = tomllib.loads(args.manifest.read_text())["clip"]
    models = {"dis": None} | dict(m.split("=", 1) for m in args.model)
    args.work.mkdir(parents=True, exist_ok=True)
    try:
        measure(clips, models, lambda file, model: _dump(args.bin, args.clips / file, args.work / "dump", model, args.seam_mix),
                lambda line: print(json.dumps(line), flush=True))
    finally:
        shutil.rmtree(args.work / "dump", ignore_errors=True)


def measure(clips: list[dict], models: dict, dump_of, emit) -> dict[str, float | None]:
    """GT1 of the `clips` of a manifest for each flow of `models` (name -> ONNX path, None for DIS). `dump_of(file,
    model)` gives a dump of a clip with belts and flows; `emit` gets one line (a dict) for each clip, the fits and
    each error. Returns the mean error of each flow (belt pixels)."""
    # The belts do not depend on the flow: the median of the dumped belts of each clip (a still scene).
    belts = {}
    for clip in clips:
        dump = dump_of(clip["file"], None)
        belts[clip["file"]] = np.median(np.asarray(dump.belts), 0)
        del dump
    empty = {c["guard"]: belts[c["file"]][0] for c in clips if c["object"] == "empty"}
    rows, masks = [], {}
    for clip in clips:
        if clip["object"] == "empty":
            continue
        own = belts[clip["file"]]
        if "rows" in clip:  # the area of the manifest is the object (other exposures and moved things)
            mask = np.zeros((RENDER_H, RENDER_W), bool)
            (top, bottom), (left, right) = clip["rows"], clip.get("cols", (0, RENDER_W))
            mask[top:bottom, left:right] = True
        else:
            mask = object_mask(own[0], empty[clip["guard"]])
        masks[clip["file"]] = mask
        u, share = match_u(own[0], own[1], mask)
        row = {"clip": clip["file"], "object": clip["object"], "distance": clip["distance"], "guard": clip["guard"],
               "u": u, "share": share, "mask": int(mask.sum())}
        rows.append(row)
        emit(row)
    fits, reference = references(rows)
    emit({"fits": {str(g): f for g, f in fits.items()}})
    errors = {name: [] for name in models}
    for row in rows:
        if row["clip"] not in reference or not row["mask"]:
            continue
        for name, model in models.items():
            dump = dump_of(row["clip"], model)
            error = flow_error(dump.flows, masks[row["clip"]], reference[row["clip"]])
            del dump
            errors[name].append(error)
            emit(row | {"flow": name, "reference": reference[row["clip"]], "error": error})
    means = {name: float(np.mean(e)) if e else None for name, e in errors.items()}
    emit({"mean_error": means})
    return means


if __name__ == "__main__":
    main()
