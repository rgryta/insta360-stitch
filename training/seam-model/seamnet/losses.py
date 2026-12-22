"""The training losses, and the augmentation of a batch."""

import torch
import torch.nn.functional as F
from torch import Tensor

from .contract import CELL, IN_H, IN_W
from .warp import warp

SEEN = 192.0 / 255.0  # the mask rule of the library
CENSUS = 3  # the half width of the 7 x 7 census window
EPSILON = 0.01
SOFT = 81.0  # grey levels squared: a difference to a neighbour much below its root (the noise) does not count
UNMATCHED = 0.4  # the cost of a pixel of a lens without a valid match: between the census distance of a good match (0.3) and of a wrong match (0.5)
AGREE = 0.1  # the weight of log(1 + the distance in cells between a flow and the reverse of the other flow)
OUTSIDE = 0.5  # the cost of a pixel whose target is out of the strip: the census distance of a wrong match


def _charbonnier(square: Tensor) -> Tensor:
    return torch.sqrt(square + EPSILON**2) - EPSILON


def supervised(flow_f: Tensor, flow_b: Tensor, batch: dict[str, Tensor], unseen_weight: float = 0.3) -> Tensor:
    """Robust (Charbonnier) distance to the labels, in cells; cells with seen == False have the weight
    unseen_weight."""
    total = 0.0
    for flow, label, seen in ((flow_f, batch["flow_f"], batch["seen_f"]), (flow_b, batch["flow_b"], batch["seen_b"])):
        weight = torch.where(seen, 1.0, unseen_weight)
        total = total + (weight * _charbonnier((flow - label).square().sum(1))).mean()
    return total / 2


def consistency(flows_a: tuple[Tensor, Tensor], flows_b: tuple[Tensor, Tensor]) -> Tensor:
    """The robust distance (cells) between the flows (flow_f, flow_b) of one batch under two photometric
    augmentations: noise and gain are not to move the flow (flicker from frame to frame)."""
    return sum(_charbonnier((a - b).square().sum(1)).mean() for a, b in zip(flows_a, flows_b)) / 2


def _census(image: Tensor) -> Tensor:
    """[B, 1, H, W] of 0 to 255 -> [B, 49, H, W]: the soft sign of each neighbour minus the pixel."""
    b, _, h, w = image.shape
    size = 2 * CENSUS + 1
    around = F.unfold(F.pad(image, (CENSUS,) * 4, mode="replicate"), size).view(b, size * size, h, w) - image
    return around / torch.sqrt(SOFT + around.square())


def _erode(mask: Tensor) -> Tensor:
    return -F.max_pool2d(-mask, 2 * CENSUS + 1, 1, CENSUS)


def _one_way(own: Tensor, other: Tensor, own_seen: Tensor, other_seen: Tensor, flow: Tensor,
             back: Tensor) -> tuple[Tensor, Tensor]:
    """The census distance of `own` and `other` moved by `flow`, on the pixels that the two lenses see and where
    `flow` and `back` agree. A pixel of the lens without such a match has the cost UNMATCHED: thus flows that do
    not agree do not have a low loss. A pixel whose target is out of the strip has the cost OUTSIDE. The two
    costs have no gradient (the checks are not differentiable). For a pixel with its target in the strip, the
    gradient that brings the flow back comes from AGREE: the logarithm of the distance between `flow` and the
    reverse of `back`. The logarithm makes the pull full for flows that almost agree and small, but not zero, for
    flows that are some cells apart, as the two true flows are behind a near object. A pixel with its target out
    of the strip has no gradient at all: a network whose flows all leave the strip can not come back with this
    loss alone. The supervised loss of the stage `mixed` brings it back.
    Returns the cost and the share of the pixels of the lens that have a match."""
    flow = CELL * F.interpolate(flow, (IN_H, IN_W), mode="bilinear", align_corners=False)
    back = CELL * F.interpolate(back, (IN_H, IN_W), mode="bilinear", align_corners=False)
    ys, xs = torch.meshgrid(
        torch.arange(IN_H, dtype=flow.dtype, device=flow.device),
        torch.arange(IN_W, dtype=flow.dtype, device=flow.device),
        indexing="ij",
    )
    x, y = xs + flow[:, :1], ys + flow[:, 1:]
    own_seen = own_seen > 0.999
    inside = own_seen & (x >= 0) & (x <= IN_W - 1) & (y >= 0) & (y <= IN_H - 1)
    returned = warp(back, flow)
    # The forward-backward check: a pixel that the other lens does not see has no flow back to it.
    apart = (flow + returned).square().sum(1, keepdim=True)
    agree = apart < 0.01 * (flow.square() + returned.square()).sum(1, keepdim=True) + 0.5
    valid = (inside & (warp(other_seen, flow) > 0.999) & agree).detach()
    difference = (_census(own) - _census(warp(other, flow))).square()
    distance = (difference / (0.1 + difference)).mean(1, keepdim=True)
    unmatched = UNMATCHED * (inside & ~valid) + OUTSIDE * (own_seen & ~inside)
    cost = distance * valid + unmatched + AGREE * torch.log1p(_charbonnier(apart / CELL**2)) * inside.detach()
    count = own_seen.sum() + 1.0
    return cost.sum() / count, valid.sum() / count


