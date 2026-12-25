"""The measures that select a network: S1 on synthetic pairs, R1 and F1 on the dumps of held-out clips."""

import json
from collections.abc import Callable, Iterable
from itertools import batched
from pathlib import Path

import cv2
import numpy as np
import torch
from torch import Tensor

from .contract import CELL, RENDER_H, RENDER_W
from .dumps import Dump
from .synth import Pair

# Render pixels for each belt pixel.
BELT_TO_RENDER = 3
CENSUS = 3  # the half width of the 7 x 7 census window
# Without these two, the noise of the sensors hides the flow: the census of a flat area is random.
BLUR = 1.5  # render pixels, before the census
DETAIL = 10.0  # the least range of grey levels in the window of a pixel that counts


STRIPS = ("input_0", "input_1", "mask_0", "mask_1")
LABELS = ("flow_f", "flow_b", "seen_f", "seen_b", "kind")


def to_batch(arrays: dict[str, Tensor], device: torch.device | str = "cpu") -> dict[str, Tensor]:
    """uint8 strips and masks [B, 544, 64], and the labels if there are labels, as a batch on `device`. input_0,
    input_1, mask_0 and mask_1 of the batch are the inputs of the slot contract."""
    batch = {name: value.to(device) for name, value in arrays.items()}
    for name in ("input_0", "input_1"):
        batch[name] = batch[name].float()[:, None].expand(-1, 3, -1, -1)
    for name in ("mask_0", "mask_1"):
        batch[name] = batch[name].float()[:, None] / 255.0
    return batch


def stack(pairs: list[Pair]) -> dict[str, Tensor]:
    return {name: torch.from_numpy(np.stack([getattr(p, name) for p in pairs])) for name in STRIPS + LABELS}


def tensors(pairs: list[Pair], device: torch.device | str = "cpu") -> dict[str, Tensor]:
    """The pairs as a batch with labels (flow_f, flow_b, seen_f, seen_b, kind)."""
    return to_batch(stack(pairs), device)


def run(model: Callable, batch: dict[str, Tensor]) -> tuple[Tensor, Tensor]:
    """(flow_f, flow_b) of the model for the batch."""
    return model(batch["input_0"], batch["input_1"], batch["mask_0"], batch["mask_1"])


@torch.no_grad()
def s1(model: Callable, pairs: Iterable[Pair], batch: int = 16) -> dict[str, float]:
    """End-point error in input pixels. "all": each cell of the two flows. "near" and "thin": the cells of
    flow_f on a near or thin object that lens 1 sees. "unseen": the cells of the two flows that the other lens
    does not see. A kind without cells is NaN."""
    device = next(model.parameters()).device if isinstance(model, torch.nn.Module) else "cpu"
    total = {name: [0.0, 0] for name in ("all", "near", "thin", "unseen")}

    def add(name: str, error: Tensor, where: Tensor) -> None:
        total[name][0] += float(error[where].sum())
        total[name][1] += int(where.sum())

    for part in batched(pairs, batch):
        b = tensors(list(part), device)
        out_f, out_b = run(model, b)
        seen_f, seen_b, kind = b["seen_f"], b["seen_b"], b["kind"]
        error_f = CELL * (out_f - b["flow_f"]).norm(dim=1)
        error_b = CELL * (out_b - b["flow_b"]).norm(dim=1)
        add("all", error_f, torch.ones_like(seen_f))
        add("all", error_b, torch.ones_like(seen_b))
        add("near", error_f, (kind == 1) & seen_f)
        add("thin", error_f, (kind == 2) & seen_f)
        add("unseen", error_f, ~seen_f)
        add("unseen", error_b, ~seen_b)
    return {name: value / count if count else float("nan") for name, (value, count) in total.items()}


def _census(image: np.ndarray) -> np.ndarray:
    """bool [48, H, W]: each neighbour of the 7 x 7 window is darker than the pixel."""
    h, w = image.shape
    pad = np.pad(image, CENSUS, mode="edge")
    span = range(2 * CENSUS + 1)
    return np.stack([pad[y : y + h, x : x + w] < image for y in span for x in span if (y, x) != (CENSUS, CENSUS)])


def _to_render(plane: np.ndarray, interpolation: int) -> np.ndarray:
    return cv2.resize(plane, (RENDER_W, RENDER_H), interpolation=interpolation)


