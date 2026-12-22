"""Labels from a teacher: the flows of a slot network (an ONNX file of the contract) on the dumps of a part.

python -m seamnet.teacher --model TEACHER.onnx --data DUMPS --part train --out LABELS

For each dump it writes LABELS/<dump folder>/teacher.npy, float32 [N, 2 (flow_f, flow_b), 2, 136, 16] in cells. The
training reads them with `load_labels`; a cell is seen where the forward and backward flows of the teacher agree.
"""

import argparse
from pathlib import Path

import numpy as np
import torch

from .contract import INPUT_NAMES, OUT_H, OUT_W, OUTPUT_NAMES
from .dumps import Dump, load_split


def agreement(flow_f: np.ndarray, flow_b: np.ndarray, limit: float = 1.0) -> tuple[np.ndarray, np.ndarray]:
    """(seen_f, seen_b) bool [N, 136, 16]: the cell moved by its flow lands in the grid, and the flow of the other
    direction there brings it back to less than `limit` cells."""

    def one_way(flow: np.ndarray, other: np.ndarray) -> np.ndarray:
        n = np.arange(len(flow))[:, None, None]
        rows, cols = np.mgrid[0:OUT_H, 0:OUT_W]
        to_col = np.rint(cols + flow[:, 0]).astype(int)
        to_row = np.rint(rows + flow[:, 1]).astype(int)
        inside = (to_col >= 0) & (to_col < OUT_W) & (to_row >= 0) & (to_row < OUT_H)
        back = other[n, :, to_row.clip(0, OUT_H - 1), to_col.clip(0, OUT_W - 1)]  # [N, 136, 16, 2]
        return inside & (np.linalg.norm(flow.transpose(0, 2, 3, 1) + back, axis=-1) < limit)

    return one_way(flow_f, flow_b), one_way(flow_b, flow_f)


def label_dump(session, dump: Dump) -> np.ndarray:
    """The flows of `session` (an onnxruntime session of the contract) for each frame of `dump`, with the inputs of
    the slot: grey levels 0 to 255 in three channels, masks 0 to 1."""
    masks = {f"mask_{lens}": (dump.masks[lens] / 255.0).astype(np.float32)[None, None] for lens in (0, 1)}
    labels = np.empty((len(dump.inputs), 2, 2, OUT_H, OUT_W), np.float32)
    for k in range(len(dump.inputs)):
        feeds = {f"input_{lens}": np.repeat(dump.inputs[k, lens].astype(np.float32)[None, None], 3, 1) for lens in (0, 1)}
        outputs = session.run(list(OUTPUT_NAMES), {name: (feeds | masks)[name] for name in INPUT_NAMES})
        labels[k] = np.stack([output[0] for output in outputs])
    return labels


def load_labels(root: Path, dumps: list[Dump]) -> dict[str, torch.Tensor]:
    """flow_f, flow_b, seen_f and seen_b of the dumps, in the order of `dumps` (as `train.real_strips`)."""
    parts = []
    for dump in dumps:
        path = Path(root) / dump.path.name / "teacher.npy"
        if not path.exists():
            raise FileNotFoundError(f"no teacher labels for the dump {dump.path.name}: {path}")
        parts.append(np.load(path))
    labels = np.concatenate(parts)
    seen_f, seen_b = agreement(labels[:, 0], labels[:, 1])
    arrays = {"flow_f": labels[:, 0], "flow_b": labels[:, 1], "seen_f": seen_f, "seen_b": seen_b}
    return {name: torch.from_numpy(np.ascontiguousarray(value)) for name, value in arrays.items()}


def main(argv: list[str] | None = None) -> None:
    import onnxruntime

    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--splits", type=Path, default=Path("splits.toml"))
    parser.add_argument("--part", default="train")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args(argv)
    session = onnxruntime.InferenceSession(str(args.model), providers=["CPUExecutionProvider"])
    for dump in load_split(args.splits, args.data, args.part):
        path = args.out / dump.path.name / "teacher.npy"
        if path.exists():
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        np.save(path.with_suffix(".part.npy"), label_dump(session, dump))
        path.with_suffix(".part.npy").rename(path)
        print(dump.path.name, len(dump.inputs), flush=True)


if __name__ == "__main__":
    main()
