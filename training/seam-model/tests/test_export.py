import numpy as np
import onnx
import onnxruntime
import pytest
import torch

from seamnet.export import allowed_ops, export_onnx
from seamnet.model import SeamNet, SeamNetConfig
from tests.test_model import random_inputs


@pytest.fixture(scope="module")
def exported(tmp_path_factory):
    torch.manual_seed(0)
    model = SeamNet().eval()
    path = tmp_path_factory.mktemp("export") / "seam.onnx"
    export_onnx(model, path)
    return model, path


def test_the_export_has_the_names_and_shapes_of_the_contract(exported):
    graph = onnx.load(exported[1]).graph
    shape = lambda value: [d.dim_value for d in value.type.tensor_type.shape.dim]
    assert {i.name: shape(i) for i in graph.input} == {
        "input_0": [1, 3, 544, 64],
        "input_1": [1, 3, 544, 64],
        "mask_0": [1, 1, 544, 64],
        "mask_1": [1, 1, 544, 64],
    }
    assert {o.name: shape(o) for o in graph.output} == {"flow_f": [1, 2, 136, 16], "flow_b": [1, 2, 136, 16]}
    float32 = onnx.TensorProto.FLOAT
    assert all(v.type.tensor_type.elem_type == float32 for v in [*graph.input, *graph.output])
    # All the data is in the file.
    assert all(not t.external_data for t in graph.initializer)


def test_the_export_uses_only_the_allowed_operators(exported):
    used = {node.op_type for node in onnx.load(exported[1]).graph.node}
    assert used <= allowed_ops(), used - allowed_ops()


def test_onnxruntime_agrees_with_pytorch(exported):
    model, path = exported
    inputs = random_inputs(seed=7)
    with torch.no_grad():
        expected = model(*inputs)
    session = onnxruntime.InferenceSession(str(path), providers=["CPUExecutionProvider"])
    names = ("input_0", "input_1", "mask_0", "mask_1")
    got = session.run(["flow_f", "flow_b"], {n: t.numpy() for n, t in zip(names, inputs)})
    for e, g in zip(expected, got):
        assert np.abs(e.numpy() - g).max() < 1e-4


def test_the_file_is_8_mb_or_less(exported):
    assert exported[1].stat().st_size <= 8 * 1024 * 1024


def test_the_export_refuses_a_model_that_breaks_the_contract(tmp_path):
    class Wrong(SeamNet):
        def forward(self, *inputs):
            f, b = super().forward(*inputs)
            return f[:, :1], b  # flow_f without v

    with pytest.raises(ValueError, match="flow_f"):
        export_onnx(Wrong().eval(), tmp_path / "wrong.onnx")


def test_the_export_command_reads_a_checkpoint_of_the_training(tmp_path, monkeypatch):
    import runpy
    import sys

    from seamnet.train import save

    save(tmp_path / "c.pt", SeamNet(SeamNetConfig(channels=8, shifts_near=8, aggregation_layers=2, trunk=16, context=4)), 1)
    monkeypatch.setattr(sys, "argv", ["export", str(tmp_path / "c.pt"), str(tmp_path / "c.onnx")])
    runpy.run_module("seamnet.export", run_name="__main__")
    assert (tmp_path / "c.onnx").stat().st_size > 10_000
