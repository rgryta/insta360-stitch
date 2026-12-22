"""The export of the network to the ONNX file of the seam-model slot, and its checks."""

from pathlib import Path

import numpy as np
import onnx
import onnxruntime
import torch

from .contract import IN_H, IN_W, INPUT_NAMES, OUT_H, OUT_W, OUTPUT_NAMES
from .model import SeamNet


def allowed_ops() -> frozenset[str]:
    """The operators that the library (tract 0.23) loads and runs for this network."""
    return frozenset(
        ["Conv", "Relu", "Add", "Mul", "Sub", "Concat", "Slice", "Pad", "ReduceSum", "ReduceMean", "Softmax"]
        + ["Resize", "Transpose", "Reshape"]
        # Not in the first list of the design: the unit length of the features, constants, and the Identity
        # that the exporter writes for two parameters with equal values.
        + ["Sqrt", "Div", "Constant", "Identity"]
    )


def _shapes() -> dict[str, list[int]]:
    shapes = {name: [1, 3 if name.startswith("input") else 1, IN_H, IN_W] for name in INPUT_NAMES}
    shapes.update({name: [1, 2, OUT_H, OUT_W] for name in OUTPUT_NAMES})
    return shapes


def export_onnx(model: SeamNet, path: Path) -> None:
    """Writes the ONNX file for the slot (opset 17, fixed batch 1, the six names of the contract, all data in
    the file) and checks it: the names, types and shapes, the operator list, and that ONNX Runtime gives the
    PyTorch output (max difference 1e-4) on a random input. A failed check is a ValueError."""
    path = Path(path)
    model = model.eval().cpu()
    g = torch.Generator().manual_seed(0)
    shapes = _shapes()
    inputs = tuple(
        torch.rand(shapes[n], generator=g) * (255.0 if n.startswith("input") else 1.0) for n in INPUT_NAMES
    )
    torch.onnx.export(
        model,
        inputs,
        str(path),
        input_names=list(INPUT_NAMES),
        output_names=list(OUTPUT_NAMES),
        opset_version=17,
        dynamo=False,
        external_data=False,
    )
    proto = onnx.load(str(path))
    onnx.checker.check_model(proto)
    graph = proto.graph
    found = {}
    for value in [*graph.input, *graph.output]:
        tensor = value.type.tensor_type
        if tensor.elem_type != onnx.TensorProto.FLOAT:
            raise ValueError(f"{value.name} is not float32")
        found[value.name] = [d.dim_value for d in tensor.shape.dim]
    if found != shapes:
        wrong = {n: (found.get(n), s) for n, s in shapes.items() if found.get(n) != s}
        raise ValueError(f"the file does not have the tensors of the contract (found, necessary): {wrong}")
    if any(t.external_data for t in graph.initializer):
        raise ValueError("the file has external data")
    used = {node.op_type for node in graph.node}
    if not used <= allowed_ops():
        raise ValueError(f"operators that are not permitted: {sorted(used - allowed_ops())}")
    with torch.no_grad():
        expected = model(*inputs)
    session = onnxruntime.InferenceSession(str(path), providers=["CPUExecutionProvider"])
    got = session.run(list(OUTPUT_NAMES), {n: t.numpy() for n, t in zip(INPUT_NAMES, inputs)})
    for name, e, g_ in zip(OUTPUT_NAMES, expected, got):
        difference = float(np.abs(e.numpy() - g_).max())
        if not difference < 1e-4:
            raise ValueError(f"{name}: ONNX Runtime and PyTorch differ by {difference}")


if __name__ == "__main__":
    import sys

    from .train import load

    if len(sys.argv) != 3:
        sys.exit("usage: python -m seamnet.export <checkpoint.pt> <out.onnx>")
    export_onnx(load(Path(sys.argv[1])).eval(), Path(sys.argv[2]))
    print(f"wrote {sys.argv[2]}")
