import dataclasses

import cv2

import numpy as np
import pytest
import torch
import torch.nn.functional as F

from pathlib import Path

from seamnet.dumps import Dump
from seamnet.synth import Pair, SynthRanges, base_from_dump, load_pairs, make_pair, procedural_texture, sample_pair, save_pairs
from seamnet.warp import warp

FULL = np.full((2, 544, 64), 255, np.uint8)
# No difference of the lenses: the two views differ only by the geometry.
SAME = SynthRanges(gain=(1.0, 1.0), gamma=(1.0, 1.0), blur_sigma=(0.0, 0.0), noise_sigma=(0.0, 0.0), jpeg=0.0)


def pair(seed: int, ranges: SynthRanges = SAME, masks: np.ndarray = FULL) -> Pair:
    return make_pair(procedural_texture(seed), masks, ranges, seed)


def test_the_generator_is_deterministic():
    a, b, c = pair(1, SynthRanges()), pair(1, SynthRanges()), pair(2, SynthRanges())
    for field in dataclasses.fields(Pair):
        assert np.array_equal(getattr(a, field.name), getattr(b, field.name)), field.name
    assert not np.array_equal(a.input_1, c.input_1) and not np.array_equal(a.flow_f, c.flow_f)


def test_the_shapes_and_types_are_those_of_the_dataclass():
    p = pair(3, SynthRanges())
    for name in ("input_0", "input_1", "mask_0", "mask_1"):
        assert (getattr(p, name).dtype, getattr(p, name).shape) == (np.uint8, (544, 64)), name
    for name in ("flow_f", "flow_b"):
        assert (getattr(p, name).dtype, getattr(p, name).shape) == (np.float32, (2, 136, 16)), name
    for name in ("seen_f", "seen_b"):
        assert (getattr(p, name).dtype, getattr(p, name).shape) == (np.bool_, (136, 16)), name
    assert (p.kind.dtype, p.kind.shape) == (np.uint8, (136, 16))
    assert procedural_texture(3).shape == (3240, 180) and procedural_texture(3).dtype == np.uint8


def test_a_near_object_has_a_negative_u_in_flow_f_and_a_positive_u_in_flow_b():
    objects = 0
    for seed in range(8):
        p = pair(seed)
        near = p.kind == 1
        objects += int(near.sum())
        assert (p.flow_f[0][near] < 0).all(), seed
    assert objects > 100
    p = pair(0)
    assert p.flow_b[0].max() > 1.0 and p.flow_f[0].min() < -1.0


def test_the_labels_agree_with_the_images():
    ratios = []
    for seed in range(6):
        p = pair(seed)
        a = torch.from_numpy(p.input_0).float()[None, None]
        b = torch.from_numpy(p.input_1).float()[None, None]
        for own, other, flow, seen in ((a, b, p.flow_f, p.seen_f), (b, a, p.flow_b, p.seen_b)):
            # The flow of each input pixel, in input pixels: one cell is 4 pixels.
            pixels = 4.0 * F.interpolate(torch.from_numpy(flow)[None], size=(544, 64), mode="bilinear", align_corners=False)
            cells = torch.from_numpy(seen)[None, None].float()
            where = F.interpolate(cells, size=(544, 64), mode="nearest") > 0
            with_flow = (own - warp(other, pixels)).abs()[where].mean().item()
            without = (own - other).abs()[where].mean().item()
            # The texture has detail of one pixel: the interpolation of the warp leaves about 4 grey levels.
            assert with_flow < 9.0, (seed, with_flow)
            ratios.append(without / with_flow)
            # A flow with the wrong sign is worse than no flow.
            assert (own - warp(other, -pixels)).abs()[where].mean().item() > without
    assert min(ratios) > 1.8 and np.mean(ratios) > 2.5, ratios


def test_the_flow_stays_in_the_valid_range():
    for seed in range(20):
        p = pair(seed, SynthRanges())
        assert -12.0 <= p.flow_f[0].min() and p.flow_f[0].max() <= 1.0, seed
        assert -1.0 <= p.flow_b[0].min() and p.flow_b[0].max() <= 12.0, seed
        assert np.abs(p.flow_f[1]).max() <= 0.5 and np.abs(p.flow_b[1]).max() <= 0.5, seed


