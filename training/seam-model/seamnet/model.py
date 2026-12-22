"""The seam-flow network: a shared encoder, a cost volume across the seam, and an aggregation stage for each flow.

The geometry: a strip has 64 columns across the seam and 544 rows along it. `flow_f` is at the positions of lens 0
and gives where lens 1 shows the same point (u across the seam, v along it, in output cells of 4 input pixels). A
near object has a negative u in `flow_f` and a positive u in `flow_b`.
"""

from dataclasses import dataclass

import torch
from torch import Tensor, nn

# One feature column is 2 input pixels, that is half an output cell.
CELLS_PER_SHIFT = 0.5


@dataclass(frozen=True)
class SeamNetConfig:
    channels: int = 24  # feature channels of the encoder at half resolution; 32 is outside the time limit on the N355
    shifts_near: int = 24  # cost-volume shifts towards the near side, in feature columns (half resolution)
    shifts_far: int = 2
    aggregation_layers: int = 4
    trunk: int = 48  # channels of the aggregation stage
    context: int = 16  # channels that the aggregation stage gets from the features


def conv(cin: int, cout: int, kernel: int = 3, stride: int = 1) -> nn.Conv2d:
    return nn.Conv2d(cin, cout, kernel, stride, kernel // 2)


def correlate(a: Tensor, b: Tensor, shifts: range) -> Tensor:
    """For each shift d: the sum over the channels of a[..., c] * b[..., c + d], and 0 where c + d is outside.
    a, b: [B, C, H, W]. Returns [B, len(shifts), H, W]."""
    width = a.shape[-1]
    planes = []
    for d in shifts:
        # The zeros come from a product, not from a pad: the export then has only simple operators.
        if abs(d) >= width:
            planes.append(a[:, :1] * 0.0)
            continue
        if d > 0:
            moved = torch.cat([b[..., d:], b[..., :d] * 0.0], -1)
        elif d < 0:
            moved = torch.cat([b[..., d:] * 0.0, b[..., :d]], -1)
        else:
            moved = b
        planes.append((a * moved).sum(1, keepdim=True))
    return torch.cat(planes, 1)


class Aggregation(nn.Module):
    """From the cost volume of one direction to its flow on the output grid."""

    def __init__(self, config: SeamNetConfig, shifts: range):
        super().__init__()
        count = len(shifts)
        self.context = conv(2 * config.channels, config.context, 1)
        layers = [conv(count + config.context + 2, config.trunk, 3, 2), nn.ReLU()]
        for _ in range(config.aggregation_layers - 1):
            layers += [conv(config.trunk, config.trunk), nn.ReLU()]
        self.trunk = nn.Sequential(*layers)
        self.logits = conv(config.trunk, count, 1)
        self.residual = conv(config.trunk, 2)
        # The cost volume on the output grid: starts as the mean of each 2 x 2 block.
        self.pool = nn.Conv2d(count, count, 2, 2, groups=count, bias=False)
        nn.init.constant_(self.pool.weight, 0.25)
        # A similarity is -1 to 1: the scale makes the best shift win in the Softmax from the start.
        self.sharpness = nn.Parameter(torch.tensor(10.0))
        nn.init.zeros_(self.residual.weight)
        nn.init.zeros_(self.residual.bias)
        self.register_buffer("cells", torch.tensor([d * CELLS_PER_SHIFT for d in shifts]).view(1, count, 1, 1))

    def forward(self, cost: Tensor, own: Tensor, other: Tensor, mask_own: Tensor, mask_other: Tensor) -> Tensor:
        context = self.context(torch.cat([own, other], 1))
        trunk = self.trunk(torch.cat([cost, context, mask_own, mask_other], 1))
        logits = self.logits(trunk) + self.sharpness * self.pool(cost)
        u = (torch.softmax(logits, 1) * self.cells).sum(1, keepdim=True)
        residual = self.residual(trunk)
        return torch.cat([u + residual[:, :1], residual[:, 1:]], 1)


class SeamNet(nn.Module):
    def __init__(self, config: SeamNetConfig = SeamNetConfig()):
        super().__init__()
        self.config = config
        c = config.channels
        # No activation after the last layer: the features have a sign, thus their similarity is -1 to 1.
        self.encoder = nn.Sequential(
            conv(2, c // 2, 5, 2), nn.ReLU(), conv(c // 2, c), nn.ReLU(), conv(c, c)
        )
        self.shifts_f = range(-config.shifts_near, config.shifts_far + 1)
        self.shifts_b = range(-config.shifts_far, config.shifts_near + 1)
        self.aggregation_f = Aggregation(config, self.shifts_f)
        self.aggregation_b = Aggregation(config, self.shifts_b)

    def features(self, strip: Tensor, mask: Tensor) -> tuple[Tensor, Tensor, Tensor]:
        """The features of one lens at half resolution, the same with unit length and 0 outside the mask, and
        the mask at half resolution."""
        features = self.encoder(torch.cat([strip[:, :1] * (1.0 / 255.0), mask], 1))
        half = mask[:, :, ::2, ::2]
        unit = features / torch.sqrt((features * features).sum(1, keepdim=True) + 1e-6)
        return features, unit * half, half

    def _volumes(self, input_0, input_1, mask_0, mask_1):
        f0, unit_0, half_0 = self.features(input_0, mask_0)
        f1, unit_1, half_1 = self.features(input_1, mask_1)
        cost_f = correlate(unit_0, unit_1, self.shifts_f)
        cost_b = correlate(unit_1, unit_0, self.shifts_b)
        return cost_f, cost_b, f0, f1, half_0, half_1

    def cost_volume(self, input_0: Tensor, input_1: Tensor, mask_0: Tensor, mask_1: Tensor) -> tuple[Tensor, Tensor]:
        """The cost volumes of flow_f and flow_b, each [B, shifts, 272, 32]. Channel k of the first is the shift
        `shifts_f[k]` (feature columns) of lens 1 against lens 0; the second is the reverse with `shifts_b`."""
        return self._volumes(input_0, input_1, mask_0, mask_1)[:2]

    def forward(self, input_0: Tensor, input_1: Tensor, mask_0: Tensor, mask_1: Tensor) -> tuple[Tensor, Tensor]:
        """Inputs as the slot contract (batch B in place of 1). Returns (flow_f, flow_b), each [B, 2, 136, 16],
        in cells, with the signs of the contract."""
        cost_f, cost_b, f0, f1, half_0, half_1 = self._volumes(input_0, input_1, mask_0, mask_1)
        flow_f = self.aggregation_f(cost_f, f0, f1, half_0, half_1)
        flow_b = self.aggregation_b(cost_b, f1, f0, half_1, half_0)
        return flow_f, flow_b
