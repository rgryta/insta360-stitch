import dataclasses
import subprocess
import sys
from pathlib import Path

import numpy as np
import pytest
import torch

from seamnet.dumps import Dump
from seamnet.measure import f1, r1, s1, tensors
from seamnet.synth import SynthRanges, make_pair, procedural_texture

FULL = np.full((2, 544, 64), 255, np.uint8)
OBJECTS = SynthRanges(near_objects=(3, 5), thin_share=0.5)


def pairs(count: int = 4):
    return [make_pair(procedural_texture(seed), FULL, OBJECTS, seed) for seed in range(count)]


def labels(change=lambda pair, flow_f, flow_b: None):
    """A model that returns the labels of the pairs that `s1` gives it, after `change`."""
    queue = pairs()

    def model(input_0, input_1, mask_0, mask_1):
        batch = [queue.pop(0) for _ in range(len(input_0))]
        for i, p in enumerate(batch):
            assert torch.equal(input_0[i, 0], torch.from_numpy(p.input_0).float())
        flows = [(p.flow_f.copy(), p.flow_b.copy()) for p in batch]
        for p, (flow_f, flow_b) in zip(batch, flows):
            change(p, flow_f, flow_b)
        return tuple(torch.from_numpy(np.stack(f)) for f in zip(*flows))

    return model


def test_the_tensors_of_a_pair_are_the_inputs_of_the_contract():
    p = pairs(1)[0]
    batch = tensors([p])
    input_1 = batch["input_1"]
    assert batch["input_0"].shape == (1, 3, 544, 64) and batch["mask_1"].shape == (1, 1, 544, 64)
    assert torch.equal(input_1[0, 0], input_1[0, 2]) and input_1.max() > 1.0 and batch["mask_0"].max() == 1.0
    assert batch["flow_f"].shape == (1, 2, 136, 16) and batch["seen_b"].dtype == torch.bool


def test_s1_is_zero_for_the_true_flow():
    result = s1(labels(), pairs())
    assert set(result) == {"all", "near", "thin", "unseen"}
    assert all(value == 0.0 for value in result.values()), result


def test_s1_reports_each_kind():
    def thin_is_one_cell_off(p, flow_f, flow_b):
        flow_f[0][(p.kind == 2) & p.seen_f] += 1.0

    def unseen_is_two_cells_off(p, flow_f, flow_b):
        flow_b[1][~p.seen_b] -= 2.0

    thin = s1(labels(thin_is_one_cell_off), pairs())
    assert thin["thin"] == pytest.approx(4.0) and thin["near"] == 0.0 and thin["unseen"] == 0.0
    assert 0.0 < thin["all"] < 4.0
    unseen = s1(labels(unseen_is_two_cells_off), pairs())
    assert unseen["thin"] == 0.0 and unseen["near"] == 0.0 and 0.0 < unseen["unseen"] <= 8.0


def test_s1_works_in_batches():
    assert s1(labels(), pairs(), batch=3)["all"] == 0.0


def dump(belt_0: np.ndarray, belt_1: np.ndarray, flows: np.ndarray | None = None, frames=(0, 5)) -> Dump:
    """Two dumped frames with the same belts."""
    n = len(frames)
    return Dump(
        path=Path("."), clip="test.insv", guard=True, frames=np.asarray(frames),
        inputs=np.zeros((n, 2, 544, 64), np.uint8), masks=FULL, belt_masks=np.full((2, 1080, 60), 255, np.uint8),
        belts=np.stack([np.stack([belt_0, belt_1])] * n), belt_frames=np.asarray(frames), flows=flows,
    )


def constant(l2r_u: float, r2l_u: float, n: int = 2) -> np.ndarray:
    flows = np.zeros((n, 4, 1080, 60), np.float32)
    flows[:, 0], flows[:, 2] = l2r_u, r2l_u
    return flows


BELT = (0.6 * procedural_texture(5)).astype(np.uint8)
# belt_1 shows each point 6 render pixels to the right of its place in belt_0: belt_0(P) = belt_1(P + 6).
MOVED = np.roll(BELT, 6, axis=1)
TRUE = constant(2.0, -2.0)