def test_masks_with_and_without_the_guard_margin_are_kept():
    guard = FULL.copy()
    guard[0, :, 47:] = 0
    guard[1, :, :17] = 0
    guard[:, :40] = 0  # the rows near the nadir
    for masks in (FULL, guard):
        p = pair(4, SynthRanges(), masks)
        assert np.array_equal(p.mask_0, masks[0]) and np.array_equal(p.mask_1, masks[1])
    # A cell is seen only if the mask of the other lens has its target.
    p = pair(4, SAME, guard)
    assert not p.seen_f[:10].any() and not p.seen_b[:10].any()
    assert p.seen_f[20:].any() and p.seen_b[20:].any()
    # Lens 1 does not see its first 17 columns: lens 0 has no partner for a target there. Without objects, each
    # cell has one flow.
    p = pair(4, dataclasses.replace(SAME, near_objects=(0, 0)), guard)
    target = np.arange(16)[None] + 0.5 + p.flow_f[0]
    assert not p.seen_f[target < 3.5].any() and p.seen_f[20:][target[20:] > 5.5].all()


def test_cells_that_the_other_lens_does_not_see_are_marked():
    outside, hidden = [], 0
    for seed in range(12):
        p = pair(seed)
        # The target of a cell, in cells. A cell at the edge of an object has a mean of two flows.
        target_f = np.arange(16)[None] + 0.5 + p.flow_f[0]
        # A near object with its target outside the strip is not seen.
        outside += p.seen_f[(p.kind == 1) & (target_f < -1)].tolist()
        # Background next to a near object: lens 1 sees the object in front of it.
        hidden += int((~p.seen_f & (p.kind == 0) & (target_f > 1) & (target_f < 15)).sum())
    assert len(outside) > 50 and np.mean(outside) < 0.05
    assert hidden > 20


def test_the_lens_differences_change_one_view_and_not_the_labels():
    plain = pair(5)
    different = pair(5, dataclasses.replace(SAME, gain=(1.3, 1.3), noise_sigma=(4.0, 4.0)))
    assert np.array_equal(plain.flow_f, different.flow_f) and np.array_equal(plain.seen_b, different.seen_b)
    ratio = different.input_1.astype(np.float32).mean() / different.input_0.astype(np.float32).mean()
    assert abs(ratio / (plain.input_1.astype(np.float32).mean() / plain.input_0.astype(np.float32).mean()) - 1.3) < 0.08


def flat_dump() -> Dump:
    """A dump whose belts have no texture: a pair with a base from it has strips without contrast."""
    return Dump(
        path=Path("."), clip="flat.insv", guard=False, frames=np.asarray([0]), inputs=np.zeros((1, 2, 544, 64), np.uint8),
        masks=FULL, belt_masks=np.full((2, 1080, 60), 255, np.uint8), belts=np.full((1, 2, 3240, 180), 128, np.uint8),
        belt_frames=np.asarray([0]), flows=None,
    )


def test_the_background_flow_does_not_depend_on_the_type_of_the_base():
    # The choice of the base (a real belt or a texture) and the level of the background flow must come from
    # different random numbers. If not, the network can read the flow from the type of the texture.
    ranges = dataclasses.replace(SAME, near_objects=(0, 0))
    level = {True: [], False: []}
    for seed in range(40):
        p = sample_pair(seed, [flat_dump()], ranges)
        level[bool(p.input_0.std() < 5.0)].append(float(np.median(p.flow_b[0])))
    assert len(level[True]) > 15 and len(level[False]) > 5
    assert max(level[True]) > 0.45 and min(level[False]) < 0.25, level


def test_stored_pairs_are_read_back_equal(tmp_path):
    pairs = [pair(seed, SynthRanges()) for seed in range(3)]
    save_pairs(tmp_path / "pairs.npz", pairs)
    back = load_pairs(tmp_path / "pairs.npz")
    assert len(back) == 3
    for a, b in zip(pairs, back):
        for field in dataclasses.fields(Pair):
            x, y = getattr(a, field.name), getattr(b, field.name)
            assert x.dtype == y.dtype and np.array_equal(x, y), field.name


