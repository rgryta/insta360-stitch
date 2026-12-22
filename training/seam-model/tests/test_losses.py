import numpy as np
import pytest
import torch

from seamnet.losses import augment, self_supervised, supervised
from seamnet.measure import tensors
from seamnet.synth import SynthRanges, make_pair, procedural_texture

FULL = np.full((2, 544, 64), 255, np.uint8)
# No difference of the lenses: the two views differ only by the geometry.
SAME = SynthRanges(gain=(1.0, 1.0), gamma=(1.0, 1.0), blur_sigma=(0.0, 0.0), noise_sigma=(0.0, 0.0), jpeg=0.0,
                   near_objects=(2, 4), max_near_cells=6.0)


def batch(count: int = 3, masks: np.ndarray = FULL, ranges: SynthRanges = SAME) -> dict:
    return tensors([make_pair(procedural_texture(seed), masks, ranges, seed) for seed in range(count)])


def test_supervised_is_zero_for_the_labels():
    b = batch()
    assert float(supervised(b["flow_f"], b["flow_b"], b)) == 0.0
    assert float(supervised(b["flow_f"] + 1.0, b["flow_b"], b)) > 0.1


def test_unseen_cells_have_a_lower_weight():
    b = batch()
    assert (~b["seen_f"]).any() and b["seen_f"].any()
    off_seen = b["flow_f"] + 1.0 * b["seen_f"][:, None]
    off_unseen = b["flow_f"] + 1.0 * ~b["seen_f"][:, None]
    per_seen = float(supervised(off_seen, b["flow_b"], b)) / int(b["seen_f"].sum())
    per_unseen = float(supervised(off_unseen, b["flow_b"], b)) / int((~b["seen_f"]).sum())
    assert abs(per_unseen / per_seen - 0.3) < 1e-4
    assert float(supervised(off_unseen, b["flow_b"], b, unseen_weight=0.0)) == 0.0


def loss(b: dict, flow_f: torch.Tensor, flow_b: torch.Tensor, smooth: float = 0.1) -> float:
    return float(self_supervised(b["input_0"], b["input_1"], b["mask_0"], b["mask_1"], flow_f, flow_b, smooth))


def test_self_supervised_is_lower_for_the_true_flow_than_for_zero_flow():
    b = batch()
    zero = torch.zeros_like(b["flow_f"])
    assert loss(b, b["flow_f"], b["flow_b"]) < 0.8 * loss(b, zero, zero)
    # The opposite sign is not better than no flow.
    assert loss(b, -b["flow_f"], -b["flow_b"]) > loss(b, b["flow_f"], b["flow_b"])


def test_self_supervised_ignores_pixels_outside_the_masks():
    masks = FULL.copy()
    masks[0, :, 46:], masks[1, :, :17] = 0, 0
    b = batch(masks=masks, ranges=SynthRanges(near_objects=(0, 0)))
    zero = torch.zeros_like(b["flow_f"])
    before = loss(b, zero, zero)
    b["input_0"] = b["input_0"].clone()
    b["input_1"] = b["input_1"].clone()
    b["input_0"][..., 46:], b["input_1"][..., :17] = 255.0, 0.0
    assert loss(b, zero, zero) == before > 0.0


def test_self_supervised_has_a_gradient_for_the_two_flows():
    b = batch(1)
    flow_f, flow_b = (torch.zeros_like(b[name]).requires_grad_() for name in ("flow_f", "flow_b"))
    self_supervised(b["input_0"], b["input_1"], b["mask_0"], b["mask_1"], flow_f, flow_b).backward()
    assert flow_f.grad.abs().sum() > 0 and flow_b.grad.abs().sum() > 0


def test_a_flow_that_is_not_smooth_costs_more():
    b = batch(1, ranges=SynthRanges(near_objects=(0, 0)))
    zero = torch.zeros_like(b["flow_f"])
    rough = 0.05 * torch.randn(zero.shape, generator=torch.Generator().manual_seed(0))
    assert loss(b, rough, zero, smooth=1.0) - loss(b, rough, zero, smooth=0.0) > 0.01


def test_the_flip_along_the_seam_changes_the_sign_of_v_only():
    b = batch()
    flipped = augment(b, torch.Generator().manual_seed(0), flip=1.0, photometric=False)
    for name in ("flow_f", "flow_b"):
        assert torch.equal(flipped[name][:, 0], b[name][:, 0].flip(-2)), name
        assert torch.equal(flipped[name][:, 1], -b[name][:, 1].flip(-2)), name
    for name in ("input_0", "input_1", "mask_0", "mask_1", "seen_f", "seen_b", "kind"):
        assert torch.equal(flipped[name], b[name].flip(-2)), name


def test_the_flip_keeps_the_agreement_of_the_flow_with_the_strips():
    b = batch()
    flipped = augment(b, torch.Generator().manual_seed(0), flip=1.0, photometric=False)
    assert abs(loss(flipped, flipped["flow_f"], flipped["flow_b"]) - loss(b, b["flow_f"], b["flow_b"])) < 1e-4


def test_augment_without_labels_changes_the_strips_only_in_brightness():
    b = {name: value for name, value in batch().items() if name.startswith(("input", "mask"))}
    same = augment(b, torch.Generator().manual_seed(0), flip=0.0, photometric=False)
    assert all(torch.equal(same[name], b[name]) for name in b)
    changed = augment(b, torch.Generator().manual_seed(0), flip=0.0)
    assert set(changed) == set(b) and torch.equal(changed["mask_0"], b["mask_0"])
    assert not torch.equal(changed["input_1"], b["input_1"])
    assert changed["input_1"].min() >= 0.0 and changed["input_1"].max() <= 255.0
    assert torch.equal(changed["input_1"][:, 0], changed["input_1"][:, 2])


