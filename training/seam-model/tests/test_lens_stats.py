import cv2
import numpy as np

from seamnet.dumps import Dump
from seamnet.lens_stats import lens_stats, pair_stats


def texture(seed: int, shape=(600, 180)) -> np.ndarray:
    """A smooth texture of 40 to 200 grey levels, as float32."""
    rng = np.random.default_rng(seed)
    image = cv2.GaussianBlur(rng.random(shape, dtype=np.float32), (0, 0), 2.0)
    image = (image - image.min()) / (image.max() - image.min())
    return 40.0 + 160.0 * image


def test_a_gain_of_1_2_gives_a_gain_ratio_of_1_2():
    a = texture(1)
    stats = pair_stats(a, 1.2 * a, np.ones(a.shape, bool))
    assert abs(stats["gain"] - 1.2) < 0.02 * 1.2


def test_a_blurred_lens_has_a_sharpness_ratio_below_1():
    a = texture(2)
    stats = pair_stats(a, cv2.GaussianBlur(a, (0, 0), 1.5), np.ones(a.shape, bool))
    assert stats["sharpness"] < 0.8
    assert abs(pair_stats(a, a, np.ones(a.shape, bool))["sharpness"] - 1.0) < 1e-6


def test_the_noise_of_each_lens_is_its_sigma():
    rng = np.random.default_rng(3)
    flat = np.full((600, 180), 100.0, np.float32)
    noisy = lambda sigma: flat + rng.normal(0.0, sigma, flat.shape).astype(np.float32)
    stats = pair_stats(noisy(2.0), noisy(5.0), np.ones(flat.shape, bool))
    assert abs(stats["noise_0"] - 2.0) < 0.3 and abs(stats["noise_1"] - 5.0) < 0.75
    # The texture of a sharp image without noise is not noise.
    assert pair_stats(texture(4), texture(4), np.ones((600, 180), bool))["noise_0"] < 0.5


def test_only_the_pixels_of_the_mask_count():
    a = texture(5)
    b = 1.2 * a
    b[:, 90:] = 0.0  # lens 1 does not see the right half
    mask = np.zeros(a.shape, bool)
    mask[:, :90] = True
    assert abs(pair_stats(a, b, mask)["gain"] - 1.2) < 0.03


def test_the_statistics_of_dumps_are_percentiles_over_the_frames(tmp_path):
    base = np.stack([cv2.resize(texture(k), (180, 3240)) for k in range(4)])
    gains = np.array([0.9, 1.0, 1.1, 1.2], np.float32)
    belts = np.stack([base, base * gains[:, None, None]], 1).round().astype(np.uint8)
    dump = Dump(
        path=tmp_path,
        clip="a.insv",
        guard=True,
        frames=np.arange(4),
        inputs=np.zeros((4, 2, 544, 64), np.uint8),
        masks=np.full((2, 544, 64), 255, np.uint8),
        belt_masks=np.full((2, 1080, 60), 255, np.uint8),
        belts=belts,
        belt_frames=np.arange(4),
        flows=None,
    )
    stats = lens_stats([dump])
    assert stats["frames"] == 4
    assert set(stats["gain"]) == {"p5", "p50", "p95"}
    assert abs(stats["gain"]["p50"] - 1.05) < 0.02
    assert stats["gain"]["p5"] < 0.95 and stats["gain"]["p95"] > 1.15
    assert set(stats) == {"frames", "gain", "sharpness", "noise_0", "noise_1", "gain_ramp", "sharpness_ramp"}
    # A dump without belts gives no frame.
    assert lens_stats([Dump(**{**dump.__dict__, "belts": None, "belt_frames": None})])["frames"] == 0


def dump_of(tmp_path, belts: np.ndarray) -> Dump:
    count = len(belts)
    return Dump(
        path=tmp_path,
        clip="a.insv",
        guard=True,
        frames=np.arange(count),
        inputs=np.zeros((count, 2, 544, 64), np.uint8),
        masks=np.full((2, 544, 64), 255, np.uint8),
        belt_masks=np.full((2, 1080, 60), 255, np.uint8),
        belts=belts,
        belt_frames=np.arange(count),
        flows=None,
    )


def test_a_brightness_ramp_across_the_seam_gives_its_ratio_over_the_belt_width(tmp_path):
    base = cv2.resize(texture(6), (180, 3240))
    ramp = np.linspace(0.9, 1.1, 180, dtype=np.float32)
    belts = np.stack([base, base * ramp])[None].round().astype(np.uint8)
    stats = lens_stats([dump_of(tmp_path, belts)])
    assert abs(stats["gain_ramp"]["p50"] - 1.1 / 0.9) < 0.03
    flat = np.stack([base, base])[None].round().astype(np.uint8)
    assert abs(lens_stats([dump_of(tmp_path, flat)])["gain_ramp"]["p50"] - 1.0) < 0.01


def test_a_lens_that_is_blurred_toward_the_other_side_has_a_sharpness_ramp_above_1(tmp_path):
    base = cv2.resize(texture(7), (180, 3240))
    weight = np.linspace(0.0, 1.0, 180, dtype=np.float32)
    blurred = base * (1 - weight) + cv2.GaussianBlur(base, (0, 0), 1.5) * weight
    belts = np.stack([blurred, base])[None].round().astype(np.uint8)
    assert lens_stats([dump_of(tmp_path, belts)])["sharpness_ramp"]["p50"] > 1.5


def test_a_narrow_overlap_gives_no_ramp(tmp_path):
    base = cv2.resize(texture(8), (180, 3240))
    belts = np.stack([base, base * np.linspace(0.9, 1.1, 180, dtype=np.float32)])[None].round().astype(np.uint8)
    dump = dump_of(tmp_path, belts)
    narrow = dump.belt_masks.copy()
    narrow[:, :, :20] = 0
    narrow[:, :, 40:] = 0  # 20 of 60 columns: the ramp would be an extrapolation of 9 times its width
    stats = lens_stats([Dump(**{**dump.__dict__, "belt_masks": narrow})])
    assert stats["frames"] == 1 and stats["gain_ramp"] is None