def _smoothness(flow: Tensor, image: Tensor) -> Tensor:
    """First differences of the flow (cells), weaker where the strip has an edge."""
    image = F.avg_pool2d(image, CELL)
    along = _charbonnier((flow[:, :, 1:] - flow[:, :, :-1]).square().sum(1, keepdim=True))
    across = _charbonnier((flow[:, :, :, 1:] - flow[:, :, :, :-1]).square().sum(1, keepdim=True))
    weight_along = torch.exp(-(image[:, :, 1:] - image[:, :, :-1]).abs() / 10.0)
    weight_across = torch.exp(-(image[:, :, :, 1:] - image[:, :, :, :-1]).abs() / 10.0)
    return (weight_along * along).mean() + (weight_across * across).mean()


def self_supervised(input_0: Tensor, input_1: Tensor, mask_0: Tensor, mask_1: Tensor, flow_f: Tensor, flow_b: Tensor,
                    smooth: float = 0.1, info: dict | None = None) -> Tensor:
    """Census distance of input_0 and warp(input_1, flow_f), and the reverse, where both masks are valid at the
    pixel and at the target and where flow_f and flow_b agree (forward-backward check); plus smoothness of the
    flow that is weaker at image edges. `info` gets "matched": the share of the seen pixels that have a match."""
    strip_0, strip_1 = input_0[:, :1], input_1[:, :1]
    # A census window must not read pixels outside the mask of its lens.
    seen_0, seen_1 = _erode((mask_0 > SEEN).float()), _erode((mask_1 > SEEN).float())
    cost_f, matched_f = _one_way(strip_0, strip_1, seen_0, seen_1, flow_f, flow_b)
    cost_b, matched_b = _one_way(strip_1, strip_0, seen_1, seen_0, flow_b, flow_f)
    if info is not None:
        info["matched"] = float(matched_f + matched_b) / 2
    return cost_f + cost_b + smooth * (_smoothness(flow_f, strip_0) + _smoothness(flow_b, strip_1))


SWAP = {"input_0": "input_1", "mask_0": "mask_1", "flow_f": "flow_b", "seen_f": "seen_b"}
SWAP |= {other: name for name, other in SWAP.items()}


def augment(batch: dict[str, Tensor], rng: torch.Generator, flip: float = 0.5, photometric: bool = True,
            swap: float = 0.0) -> dict[str, Tensor]:
    """Gain, gamma, noise, the flip along the seam (rows) and the swap of the lenses. The flip reverses the rows
    of all tensors and changes the sign of v. The swap gives each lens the place of the other lens, mirrored
    across the seam (columns reversed), and changes the sign of u: a near object keeps a negative u in flow_f.
    `flip` and `swap` are the probabilities for each pair. With a swap, the result has no `kind`: that map is in
    the frame of lens 0. `rng` is a generator of the processor."""
    count = len(batch["input_0"])
    device = batch["input_0"].device

    def random(low: float, high: float, *shape: int) -> Tensor:
        return (low + (high - low) * torch.rand(count, *shape, generator=rng)).to(device)

    out = dict(batch)
    if photometric:
        for name in ("input_0", "input_1"):
            strip = out[name][:, :1] / 255.0
            strip = random(0.8, 1.25, 1, 1, 1) * strip.pow(random(0.8, 1.25, 1, 1, 1))
            noise = random(0.0, 3.0, 1, 1, 1) * torch.randn(strip.shape, generator=rng).to(device)
            out[name] = (255.0 * strip + noise).clamp(0.0, 255.0).expand(-1, 3, -1, -1)
    turn = (torch.rand(count, generator=rng) < flip).to(device)
    for name, value in out.items():
        turned = value.flip(-2)
        if name in ("flow_f", "flow_b"):
            turned = turned * torch.tensor([1.0, -1.0], device=device).view(1, 2, 1, 1)
        out[name] = torch.where(turn.view(-1, *[1] * (value.dim() - 1)), turned, value)
    if swap > 0.0:
        change = (torch.rand(count, generator=rng) < swap).to(device)
        changed = {}
        for name, other in SWAP.items():
            if name not in out:
                continue
            turned = out[other].flip(-1)
            if name in ("flow_f", "flow_b"):
                turned = turned * torch.tensor([-1.0, 1.0], device=device).view(1, 2, 1, 1)
            changed[name] = torch.where(change.view(-1, *[1] * (turned.dim() - 1)), turned, out[name])
        out = changed
    return out