def r1(dump: Dump, flows: np.ndarray | None) -> float:
    """The disagreement of the two belts of the held-out dump after the flow. `flows` [N, 4, 1080, 60] are the
    library flows of the dump (after its rules), or None for no flow. For each dumped frame that has a belt:
    belt_0(P) against belt_1(P + L2R(P)), and belt_1(P) against belt_0(P + R2L(P)), flows scaled by 3 to render
    pixels. The pixels that count do not depend on the flow: both belt masks are 255 at P, and the belt has
    detail at P. A pixel whose target is outside the masks counts as a pixel without a flow: a flow gets no
    gain and no cost there. The value is the mean census distance (7 x 7 window, 0 to 48) over these pixels and
    frames."""
    if dump.belts is None or not len(dump.belts):
        raise ValueError(f"{dump.path}: the dump has no belts")
    xs, ys = np.meshgrid(np.arange(RENDER_W, dtype=np.float32), np.arange(RENDER_H, dtype=np.float32))
    both = _to_render(np.minimum(*dump.belt_masks), cv2.INTER_NEAREST)
    # The census window of a pixel must be inside the two masks.
    window = np.ones((2 * CENSUS + 1, 2 * CENSUS + 1), np.uint8)
    both = cv2.erode(both, window).astype(np.float32)
    distance, count = 0.0, 0
    for belts, frame in zip(dump.belts, dump.belt_frames):
        index = int(np.flatnonzero(dump.frames == frame)[0])
        flow = np.zeros((4, RENDER_H, RENDER_W), np.float32)
        if flows is not None:
            flow = np.stack([BELT_TO_RENDER * _to_render(np.asarray(f), cv2.INTER_LINEAR) for f in flows[index]])
        belts = [cv2.GaussianBlur(b.astype(np.float32), (0, 0), BLUR) for b in belts]
        census = [_census(b) for b in belts]
        for own, (u, v) in ((0, flow[:2]), (1, flow[2:])):
            at = (xs + u, ys + v)
            moved = cv2.remap(belts[1 - own], *at, cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE)
            counts = (both == 255) & (cv2.dilate(belts[own], window) - cv2.erode(belts[own], window) > DETAIL)
            inside = cv2.remap(both, *at, cv2.INTER_LINEAR, borderValue=0) > 254.5
            other = np.where(inside, _census(moved), census[1 - own])
            distance += float((census[own] != other)[:, counts].sum())
            count += int(counts.sum())
    if not count:
        raise ValueError(f"{dump.path}: no pixel with detail is in the two belt masks")
    return distance / count


def f1(flows: np.ndarray) -> float:
    """Mean absolute change of the flow between dumped frames that follow each other, in belt pixels."""
    if len(flows) < 2:
        return 0.0
    return float(np.mean([np.abs(np.asarray(b) - np.asarray(a)).mean() for a, b in zip(flows[:-1], flows[1:])]))


def measure_clip(binary: str, clip: Path, model: Path | None, work: Path, start: float = 0.0, mix: bool = False) -> dict:
    """R1, F1 and the flow time of one clip: the flows of `model` (None: the DIS flow) after the rules of the
    library, from a dump of each 2nd frame (at most 300) from `start` seconds, with the belts of each 2nd dump."""
    import shutil
    import subprocess

    from .dumps import load_dump

    out = work / clip.stem
    shutil.rmtree(out, ignore_errors=True)
    work.mkdir(parents=True, exist_ok=True)
    command = [binary, "seam-dump", str(clip), str(out), "--every", "2", "--limit", "300", "--belts-every", "2", "--flows", "--gpu", "off"]
    command += ["--start", f"{start:.3f}"] if start else []
    command += ["--seam-model", str(model)] if model else []
    command += ["--seam-mix"] if mix else []
    subprocess.run(command, check=True, capture_output=True, text=True)
    dump = load_dump(out)
    meta = json.loads((out / "meta.json").read_text())
    result = {"clip": clip.name, "flows": meta["flow_source"], "frames": len(dump.frames), "r1_none": r1(dump, None),
              "r1": r1(dump, dump.flows), "f1": f1(dump.flows), "flow_ms": meta["flow_ms"]}
    del dump
    shutil.rmtree(out)
    return result


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description="R1, F1 and the flow time of clips, for a seam model or the DIS flow.")
    parser.add_argument("clips", type=Path, nargs="+")
    parser.add_argument("--model", type=Path, help="the ONNX file; without it: the DIS flow")
    parser.add_argument("--seam-mix", action="store_true", help="mix the flow of the model with the DIS flow")
    parser.add_argument("--bin", default="insta360-stitch", help="an insta360-stitch with the feature seam-dump")
    parser.add_argument("--work", type=Path, required=True, help="a folder for the dumps; each is removed after use")
    parser.add_argument("--start", type=float, default=0.0)
    args = parser.parse_args()
    if args.seam_mix and not args.model:
        parser.error("--seam-mix needs --model")
    for clip in args.clips:
        print(json.dumps(measure_clip(args.bin, clip, args.model, args.work, args.start, args.seam_mix)), flush=True)
