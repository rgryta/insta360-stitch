import struct
from pathlib import Path

import numpy as np
import pytest
import torch

import pairs
from model import FringeNet, lamp, load, only_thin, reference, weights
from score import score
from train import train

LIBRARY = Path(__file__).parents[2]


def library_net(path):
    """The network of the library, as a file of the training."""
    values = np.fromfile(LIBRARY / "crates/insta360-stitch/models/defringe.bin", "<f4")
    state = FringeNet().state_dict()
    parts = np.split(values, np.cumsum([value.numel() for value in state.values()]))
    assert len(parts[-1]) == 0
    torch.save({k: torch.from_numpy(p.copy()).reshape(v.shape) for (k, v), p in zip(state.items(), parts)}, path)
    return path


def test_the_reference_of_the_library_comes_from_its_weights(tmp_path):
    net = load(library_net(tmp_path / "net.pt"), panorama=True)
    expected = np.fromfile(LIBRARY / "tests/fixtures/defringe.bin", "<f4").reshape(4, 16, 32)
    assert np.abs(reference(net) - expected).max() < 0.01
    assert (weights(net) == np.fromfile(LIBRARY / "crates/insta360-stitch/models/defringe.bin", "<f4")).all()


def test_the_rule_keeps_a_wide_blue_area():
    u, blue = np.full((32, 64), 128, np.float32), np.zeros((32, 64), np.float32)
    blue[:, 10:13] = blue[:, 30:54] = 1
    du, dv = only_thin(u + 42 * blue, -20 * blue, -20 * blue)
    assert du[16, 11] < -19 and dv[16, 11] < -15
    assert abs(du[16, 42]) < 0.1 and abs(dv[16, 42]) < 0.1


def record(number, payload):
    return payload + struct.pack("<HI", number, len(payload))


def insv(fields):
    trailer = bytearray(record(0x300, bytes(30)) + record(0x101, fields) + bytes(72))
    struct.pack_into("<I", trailer, len(trailer) - 40, len(trailer))
    trailer[-32:] = pairs.MAGIC
    return b"the video" + bytes(trailer)


def test_a_copy_has_the_other_value_of_field_156_and_the_file_does_not_change(tmp_path):
    source, output = tmp_path / "in.insv", tmp_path / "out.insv"
    # Field 2 (text), field 156 = 2, field 26 = 5.
    data = insv(b"\x12\x02X5" + b"\xe0\x09\x02" + b"\xd0\x01\x05")
    source.write_bytes(data)
    pairs.copy(source, output)
    assert source.read_bytes() == data
    assert output.read_bytes() == data.replace(b"\xe0\x09\x02", b"\xe0\x09\x01")
    source.write_bytes(insv(b"\x12\x02X4"))
    with pytest.raises(ValueError, match="156"):
        pairs.copy(source, output)


def exports(blue):
    """Two exports of 2 frames in 10 bits: lamps with a blue rim, and the same without a part of the blue."""
    frame = np.tile(lamp(), (1, 8, 4))
    rim = (frame[1] > 150) & (frame[2] > 130)
    off = np.stack([frame, frame])
    on = off.copy()
    on[:, 1] -= blue * rim
    return [(a * 4).astype(np.uint16) for a in (off, on)]


def test_the_training_learns_the_change_and_the_score_shows_it(tmp_path):
    pairs.save(tmp_path, "fringes", *exports(30))
    pairs.save(tmp_path, "clean", *exports(0))
    assert np.load(tmp_path / "fringes-filtered.npy").all()
    assert not np.load(tmp_path / "clean-filtered.npy").any()
    torch.set_num_threads(2)
    left, _ = score(FringeNet().eval(), tmp_path, "fringes")
    assert left == pytest.approx(1)
    net = train(tmp_path, {"fringes": 1.0}, steps=60).eval()
    left, _ = score(net, tmp_path, "fringes")
    assert left < 0.7
