import torch

from seamnet.model import SeamNet, SeamNetConfig


def random_inputs(batch: int = 1, seed: int = 0):
    """Inputs as the slot gives them: grey strips of 0 to 255 in 3 equal channels, and masks of 1."""
    g = torch.Generator().manual_seed(seed)
    strips = [torch.randint(0, 256, (batch, 1, 544, 64), generator=g).float().repeat(1, 3, 1, 1) for _ in range(2)]
    return strips[0], strips[1], torch.ones(batch, 1, 544, 64), torch.ones(batch, 1, 544, 64)


def shifted_pair(pixels: int = 8, seed: int = 0):
    """Lens 1 shows the image of lens 0 moved by `pixels` to the left: lens 0 at x agrees with lens 1 at
    x - pixels, as for a near object (a negative u in flow_f)."""
    g = torch.Generator().manual_seed(seed)
    wide = torch.randint(0, 256, (1, 1, 544, 64 + pixels), generator=g).float().repeat(1, 3, 1, 1)
    ones = torch.ones(1, 1, 544, 64)
    return wide[..., :64], wide[..., pixels:], ones, ones


def test_the_output_has_the_shape_of_the_contract():
    f, b = SeamNet()(*random_inputs(batch=2))
    assert f.shape == b.shape == (2, 2, 136, 16)
    assert torch.isfinite(f).all() and torch.isfinite(b).all()


def test_a_shifted_copy_gives_its_shift_in_the_cost_volume():
    # No training is necessary: equal features have the largest similarity.
    model = SeamNet()
    config = model.config
    with torch.no_grad():
        cost_f, cost_b = model.cost_volume(*shifted_pair(pixels=8))
    assert cost_f.shape == cost_b.shape == (1, config.shifts_near + config.shifts_far + 1, 272, 32)
    # 8 input pixels are 4 feature columns. Away from the borders, where the encoder sees padding.
    rows, cols = slice(4, 268), slice(8, 28)
    best_f = cost_f.argmax(1)[0, rows, cols]
    best_b = cost_b.argmax(1)[0, rows, slice(4, 24)]
    # The shifts of flow_f are -shifts_near to shifts_far; those of flow_b are -shifts_far to shifts_near.
    assert (best_f == config.shifts_near - 4).float().mean() > 0.9
    assert (best_b == config.shifts_far + 4).float().mean() > 0.9


def test_the_backward_cost_volume_is_the_forward_one_read_along_the_other_axis():
    model = SeamNet()
    near, far = model.config.shifts_near, model.config.shifts_far
    with torch.no_grad():
        cost_f, cost_b = model.cost_volume(*random_inputs(seed=3))
    # Lens 1 at column c against lens 0 at column c + d is lens 0 at column c + d against lens 1 at (c + d) - d.
    for d in range(-far, near + 1):
        cols = [c for c in range(32) if 0 <= c + d < 32]
        if not cols:
            continue
        b = cost_b[0, far + d][:, cols]
        f = cost_f[0, near - d][:, [c + d for c in cols]]
        assert torch.allclose(b, f, atol=1e-6), d


def test_a_position_outside_a_mask_has_no_similarity():
    model = SeamNet()
    a, b, mask_0, mask_1 = random_inputs(seed=5)
    mask_0[..., 48:] = 0  # lens 0 does not see its right columns (the lens guard)
    with torch.no_grad():
        cost_f, _ = model.cost_volume(a, b, mask_0, mask_1)
    assert (cost_f[..., 24:] == 0).all()
    assert (cost_f[..., :24] != 0).any()


def test_a_smaller_config_keeps_the_contract():
    config = SeamNetConfig(channels=8, shifts_near=6, shifts_far=1, aggregation_layers=2)
    f, b = SeamNet(config)(*random_inputs())
    assert f.shape == b.shape == (1, 2, 136, 16)