def test_stored_pairs_of_another_part_are_refused(tmp_path):
    # A validation set made from another part of the split (or from an unknown part) must not select a
    # checkpoint: the part `report` would then be in the selection, with no sign of it.
    pairs = [make_pair(procedural_texture(seed), FULL, SynthRanges(), seed) for seed in range(2)]
    save_pairs(tmp_path / "report.npz", pairs, part="report")
    save_pairs(tmp_path / "unknown.npz", pairs)
    save_pairs(tmp_path / "select.npz", pairs, part="select")
    with pytest.raises(ValueError, match="report"):
        load_pairs(tmp_path / "report.npz", part="select")
    with pytest.raises(ValueError, match="unknown.npz"):
        load_pairs(tmp_path / "unknown.npz", part="select")
    assert len(load_pairs(tmp_path / "select.npz", part="select")) == 2
    assert len(load_pairs(tmp_path / "report.npz")) == 2


def thirds(image: np.ndarray, value) -> tuple[float, float]:
    """`value` of the left and of the right third of the columns."""
    third = image.shape[1] // 3
    return value(image[:, :third]), value(image[:, -third:])


def test_the_vignette_makes_lens_1_brighter_than_lens_0_toward_lens_1():
    plain = dataclasses.replace(SAME, near_objects=(0, 0))
    for vignette, low, high in (((1.0, 1.0), 0.97, 1.03), ((1.4, 1.4), 1.15, 1.35)):
        p = pair(9, dataclasses.replace(plain, vignette=vignette))
        left_0, right_0 = thirds(p.input_0.astype(np.float32), np.mean)
        left_1, right_1 = thirds(p.input_1.astype(np.float32), np.mean)
        change = (right_1 / right_0) / (left_1 / left_0)
        assert low < change < high, (vignette, change)


def test_the_blur_ramp_makes_each_lens_less_sharp_toward_the_other_lens():
    plain = dataclasses.replace(SAME, near_objects=(0, 0))
    sharp = lambda image: float(cv2.Laplacian(image, cv2.CV_32F).var())
    for blur_ramp, low, high in (((0.0, 0.0), 0.85, 1.15), ((2.0, 2.0), 0.0, 0.6)):
        p = pair(10, dataclasses.replace(plain, blur_ramp=blur_ramp))
        left_0, right_0 = thirds(p.input_0.astype(np.float32), sharp)
        left_1, right_1 = thirds(p.input_1.astype(np.float32), sharp)
        change = (right_0 / left_0) / (right_1 / left_1)
        assert low < change < high, (blur_ramp, change)


def test_the_ramps_come_from_the_lens_statistics():
    stats = {
        "gain": {"p5": 0.9, "p50": 1.0, "p95": 1.1},
        "sharpness": {"p5": 0.8, "p50": 1.0, "p95": 1.25},
        "noise_0": {"p95": 2.0},
        "noise_1": {"p95": 2.0},
    }
    old = SynthRanges.from_lens_stats(stats)
    assert old.vignette == (1.0, 1.0) and old.blur_ramp == (0.0, 0.0)
    ramps = {"gain_ramp": {"p5": 1.0, "p50": 1.07, "p95": 1.36}, "sharpness_ramp": {"p5": 0.9, "p50": 1.2, "p95": 2.5}}
    new = SynthRanges.from_lens_stats(stats | ramps)
    assert new.vignette == (1.0, 1.36)
    assert new.blur_ramp == (0.0, old.blur_sigma[1])


def test_plain_near_objects_have_one_shade_and_the_default_has_texture():
    one = dataclasses.replace(SAME, near_objects=(1, 1), thin_share=0.0)
    spread = {}
    for share in (0.0, 1.0):
        values = []
        for seed in range(20):
            p = pair(seed, dataclasses.replace(one, plain_share=share))
            inside = cv2.resize((p.kind == 1).astype(np.uint8), (64, 544), interpolation=cv2.INTER_NEAREST) > 0
            inside = cv2.erode(inside.astype(np.uint8), np.ones((5, 5), np.uint8)) > 0
            if inside.sum() > 50:
                values.append(p.input_0[inside].astype(np.float32).std())
        spread[share] = np.median(values)
    assert spread[1.0] < 0.5 * spread[0.0]


def test_the_widest_bar_comes_from_the_ranges():
    from seamnet.synth import _object

    def widest(bar_width: int) -> float:
        best = 0.0
        for seed in range(30):
            _, thin = _object(np.random.default_rng(seed), True, bar_width)
            # The width of a bar at any angle: twice the largest distance from its inside to its edge.
            inside = np.pad((thin > 0.5).astype(np.uint8), 1)
            best = max(best, 2.0 * float(cv2.distanceTransform(inside, cv2.DIST_L2, 5).max()))
        return best

    assert widest(13) < 20
    assert widest(50) > 30


