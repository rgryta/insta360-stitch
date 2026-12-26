"""Trains the fringe network on the data of pairs.py (see README.md)."""

import argparse
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

from model import FringeNet

CROP, BATCH = 96, 64


class Clip:
    def __init__(self, folder, name, random):
        read = lambda part: np.load(Path(folder) / f"{name}-{part}.npy", mmap_mode="r")
        self.frames, self.change, smooth, filtered = map(read, ("frames", "change", "smooth", "filtered"))
        # A clip without the filter teaches the network to change nothing.
        self.use = np.flatnonzero(filtered) if filtered.any() else np.arange(len(self.frames))
        spots = []
        for i in self.use:
            y, x = np.nonzero(np.abs(smooth[i, 0, ::4, ::4]) > 32)
            pick = random.permutation(len(y))[:3000]
            spots.append(np.stack([np.full(len(pick), i), y[pick] * 4, x[pick] * 4], 1))
        self.spots = np.concatenate(spots)

    def crop(self, random):
        """A crop and its change. 60% of the crops have a pixel with a change of more than 2 levels."""
        height, width = self.frames.shape[2:]
        if len(self.spots) and random.random() < 0.6:
            i, y, x = self.spots[random.integers(len(self.spots))]
            y += random.integers(-CROP, 1)
            x += random.integers(-CROP, 1)
        else:
            i, y, x = random.choice(self.use), random.integers(height - CROP), random.integers(width - CROP)
        y, x = int(np.clip(y, 0, height - CROP)), int(np.clip(x, 0, width - CROP))
        frame, change = (a[i, :, y : y + CROP, x : x + CROP] / 16.0 for a in (self.frames, self.change))
        if random.random() < 0.5:
            frame, change = frame[..., ::-1], change[..., ::-1]
        if random.random() < 0.5:
            frame, change = frame[:, ::-1], change[:, ::-1]
        colour = random.uniform(0.85, 1.15)
        light = 16 + (frame[:1] - 16) * random.uniform(0.8, 1.1)
        return np.concatenate([light, 128 + (frame[1:] - 128) * colour]), change * colour


def smoother(device):
    """A Gaussian blur (sigma 1) of U and V: the noise of the two encodes goes away."""
    k = torch.exp(-torch.arange(-3, 4, device=device) ** 2 / 2.0)
    k = (k[:, None] * k / k.sum() ** 2)[None, None].repeat(2, 1, 1, 1)
    return lambda v: F.conv2d(v, k, groups=2)


def loss_of(change, target, smooth, penalty):
    error, size = smooth(change - target), smooth(target).abs().amax(1, True)
    distance = F.smooth_l1_loss(error, torch.zeros_like(error), reduction="none") * (1 + (size - 1).clamp(0) / 3)
    # The last term: do not change what Studio did not change.
    wrong = (smooth(change).abs() - 0.3).clamp(0) * (size < 1)
    return distance.mean() + 0.02 * change.abs().mean() + penalty * wrong.mean()


def train(folder, clips, steps, penalty=4.0, seed=1):
    """`clips` has a weight for each name: how often the training uses the clip."""
    torch.manual_seed(seed)
    random = np.random.default_rng(seed)
    device = "cuda" if torch.cuda.is_available() else "cpu"
    data = [Clip(folder, name, random) for name in clips]
    share = np.array(list(clips.values()), float)
    share /= share.sum()
    net, smooth = FringeNet().to(device), smoother(device)
    optimizer = torch.optim.AdamW(net.parameters(), 3e-3, weight_decay=1e-4)
    schedule = torch.optim.lr_scheduler.OneCycleLR(optimizer, 6e-3, total_steps=steps)
    mean = 0.0
    for step in range(1, steps + 1):
        crops = [data[random.choice(len(data), p=share)].crop(random) for _ in range(BATCH)]
        frames, target = (torch.from_numpy(np.stack(a).astype(np.float32)).to(device) for a in zip(*crops))
        loss = loss_of(net(frames), target, smooth, penalty)
        optimizer.zero_grad()
        loss.backward()
        torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
        optimizer.step()
        schedule.step()
        mean = 0.99 * mean + 0.01 * loss.item()
        if step % 1000 == 0:
            print(f"step {step}: loss {mean:.4f}", flush=True)
    return net.cpu()


def clip_weight(text):
    name, weight = text.split(":")
    return name, float(weight)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("clips", nargs="+", type=clip_weight, metavar="NAME:WEIGHT")
    parser.add_argument("--steps", type=int, default=9000)
    args = parser.parse_args()
    torch.save(train(args.data, dict(args.clips), args.steps).state_dict(), args.output)
