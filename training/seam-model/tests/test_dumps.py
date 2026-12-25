import json
from pathlib import Path

import numpy as np
import pytest

from seamnet.dumps import load_dump, load_split


def make_dump(root: Path, clip: str, n: int = 3, belts: int = 0, flows: bool = False, wrong: dict = {}) -> Path:
    """A dump folder as `insta360-stitch seam-dump` writes it. `wrong` replaces the shape of an array."""
    path = root / clip
    path.mkdir(parents=True)
    arrays = {
        "inputs": (np.uint8, (n, 2, 544, 64)),
        "masks": (np.uint8, (2, 544, 64)),
        "belt_masks": (np.uint8, (2, 1080, 60)),
    }
    if belts:
        arrays["belts"] = (np.uint8, (belts, 2, 3240, 180))
    if flows:
        arrays["flows"] = (np.float32, (n, 4, 1080, 60))
    for name, (dtype, shape) in arrays.items():
        np.save(path / f"{name}.npy", np.zeros(wrong.get(name, shape), dtype))
    meta = {
        "clip": f"{clip}.insv",
        "lens_size": 2880,
        "fps": 24.0,
        "frames": [5 * k for k in range(n)],
        "belt_frames": [20 * k for k in range(belts)],
        "guard": True,
        "flow_source": "dis" if flows else None,
        "flow_ms": 60.0 if flows else None,
    }
    (path / "meta.json").write_text(json.dumps(meta))
    return path


def test_a_dump_has_the_shapes_and_types_of_the_dump_tool(tmp_path):
    dump = load_dump(make_dump(tmp_path, "a", n=3, belts=2, flows=True))
    assert dump.clip == "a.insv" and dump.guard is True
    assert dump.frames.tolist() == [0, 5, 10] and dump.belt_frames.tolist() == [0, 20]
    assert (dump.inputs.dtype, dump.inputs.shape) == (np.uint8, (3, 2, 544, 64))
    assert (dump.masks.dtype, dump.masks.shape) == (np.uint8, (2, 544, 64))
    assert (dump.belt_masks.dtype, dump.belt_masks.shape) == (np.uint8, (2, 1080, 60))
    assert (dump.belts.dtype, dump.belts.shape) == (np.uint8, (2, 2, 3240, 180))
    assert (dump.flows.dtype, dump.flows.shape) == (np.float32, (3, 4, 1080, 60))
    # The large arrays stay on the disk.
    assert isinstance(dump.inputs, np.memmap) and isinstance(dump.belts, np.memmap)


def test_a_dump_without_belts_and_flows_has_none(tmp_path):
    dump = load_dump(make_dump(tmp_path, "a"))
    assert dump.belts is None and dump.belt_frames is None and dump.flows is None


@pytest.mark.parametrize(
    "name, shape",
    [("inputs", (3, 2, 544, 32)), ("masks", (2, 544, 32)), ("flows", (2, 4, 1080, 60)), ("belts", (1, 2, 3240, 180))],
)
def test_a_wrong_shape_is_an_error_that_names_the_file(tmp_path, name, shape):
    path = make_dump(tmp_path, "a", n=3, belts=2, flows=True, wrong={name: shape})
    with pytest.raises(ValueError, match=f"{name}.npy"):
        load_dump(path)


def test_the_flows_of_a_model_are_those_that_the_stitch_reads(tmp_path):
    # With a model, the stitch reads the flow columns 18 to 41: another belt column takes the nearest of them.
    path = make_dump(tmp_path, "a", n=2, flows=True)
    flows = np.zeros((2, 4, 1080, 60), np.float32)
    flows[...] = np.arange(60)
    np.save(path / "flows.npy", flows)
    assert np.array_equal(load_dump(path).flows, flows)  # the DIS flow: all columns
    meta = json.loads((path / "meta.json").read_text())
    (path / "meta.json").write_text(json.dumps(meta | {"flow_source": "model"}))
    read = load_dump(path).flows
    assert read[1, 3, 1079].tolist() == [18.0] * 18 + list(range(18, 42)) + [41.0] * 18


SPLITS = """
[occasion.garden]
part = "train"
clips = ["a.insv", "b.insv"]

[occasion.street]
part = "select"
clips = ["c.insv"]

[occasion.flat]
part = "report"
clips = ["e.insv"]
"""


def test_a_split_gives_only_the_dumps_of_its_part(tmp_path):
    for clip in "abce":
        make_dump(tmp_path / "data", clip)
    splits = tmp_path / "splits.toml"
    splits.write_text(SPLITS)
    assert [d.clip for d in load_split(splits, tmp_path / "data", "train")] == ["a.insv", "b.insv"]
    assert [d.clip for d in load_split(splits, tmp_path / "data", "select")] == ["c.insv"]
    assert [d.clip for d in load_split(splits, tmp_path / "data", "report")] == ["e.insv"]
    # The old name of the two parts that are not for training is not a part.
    for part in ("test", "held_out"):
        with pytest.raises(ValueError, match="part"):
            load_split(splits, tmp_path / "data", part)


def test_a_dump_of_a_clip_that_is_in_no_occasion_is_an_error(tmp_path):
    for clip in "abcd":
        make_dump(tmp_path / "data", clip)
    splits = tmp_path / "splits.toml"
    splits.write_text(SPLITS)
    with pytest.raises(ValueError, match="d.insv"):
        load_split(splits, tmp_path / "data", "train")


def test_a_clip_in_two_occasions_is_an_error(tmp_path):
    make_dump(tmp_path / "data", "a")
    splits = tmp_path / "splits.toml"
    splits.write_text(SPLITS.replace('"c.insv"', '"c.insv", "a.insv"'))
    with pytest.raises(ValueError, match="a.insv"):
        load_split(splits, tmp_path / "data", "train")


def test_an_occasion_with_an_unknown_part_is_an_error(tmp_path):
    make_dump(tmp_path / "data", "a")
    splits = tmp_path / "splits.toml"
    splits.write_text(SPLITS.replace('"select"', '"held_out"'))
    with pytest.raises(ValueError, match="street"):
        load_split(splits, tmp_path / "data", "train")