def test_r1_is_zero_for_equal_belts_and_no_flow():
    assert r1(dump(BELT, BELT), None) == 0.0


def test_r1_is_lower_with_the_true_flow_than_without():
    d = dump(BELT, MOVED)
    assert r1(d, TRUE) < 0.2 * r1(d, None)


def test_r1_does_not_change_with_the_gain_of_one_lens():
    bright = np.clip(np.rint(MOVED * 1.3), 0, 255).astype(np.uint8)
    assert r1(dump(BELT, bright), None) == pytest.approx(r1(dump(BELT, MOVED), None), rel=0.02)


def test_r1_uses_the_flows_it_is_given_not_a_model():
    d = dump(BELT, MOVED)
    assert r1(d, constant(-2.0, 2.0)) > r1(d, None) > r1(d, TRUE)


def test_r1_uses_the_flow_of_the_frame_of_each_belt():
    # Belts exist only for the frames 0 and 10; the flow of frame 5 is wrong.
    flows = constant(2.0, -2.0, n=3)
    flows[1] = -flows[1]
    d = dataclasses.replace(dump(BELT, MOVED, frames=(0, 10)), frames=np.asarray([0, 5, 10]))
    assert r1(d, flows) == pytest.approx(r1(dump(BELT, MOVED), TRUE))


def test_r1_ignores_pixels_outside_a_belt_mask():
    d = dump(BELT, MOVED)
    half = d.belt_masks.copy()
    half[1, :540] = 0
    wrong_above = TRUE.copy()
    wrong_above[:, :, :530] *= -1.0
    assert r1(dataclasses.replace(d, belt_masks=half), wrong_above) == pytest.approx(r1(d, TRUE), rel=0.1)


def test_r1_gives_no_gain_to_a_flow_that_leaves_the_masks():
    # A pixel that the flow sends out of the belts counts as a pixel without a flow. Thus a flow cannot lower R1
    # by the removal of the pixels that it does not match.
    d = dump(BELT, MOVED)
    assert r1(d, constant(100.0, -100.0)) == pytest.approx(r1(d, None))
    half = TRUE.copy()
    half[:, 0, 540:], half[:, 2, 540:] = 100.0, -100.0
    assert r1(d, half) == pytest.approx(0.5 * r1(d, None), rel=0.15)


def test_r1_does_not_count_flat_areas_with_noise():
    # The lower half of the two belts is a wall without detail: only the noise of each sensor.
    rng = np.random.default_rng(0)
    flat = [b.copy() for b in (BELT, MOVED)]
    for belt in flat:
        belt[1620:] = 100 + rng.integers(-3, 4, (1620, 180))
    upper = np.full((2, 1080, 60), 255, np.uint8)
    upper[:, 540:] = 0
    textured = r1(dataclasses.replace(dump(BELT, MOVED), belt_masks=upper), TRUE)
    assert r1(dump(*flat), TRUE) == pytest.approx(textured, rel=0.1)


def test_r1_refuses_a_dump_without_belts():
    with pytest.raises(ValueError, match="belts"):
        r1(dataclasses.replace(dump(BELT, BELT), belts=None, belt_frames=None), None)


def test_f1_is_zero_for_a_constant_flow():
    assert f1(constant(2.0, -2.0, n=4)) == 0.0


def test_f1_is_the_mean_change_between_frames():
    flows = constant(0.0, 0.0, n=3)
    flows[1, 0] = 2.0  # one of four planes changes by 2, two times
    assert f1(flows) == pytest.approx(0.5)


def test_the_seam_mix_without_a_model_is_an_error_that_tells_why(tmp_path):
    command = [sys.executable, "-m", "seamnet.measure", "--seam-mix", "--work", str(tmp_path), "a.insv"]
    result = subprocess.run(command, capture_output=True, text=True)
    assert result.returncode == 2 and "--seam-mix needs --model" in result.stderr
