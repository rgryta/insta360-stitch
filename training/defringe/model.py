"""The fringe network, the rule after it, and the export to the files of the library (see README.md)."""

import argparse
from pathlib import Path

import cv2
import numpy as np
import torch
import torch.nn.functional as F
from torch import nn


class Conv(nn.Conv2d):
    """A convolution that keeps the size. In the training, the pixels outside the crop are 0. With `panorama`, the frame
    goes on from its right edge to its left edge, and a row above or below it is the nearest row, as in the library."""

    panorama = False

    def forward(self, x):
        n = self.dilation[0] * (self.kernel_size[0] // 2)
        if self.panorama and n:
            x = F.pad(F.pad(x, (n, n, 0, 0), mode="circular"), (0, 0, n, n), mode="replicate")
        else:
            x = F.pad(x, (n, n, n, n))
        return super().forward(x)


class FringeNet(nn.Module):
    """Gives the change of U and V for a frame (Y, U, V) at a width of 1920. All values are levels of 8 bits, full
    range."""

    def __init__(self, fine=8, coarse=12, gaps=(1, 2, 4, 8), panorama=False):
        super().__init__()
        self.stem = Conv(3, fine, 3)
        self.down = Conv(fine, coarse, 3, stride=2)
        self.mid = nn.ModuleList(
            nn.Sequential(Conv(coarse, coarse, 3, dilation=gap, groups=coarse), nn.ReLU(), Conv(coarse, coarse, 1))
            for gap in gaps
        )
        self.up = Conv(coarse, fine, 1)
        self.mix = Conv(fine, fine, 3)
        self.out = Conv(fine, 2, 3)
        nn.init.zeros_(self.out.weight)
        nn.init.zeros_(self.out.bias)
        self.panorama = panorama
        for module in self.modules():
            if isinstance(module, Conv):
                module.panorama = panorama

    def forward(self, x):
        fine = F.relu(self.stem((x - 128) / 64))
        coarse = F.relu(self.down(fine))
        for layer in self.mid:
            coarse = coarse + layer(coarse)
        coarse = self.up(coarse)
        if self.panorama:
            coarse = F.pad(coarse, (1, 1, 0, 0), mode="circular")
        coarse = F.interpolate(coarse, scale_factor=2, mode="bilinear", align_corners=False)
        if self.panorama:
            coarse = coarse[..., 2:-2]
        return self.out(F.relu(self.mix(F.relu(fine + coarse)))) * 16


def load(path, **options):
    net = FringeNet(**options)
    net.load_state_dict(torch.load(path, map_location="cpu", weights_only=True))
    return net.eval()


def blur(plane, sigma):
    return cv2.GaussianBlur(plane, (0, 0), sigma)


def only_thin(u, du, dv):
    """Limits a change to the thin bands of blue in `u`: the change of U is not more than the blue that a pixel has more
    than the wide area around it (a disc of 7 pixels). V changes by the same part. `only_thin` of the library is the same."""
    disc = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (7, 7))
    smooth = blur(u, 0.7)
    more = np.maximum(smooth - blur(cv2.morphologyEx(smooth, cv2.MORPH_OPEN, disc), 1), 0)
    thin = np.maximum(du, -more)
    part = blur(np.minimum(thin, 0), 1.5) / (blur(np.minimum(du, 0), 1.5) - 0.25)
    return thin, dv * np.clip(part, 0, 1)


def lamp(width=32, height=16):
    """The picture of the reference: a lamp with a blue rim, and a wide blue area. The test of the library makes the same."""
    y, x = np.mgrid[:height, :width]
    far = (x - 9) ** 2 + (y - 7) ** 2
    lamp, rim = far < 14, (far >= 14) & (far < 34)
    return np.stack([
        np.where(lamp, 235, 30 + (x * 5 + y * 3) % 11),
        np.where(rim, 175, np.where(x > 21, 190, 128)),
        np.where(rim, 140, 126),
    ]).astype(np.float32)


def reference(net):
    """The change of U and V for `lamp`, from the network and then after the rule. `net` has `panorama`."""
    picture, n = lamp(), 24
    with torch.no_grad():
        du, dv = net(torch.from_numpy(picture)[None])[0].numpy()
    around = [np.pad(np.pad(p, ((0, 0), (n, n)), "wrap"), ((n, n), (0, 0)), "edge") for p in (picture[1], du, dv)]
    thin = [p[n:-n, n:-n] for p in only_thin(*around)]
    return np.stack([du, dv, *thin]).astype("<f4")


def weights(net):
    return np.concatenate([value.numpy().ravel() for value in net.state_dict().values()]).astype("<f4")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Writes the weights and the test reference of the library")
    parser.add_argument("net", type=Path)
    parser.add_argument("repository", type=Path)
    args = parser.parse_args()
    net = load(args.net, panorama=True)
    weights(net).tofile(args.repository / "crates/insta360-stitch/models/defringe.bin")
    reference(net).tofile(args.repository / "tests/fixtures/defringe.bin")