def test_flows_that_do_not_agree_are_not_free():
    # A flow_b that is not the reverse of flow_f fails the forward-backward check at each pixel. This must cost
    # more than a correct flow, and the gradient must be there to bring the flows back.
    b = batch(2, ranges=SynthRanges(near_objects=(0, 0)))
    zero = torch.zeros_like(b["flow_f"])
    apart_f, apart_b = (torch.full_like(zero, 0.0).index_fill_(1, torch.tensor([0]), 0.5).requires_grad_() for _ in range(2))
    cost = self_supervised(b["input_0"], b["input_1"], b["mask_0"], b["mask_1"], apart_f, apart_b)
    assert float(cost) > loss(b, zero, zero)
    cost.backward()
    assert float(apart_f.grad[:, 0].mean()) > 0 and float(apart_b.grad[:, 0].mean()) > 0


def test_the_loss_reports_the_share_of_matched_pixels():
    # The cost of a pixel without a match has no gradient. The share of matched pixels shows a run where the
    # flows stop to agree.
    b = batch(2, ranges=SynthRanges(near_objects=(0, 0)))
    info = {}
    self_supervised(b["input_0"], b["input_1"], b["mask_0"], b["mask_1"], b["flow_f"], b["flow_b"], info=info)
    assert 0.9 < info["matched"] <= 1.0
    apart = torch.zeros_like(b["flow_f"]).index_fill_(1, torch.tensor([0]), 0.5)
    self_supervised(b["input_0"], b["input_1"], b["mask_0"], b["mask_1"], apart, apart, info=info)
    assert info["matched"] < 0.1


def pull(b: dict, apart: float) -> float:
    """The mean absolute gradient of the loss for flow_f, when flow_f is `apart` cells from the reverse of flow_b
    at each pixel. Without smoothness. Such pixels have no match: the gradient is that of the agreement cost."""
    flow_f = torch.zeros_like(b["flow_f"]).index_fill_(1, torch.tensor([0]), -apart).requires_grad_()
    flow_b = torch.zeros_like(b["flow_b"])
    self_supervised(b["input_0"], b["input_1"], b["mask_0"], b["mask_1"], flow_f, flow_b, smooth=0.0).backward()
    return float(flow_f.grad[:, 0].abs().mean())


def test_the_pull_of_the_agreement_cost_is_small_when_the_flows_are_far_apart():
    # Behind a near object the two true flows are some cells apart. The agreement cost must not pull such a
    # flow as hard as it pulls flows that are almost equal. But the pull is never zero: it is the only gradient
    # when all pixels fail the forward-backward check.
    b = batch(2, ranges=SynthRanges(near_objects=(0, 0)))
    near, far = pull(b, 0.3), pull(b, 6.0)
    assert near > 0.0 and 0.05 * near < far < 0.3 * near, (near, far)


def test_a_flow_out_of_the_strip_costs_more_than_zero_flow():
    # A flow that sends each pixel out of the strip matches nothing. It must not be a way to a low loss: it
    # costs clearly more than no flow, also for pairs with near objects and with the differences of the lenses.
    b = batch(ranges=SynthRanges())
    zero = torch.zeros_like(b["flow_f"])
    out_f = zero.clone().index_fill_(1, torch.tensor([0]), -40.0)
    assert loss(b, out_f, -out_f) > 1.15 * loss(b, zero, zero)


def swapped(b: dict) -> dict:
    return augment(b, torch.Generator().manual_seed(0), flip=0.0, photometric=False, swap=1.0)


def test_the_lens_swap_changes_the_lenses_and_the_sign_of_u():
    b = batch()
    s = swapped(b)
    for name, other in (("input_0", "input_1"), ("mask_0", "mask_1"), ("seen_f", "seen_b")):
        assert torch.equal(s[name], b[other].flip(-1)) and torch.equal(s[other], b[name].flip(-1)), name
    for name, other in (("flow_f", "flow_b"), ("flow_b", "flow_f")):
        assert torch.equal(s[name][:, 0], -b[other][:, 0].flip(-1)), name
        assert torch.equal(s[name][:, 1], b[other][:, 1].flip(-1)), name
    # A near object keeps the sign of the contract: negative u in flow_f, positive u in flow_b.
    assert s["flow_f"][:, 0].min() < -1.0 and s["flow_f"][:, 0].abs().max() == -s["flow_f"][:, 0].min()
    assert s["flow_b"][:, 0].max() > 1.0 and s["flow_b"][:, 0].abs().max() == s["flow_b"][:, 0].max()
    # The kind of a cell is in the frame of lens 0: it has no correct value after a swap.
    assert "kind" not in s
    again = swapped(s)
    assert all(torch.equal(again[name], b[name]) for name in again)


def test_the_lens_swap_keeps_the_agreement_of_the_flow_with_the_strips():
    b = batch()
    s = swapped(b)
    assert abs(loss(s, s["flow_f"], s["flow_b"]) - loss(b, b["flow_f"], b["flow_b"])) < 1e-4
    zero = torch.zeros_like(s["flow_f"])
    assert loss(s, s["flow_f"], s["flow_b"]) < 0.8 * loss(s, zero, zero)


def test_the_consistency_is_zero_for_equal_flows_and_grows_with_their_difference():
    from seamnet.losses import consistency

    a = torch.randn(2, 2, 136, 16)
    assert float(consistency((a, a), (a.clone(), a.clone()))) == pytest.approx(0.0, abs=1e-3)
    small = float(consistency((a, a), (a + 0.5, a)))
    large = float(consistency((a, a), (a + 2.0, a)))
    assert 0.0 < small < large
