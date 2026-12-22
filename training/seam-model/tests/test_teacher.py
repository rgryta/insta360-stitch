import json

import numpy as np

from seamnet.teacher import agreement, label_dump, load_labels
from seamnet.dumps import load_dump
from tests.test_dumps import make_dump


def flows(u_f: float, u_b: float, n: int = 1) -> tuple[np.ndarray, np.ndarray]:
    flow_f, flow_b = np.zeros((n, 2, 136, 16), np.float32), np.zeros((n, 2, 136, 16), np.float32)
    flow_f[:, 0], flow_b[:, 0] = u_f, u_b
    return flow_f, flow_b


def test_cells_whose_forward_and_backward_flows_agree_are_seen():
    seen_f, seen_b = agreement(*flows(-2.0, 2.0))
    assert seen_f[0, :, 2:].all() and not seen_f[0, :, :2].any()  # the target of columns 0 and 1 is outside
    assert seen_b[0, :, :14].all() and not seen_b[0, :, 14:].any()


def test_cells_whose_flows_do_not_agree_are_not_seen():
    seen_f, seen_b = agreement(*flows(-2.0, 3.0))
    assert not seen_f.any() and not seen_b.any()


class FakeSession:
    """A slot network that gives its outputs in the order flow_b, flow_f (as some files do)."""

    def __init__(self):
        self.feeds = []

    def get_outputs(self):
        return [type("Output", (), {"name": name}) for name in ("flow_b", "flow_f")]

    def run(self, names, feeds):
        self.feeds.append(feeds)
        names = names or ["flow_b", "flow_f"]
        grey = float(feeds["input_0"][0, 0, 0, 0])
        value = {"flow_f": np.full((1, 2, 136, 16), -grey, np.float32), "flow_b": np.full((1, 2, 136, 16), grey, np.float32)}
        return [value[name] for name in names]


def test_a_dump_is_labelled_frame_by_frame_with_the_inputs_of_the_slot(tmp_path):
    path = make_dump(tmp_path, "a", n=3)
    inputs = np.zeros((3, 2, 544, 64), np.uint8)
    inputs[:, 0] = np.arange(3)[:, None, None] + 7
    np.save(path / "inputs.npy", inputs)
    np.save(path / "masks.npy", np.full((2, 544, 64), 255, np.uint8))
    session = FakeSession()
    labels = label_dump(session, load_dump(path))
    assert labels.shape == (3, 2, 2, 136, 16) and labels.dtype == np.float32
    assert [float(labels[k, 0, 0, 0, 0]) for k in range(3)] == [-7.0, -8.0, -9.0]  # flow_f first, by name
    assert [float(labels[k, 1, 0, 0, 0]) for k in range(3)] == [7.0, 8.0, 9.0]
    feed = session.feeds[1]
    assert feed["input_0"].shape == (1, 3, 544, 64) and feed["input_0"].dtype == np.float32
    assert (feed["input_0"] == 8.0).all() and (feed["mask_1"] == 1.0).all() and feed["mask_1"].shape == (1, 1, 544, 64)


def test_the_labels_of_the_dumps_load_in_the_order_of_the_dumps(tmp_path):
    dumps = []
    for clip, n, u in (("a", 2, 1.0), ("b", 3, 2.0)):
        dumps.append(load_dump(make_dump(tmp_path / "data", clip, n=n)))
        (tmp_path / "labels" / clip).mkdir(parents=True)
        np.save(tmp_path / "labels" / clip / "teacher.npy", np.stack(flows(-u, u, n), 1))
    labels = load_labels(tmp_path / "labels", dumps)
    assert labels["flow_f"].shape == (5, 2, 136, 16) and labels["seen_f"].dtype.is_floating_point is False
    assert labels["flow_f"][:, 0, 0, 8].tolist() == [-1.0, -1.0, -2.0, -2.0, -2.0]


def test_a_dump_without_labels_is_an_error_that_names_it(tmp_path):
    import pytest

    dump = load_dump(make_dump(tmp_path / "data", "a", n=2))
    with pytest.raises(FileNotFoundError, match="a"):
        load_labels(tmp_path / "labels", [dump])
