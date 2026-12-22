import torch

from seamnet.warp import warp


def test_warp_moves_an_image_by_a_constant_flow():
    image = torch.zeros(1, 1, 9, 12)
    image[0, 0, 4, 7] = 1.0
    flow = torch.zeros(1, 2, 9, 12)
    flow[:, 0] = 3.0  # each output pixel takes the image at x + 3
    moved = warp(image, flow)
    assert moved[0, 0, 4, 4] == 1.0 and moved.sum() == 1.0
    flow[:, 0], flow[:, 1] = 0.0, -2.0  # and at y - 2
    assert warp(image, flow)[0, 0, 6, 7] == 1.0


def test_warp_interpolates_and_clamps_at_the_edge():
    image = torch.arange(12.0).view(1, 1, 1, 12).repeat(1, 1, 3, 1)
    flow = torch.zeros(1, 2, 3, 12)
    flow[:, 0] = 0.5
    moved = warp(image, flow)
    assert torch.allclose(moved[0, 0, 1, :11], torch.arange(11.0) + 0.5)
    assert moved[0, 0, 1, 11] == 11.0  # outside: the edge value