def test_the_new_fields_at_their_defaults_do_not_change_a_pair():
    base = pair(7, SynthRanges())
    same = pair(7, dataclasses.replace(SynthRanges(), plain_share=0.0, bar_width=13, guard_share=0.0, stretch=0.0))
    assert all(np.array_equal(getattr(base, f.name), getattr(same, f.name)) for f in dataclasses.fields(base))


def test_the_guard_band_darkens_each_lens_at_the_side_of_the_other_lens_and_keeps_the_labels():
    plain = dataclasses.replace(SAME, near_objects=(0, 0))
    without, guard = pair(11, plain), pair(11, dataclasses.replace(plain, guard_share=1.0))
    edges = lambda image: (image[:, :6].astype(np.float32).mean(), image[:, -6:].astype(np.float32).mean())
    (left_0, right_0), (open_left_0, open_right_0) = edges(guard.input_0), edges(without.input_0)
    (left_1, right_1), (open_left_1, open_right_1) = edges(guard.input_1), edges(without.input_1)
    assert right_0 / open_right_0 < 0.5 and left_0 / open_left_0 > 0.9
    assert left_1 / open_left_1 < 0.5 and right_1 / open_right_1 > 0.9
    for name in ("flow_f", "flow_b", "seen_f", "seen_b", "kind"):
        assert np.array_equal(getattr(without, name), getattr(guard, name)), name


def test_with_the_guard_band_a_base_from_a_belt_leaves_out_the_dark_columns_of_the_belt():
    dump = flat_dump()
    belts = dump.belts.copy()
    belts[0, 0, :, 135:] = 25  # lens 0 is dark at the side of lens 1, as with the guard
    belts[0, 1, :, :45] = 25
    dump = dataclasses.replace(dump, belts=belts)
    for seed in range(6):
        assert base_from_dump(dump, np.random.default_rng(seed), skip_dark=True).min() > 100
    assert min(base_from_dump(dump, np.random.default_rng(seed)).min() for seed in range(6)) < 50


def _object_spread(p: Pair) -> float:
    """The range (10th to 90th percentile, cells) of u in flow_f on the near cells that lens 1 sees."""
    u = p.flow_f[0][(p.kind == 1) & p.seen_f]
    return float(np.percentile(u, 90) - np.percentile(u, 10)) if u.size > 20 else float("nan")


def test_a_stretched_near_object_has_another_width_in_lens_1_and_labels_that_follow_it():
    one = dataclasses.replace(SAME, near_objects=(1, 1), thin_share=0.0)
    stretched = dataclasses.replace(one, stretch=0.35)
    rigid = [_object_spread(pair(seed, one)) for seed in range(12)]
    bent = [_object_spread(pair(seed, stretched)) for seed in range(12)]
    # One shift for a rigid object; a u that changes across a stretched object.
    assert np.nanmean(bent) > np.nanmean(rigid) + 0.2, (rigid, bent)
    fit, rigid_fit = [0.0, 0.0], [0.0, 0.0]  # flow_f, flow_b
    for seed in range(8):
        p = pair(seed, stretched)
        a = torch.from_numpy(p.input_0).float()[None, None]
        b = torch.from_numpy(p.input_1).float()[None, None]
        # The object cells of each lens: kind 1 in lens 0; a near u (> 1 cell) in flow_b of lens 1.
        for side, (own, other, flow, cells) in enumerate(((a, b, p.flow_f, (p.kind == 1) & p.seen_f), (b, a, p.flow_b, (p.flow_b[0] > 1.0) & p.seen_b))):
            if cells.sum() < 60:
                continue
            one = flow.copy()
            one[0][cells] = flow[0][cells].mean()  # one shift for the whole object
            where = F.interpolate(torch.from_numpy(cells)[None, None].float(), size=(544, 64), mode="nearest") > 0
            for labels, total in ((flow, fit), (one, rigid_fit)):
                pixels = 4.0 * F.interpolate(torch.from_numpy(labels)[None], size=(544, 64), mode="bilinear", align_corners=False)
                total[side] += (own - warp(other, pixels)).abs()[where].mean().item()
        assert -12.0 <= p.flow_f[0].min(), seed
    # The labels follow the width change: better than one shift for each object.
    assert fit[0] < 0.9 * rigid_fit[0] and fit[1] < 0.9 * rigid_fit[1], (fit, rigid_fit)
