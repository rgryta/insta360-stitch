"""Reads the folders that `insta360-stitch seam-dump` writes, and the split of the clips by recording occasion."""

import json
import tomllib
from dataclasses import dataclass
from pathlib import Path

import numpy as np

from .contract import BELT_H, BELT_W, FLOW_COLS, IN_H, IN_W, RENDER_H, RENDER_W

# train: for the training. select: for the selection of checkpoints, runs and constants. report: for the
# reported numbers only; no training and no selection reads it.
PARTS = ("train", "select", "report")


@dataclass(frozen=True)
class Dump:
    path: Path
    clip: str
    guard: bool
    frames: np.ndarray  # [N] source frame index
    inputs: np.ndarray  # memory-mapped uint8 [N, 2, 544, 64]
    masks: np.ndarray  # uint8 [2, 544, 64]
    belt_masks: np.ndarray  # uint8 [2, 1080, 60]
    belts: np.ndarray | None  # memory-mapped uint8 [M, 2, 3240, 180]
    belt_frames: np.ndarray | None
    flows: np.ndarray | None  # float32 [N, 4, 1080, 60], as the stitch reads them (memory-mapped for the DIS flow)


def _array(path: Path, dtype, shape: tuple, mmap: bool) -> np.ndarray:
    array = np.load(path, mmap_mode="r" if mmap else None)
    if array.dtype != dtype or array.shape != shape:
        raise ValueError(f"{path}: {array.dtype} {array.shape}, not {np.dtype(dtype)} {shape}")
    return array


def load_dump(path: Path) -> Dump:
    path = Path(path)
    meta = json.loads((path / "meta.json").read_text())
    frames = np.asarray(meta["frames"], dtype=np.int64)
    belt_frames = np.asarray(meta["belt_frames"], dtype=np.int64)
    n, m = len(frames), len(belt_frames)
    has = lambda name: (path / name).exists()
    flows = _array(path / "flows.npy", np.float32, (n, 4, BELT_H, BELT_W), True) if has("flows.npy") else None
    if meta["flow_source"] == "model":
        # The stitch gives the other belt columns the flow of the nearest of these. The values of a model there have
        # no effect on the picture.
        flows = flows[..., np.arange(BELT_W).clip(*FLOW_COLS)]
    return Dump(
        path=path,
        clip=meta["clip"],
        guard=bool(meta["guard"]),
        frames=frames,
        inputs=_array(path / "inputs.npy", np.uint8, (n, 2, IN_H, IN_W), True),
        masks=_array(path / "masks.npy", np.uint8, (2, IN_H, IN_W), False),
        belt_masks=_array(path / "belt_masks.npy", np.uint8, (2, BELT_H, BELT_W), False),
        belts=_array(path / "belts.npy", np.uint8, (m, 2, RENDER_H, RENDER_W), True) if has("belts.npy") else None,
        belt_frames=belt_frames if has("belts.npy") else None,
        flows=flows,
    )


def read_splits(splits: Path) -> dict[str, str]:
    """The part (one of PARTS) of each clip of `splits`."""
    part_of: dict[str, str] = {}
    for name, occasion in tomllib.loads(Path(splits).read_text())["occasion"].items():
        if occasion["part"] not in PARTS:
            raise ValueError(f"{splits}: occasion {name} has the part {occasion['part']!r}, not one of {PARTS}")
        for clip in occasion["clips"]:
            if clip in part_of:
                raise ValueError(f"{splits}: the clip {clip} is in two occasions")
            part_of[clip] = occasion["part"]
    return part_of


def load_split(splits: Path, root: Path, part: str) -> list[Dump]:
    """The dumps under `root` whose clip is in `part` (one of PARTS) of `splits`."""
    if part not in PARTS:
        raise ValueError(f"the part {part!r} is not one of {PARTS}")
    part_of = read_splits(splits)
    dumps = [load_dump(meta.parent) for meta in sorted(Path(root).glob("*/meta.json"))]
    unknown = [d.clip for d in dumps if d.clip not in part_of]
    if unknown:
        raise ValueError(f"{splits}: no occasion has the clips {unknown}")
    return [d for d in dumps if part_of[d.clip] == part]
