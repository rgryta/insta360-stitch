"""The differences of the two lenses in the real dumps: gain, sharpness and noise. The synthetic generator takes
its ranges from them.

python -m seamnet.lens_stats --data /root/seam/data/real --splits splits.toml --out /root/seam/data/lens_stats.json
"""

import argparse
import json
import math
from pathlib import Path

import cv2
import numpy as np

from .dumps import Dump, load_split

# The noise filter of Immerkaer (1996): its response to an image that is locally a plane is 0.
NOISE_KERNEL = np.array([[1, -2, 1], [-2, 4, -2], [1, -2, 1]], np.float32)


def _noise(image: np.ndarray, mask: np.ndarray) -> float:
    """The sigma of the noise of `image`, from its flattest quarter inside `mask`."""
    smooth = cv2.GaussianBlur(image, (0, 0), 2.0)
    gradient = np.hypot(cv2.Sobel(smooth, cv2.CV_32F, 1, 0), cv2.Sobel(smooth, cv2.CV_32F, 0, 1))
    flat = mask & (gradient <= np.percentile(gradient[mask], 25))
    response = np.abs(cv2.filter2D(image, cv2.CV_32F, NOISE_KERNEL))
    return float(math.sqrt(math.pi / 2) / 6 * response[flat].mean())


def pair_stats(image_0: np.ndarray, image_1: np.ndarray, both: np.ndarray) -> dict[str, float]:
    """The differences of two float32 images of the same scene, on the pixels of the bool mask `both`: the ratio
    lens 1 / lens 0 of the mean grey ("gain") and of the variance of the Laplacian ("sharpness"), and the noise
    sigma of each lens."""
    laplacian = lambda image: cv2.Laplacian(image, cv2.CV_32F)[both].var()
    return {
        "gain": float(image_1[both].mean() / max(image_0[both].mean(), 1e-6)),
        "sharpness": float(laplacian(image_1) / max(laplacian(image_0), 1e-6)),
        "noise_0": _noise(image_0, both),
        "noise_1": _noise(image_1, both),
    }


def ramp_stats(image_0: np.ndarray, image_1: np.ndarray, both: np.ndarray) -> dict[str, float] | None:
    """The change across the seam of the ratios lens 1 / lens 0 of `pair_stats`: the ratio in the right third of
    the columns that both lenses see, divided by the ratio in their left third, made to the change over the whole
    belt width. Column 0 is on the lens 0 side. Each lens is darker and less sharp toward the other lens: thus
    both changes are above 1. None if both lenses see less than half of the columns: the change over the belt
    width would be an extrapolation of noise."""
    columns = np.flatnonzero(both.mean(0) > 0.5)
    first, last = int(columns[0]), int(columns[-1]) + 1
    if 2 * (last - first) < both.shape[1]:
        return None
    third = (last - first) // 3
    parts = [both.copy(), both.copy()]
    parts[0][:, first + third :] = False
    parts[1][:, : last - third] = False
    left, right = (pair_stats(image_0, image_1, part) for part in parts)
    power = both.shape[1] / (last - first - third)  # the distance of the centres of the two thirds
    return {key: float((right[key] / left[key]) ** power) for key in ("gain", "sharpness")}


def lens_stats(dumps: list[Dump], step: int = 1) -> dict:
    """The percentiles 5, 50 and 95 of `pair_stats` and of `ramp_stats` ("gain_ramp", "sharpness_ramp") over each
    `step`-th belt of the dumps, where both lenses see the belt. Dark frames (a mean below 16 grey levels) do not
    count: their ratios are noise."""
    rows = []
    for dump in dumps:
        if dump.belts is None:
            continue
        both = (dump.belt_masks == 255).all(0)
        # Away from the mask edges, and at the size of the belts.
        both = cv2.erode(both.astype(np.uint8), np.ones((3, 3), np.uint8))
        both = cv2.resize(both, (dump.belts.shape[3], dump.belts.shape[2]), interpolation=cv2.INTER_NEAREST) > 0
        if not both.any():
            continue
        for belts in dump.belts[::step]:
            a, b = belts[0].astype(np.float32), belts[1].astype(np.float32)
            if min(a[both].mean(), b[both].mean()) >= 16:
                ramps = ramp_stats(a, b, both) or {}
                rows.append(pair_stats(a, b, both) | {f"{key}_ramp": value for key, value in ramps.items()})

    def percentiles(key: str) -> dict | None:
        values = [r[key] for r in rows if key in r]
        return dict(zip(("p5", "p50", "p95"), np.percentile(values, [5, 50, 95]).tolist())) if values else None

    keys = ("gain", "sharpness", "noise_0", "noise_1", "gain_ramp", "sharpness_ramp")
    return {"frames": len(rows)} | {key: percentiles(key) for key in keys}


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--splits", type=Path, default=Path("splits.toml"))
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--step", type=int, default=2)
    args = parser.parse_args()
    stats = lens_stats(load_split(args.splits, args.data, "train"), args.step)
    args.out.write_text(json.dumps(stats, indent=1))
    print(json.dumps(stats, indent=1))
