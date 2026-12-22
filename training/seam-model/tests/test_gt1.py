import numpy as np
import pytest

from seamnet.gt1 import fit_law, flow_error, match_u, object_mask
from seamnet.synth import procedural_texture

H, W = 3240, 180


def scene(seed: int, u: float = 0.0, rows=slice(1400, 1800), cols=slice(40, 140), gain: float = 1.0):
    """An empty belt (a texture) and the belt with a board of another texture at `rows`, `cols`, moved by `u`
    render pixels (lens 1 sees the board at x + u)."""
    empty = procedural_texture(seed).astype(np.float32)
    board = procedural_texture(seed + 100).astype(np.float32)
    belt = empty.copy()
    x = np.arange(W, dtype=np.float32)
    shifted = np.stack([np.interp(x - u, x, row) for row in board[rows]])
    belt[rows, cols] = shifted[:, cols]
    return empty * gain, belt * gain


def test_the_mask_of_an_object_is_where_the_clip_differs_from_the_empty_clip():
    empty, with_board = scene(1)
    mask = object_mask(with_board, 1.15 * empty)  # another exposure of the empty clip
    truth = np.zeros((H, W), bool)
    truth[1400:1800, 40:140] = True
    assert (mask & truth).sum() > 0.85 * truth.sum()
    assert (mask & ~truth).sum() < 0.02 * truth.sum()


def test_block_matching_finds_the_shift_of_the_board():
    _, belt_0 = scene(2, 0.0)
    _, belt_1 = scene(2, -23.4)
    mask = np.zeros((H, W), bool)
    mask[1450:1750, 70:130] = True
    u, share = match_u(belt_0, belt_1, mask)
    assert abs(u - (-23.4)) < 0.3
    assert share > 0.8


def test_a_flat_board_gives_no_reference():
    flat_0 = np.full((H, W), 120.0, np.float32)
    mask = np.zeros((H, W), bool)
    mask[1450:1750, 70:130] = True
    u, share = match_u(flat_0, flat_0.copy(), mask)
    assert share < 0.1 and np.isnan(u)


def test_the_law_of_the_parallax_is_fitted():
    distances = np.array([0.3, 0.5, 1.0, 2.0])
    k, c = 6.0, 0.4
    fit = fit_law(distances, c - k / distances)
    assert fit["k"] == pytest.approx(k) and fit["c"] == pytest.approx(c) and fit["rms"] < 1e-9
    assert fit_law(distances, c - k / distances + np.array([0.0, 0.5, 0.0, 0.0]))["rms"] > 0.1


def test_the_flow_error_is_the_mean_distance_to_the_reference_on_the_object():
    flows = np.zeros((3, 4, 1080, 60), np.float32)
    flows[:, 0] = -2.0  # L2R u, belt pixels
    mask = np.zeros((H, W), bool)
    mask[1500:1600, 60:120] = True
    # The reference is in render pixels: -9 render pixels = -3 belt pixels.
    assert flow_error(flows, mask, -9.0) == pytest.approx(1.0)
    flows[:, 0, 500:534] = -3.0  # the belt rows of the object (render rows / 3)
    assert flow_error(flows, mask, -9.0) == pytest.approx(0.0)


def test_each_object_gets_the_reference_of_the_law_of_its_lens_state():
    from seamnet.gt1 import references

    law = lambda d, k, c: c - k / d
    rows = [{"clip": f"b{d}{g}", "object": "board", "distance": d, "guard": g, "u": law(d, 6.0 if g else 5.0, 0.3)}
            for d in (0.3, 0.5, 1.0, 2.0) for g in (True, False)]
    rows.append({"clip": "p", "object": "pole", "distance": 0.4, "guard": True, "u": float("nan")})
    fits, reference = references(rows)
    assert fits[True]["k"] == pytest.approx(6.0) and fits[False]["k"] == pytest.approx(5.0)
    assert reference["p"] == pytest.approx(law(0.4, 6.0, 0.3))
    assert reference["b0.5False"] == pytest.approx(law(0.5, 5.0, 0.3))
    # A board without a match does not take part in the fit.
    rows[0]["u"] = float("nan")
    assert references(rows)[0][True]["k"] == pytest.approx(6.0)


