"""score.py DATA NET.pt NAME...: compares the network and the rule with Studio (see README.md).

"left" is the part of the change of Studio that is missing, after the rule. "wrong" is the part of the other pixels that
the network changes by more than 2 levels."""

import sys
from pathlib import Path

import numpy as np
import torch

from model import blur, load, only_thin


def smooth(change):
    return np.stack([blur(p, 1.5) for p in change])


def score(net, folder, name, frames=8):
    x, change, filtered = (np.load(Path(folder) / f"{name}-{p}.npy", mmap_mode="r") for p in ("frames", "change", "filtered"))
    use = np.flatnonzero(filtered) if filtered.any() else np.arange(len(x))
    missing = total = 0.0
    wrong = []
    for i in use[:: max(1, len(use) // frames)][:frames]:
        frame, studio = (a[i].astype(np.float32) / 16 for a in (x, change))
        with torch.no_grad():
            ours = net(torch.from_numpy(frame)[None])[0].numpy()
        ours, studio = (smooth(only_thin(frame[1], *c))[:, 24:-24] for c in (ours, smooth(studio)))
        fringe = np.abs(studio).max(0) > 2
        missing += np.abs(ours - studio).sum(0)[fringe].sum()
        total += np.abs(studio).sum(0)[fringe].sum()
        wrong.append((np.abs(ours).max(0)[~fringe] > 2).mean())
    return missing / max(total, 1), float(np.mean(wrong))


if __name__ == "__main__":
    if len(sys.argv) < 4:
        raise SystemExit(__doc__)
    net = load(sys.argv[2])
    for name in sys.argv[3:]:
        left, wrong = score(net, sys.argv[1], name)
        print(f"{name}: left {left:.0%}, wrong {wrong:.2%}")