def test_a_manifest_gives_the_error_of_each_flow_on_the_boards_and_the_pole():
    from types import SimpleNamespace

    from seamnet.gt1 import measure

    k, c = 6.0, 0.0
    clips = [{"file": "empty", "object": "empty", "guard": True}]
    clips += [{"file": f"board{d}", "object": "board", "distance": d, "guard": True} for d in (0.3, 0.5, 1.0, 2.0)]
    clips += [{"file": "pole", "object": "pole", "distance": 0.5, "guard": True}]

    def dump_of(file, model):
        empty, _ = scene(20)
        if file == "empty":
            belt_0 = belt_1 = empty
        else:
            d = next(x["distance"] for x in clips if x["file"] == file)
            _, belt_0 = scene(20)
            _, belt_1 = scene(20, c - k / d)
        flows = np.zeros((2, 4, 1080, 60), np.float32)
        if model == "exact" and file != "empty":
            d = next(x["distance"] for x in clips if x["file"] == file)
            flows[:, 0] = (c - k / d) / 3
        return SimpleNamespace(belts=np.stack([belt_0, belt_1])[None].round().astype(np.uint8), flows=flows)

    lines = []
    means = measure(clips, {"dis": None, "exact": "exact"}, dump_of, lines.append)
    fits = next(line["fits"] for line in lines if "fits" in line)
    assert fits["True"]["k"] == pytest.approx(k, abs=0.3)
    assert means["exact"] < 0.1
    # Zero flow is wrong by k / d / 3 belt pixels on average over the 5 objects.
    assert means["dis"] == pytest.approx(np.mean([k / d / 3 for d in (0.3, 0.5, 1.0, 2.0, 0.5)]), abs=0.15)


def test_the_area_of_the_manifest_is_the_mask_of_the_object():
    from types import SimpleNamespace

    from seamnet.gt1 import measure

    # The exposure of each clip is other (the wall), and a chair moved: the difference with the empty clip does not
    # find the object, the area of the manifest does.
    clips = [{"file": "empty", "object": "empty", "guard": True}]
    clips += [{"file": f"board{d}", "object": "board", "distance": d, "guard": True, "rows": [1420, 1780],
               "cols": [50, 130]} for d in (0.3, 0.5, 1.0, 2.0)]

    def dump_of(file, model):
        empty, _ = scene(21)
        if file == "empty":
            belt_0 = belt_1 = empty
        else:
            d = next(x["distance"] for x in clips if x["file"] == file)
            _, belt_0 = scene(21, gain=1.3)
            _, belt_1 = scene(21, -6.0 / d, gain=1.3)
            belt_0[2500:3200] = belt_1[2500:3200] = 40.0  # the chair
        flows = np.zeros((2, 4, 1080, 60), np.float32)
        if model == "exact" and file != "empty":
            flows[:, 0] = -6.0 / next(x["distance"] for x in clips if x["file"] == file) / 3
        return SimpleNamespace(belts=np.clip(np.stack([belt_0, belt_1]), 0, 255)[None].round().astype(np.uint8),
                               flows=flows)

    lines = []
    means = measure(clips, {"exact": "exact"}, dump_of, lines.append)
    assert all(line["mask"] == 360 * 80 for line in lines if "mask" in line and "flow" not in line)
    assert means["exact"] < 0.1


def test_block_matching_finds_the_shift_when_one_lens_is_blurrier():
    import cv2

    rng = np.random.default_rng(4)
    fine = cv2.GaussianBlur(rng.uniform(0, 255, (H, W)).astype(np.float32), (0, 0), 1.0)  # print and text
    fine = (fine - fine.mean()) * 4 + 128
    x = np.arange(W, dtype=np.float32)
    belt_1 = np.stack([np.interp(x + 12.6, x, row) for row in fine])  # belt_1(x + u) = belt_0(x), u = -12.6
    belt_1 = cv2.GaussianBlur(belt_1, (0, 0), 2.5)  # the far side of a lens behind its guard
    mask = np.zeros((H, W), bool)
    mask[1450:1750, 70:130] = True
    u, share = match_u(fine, belt_1, mask)
    assert abs(u - (-12.6)) < 0.5
    assert share > 0.5


def test_a_matched_object_takes_its_own_u_and_the_law_is_only_for_an_object_without_a_match():
    from seamnet.gt1 import references

    law = lambda d: 0.3 - 6.0 / d
    rows = [{"clip": f"b{d}", "object": "board", "distance": d, "guard": True, "u": law(d)} for d in (0.3, 0.5, 1.0, 2.0)]
    rows[1]["u"] += 2.0  # the distance of the manifest is not exact
    rows.append({"clip": "p", "object": "pole", "distance": 0.4, "guard": True, "u": -14.0})
    rows.append({"clip": "q", "object": "pole", "distance": 0.4, "guard": True, "u": float("nan")})
    fits, reference = references(rows)
    assert reference["b0.5"] == pytest.approx(law(0.5) + 2.0)
    assert reference["p"] == pytest.approx(-14.0)
    assert reference["q"] == pytest.approx(fits[True]["c"] - fits[True]["k"] / 0.4)
