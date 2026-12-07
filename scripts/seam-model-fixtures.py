# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy", "onnx", "opencv-python-headless"]
# ///
"""Makes the fixtures of the seam model tests in tests/fixtures/seam-model. Run: uv run scripts/seam-model-fixtures.py

It reads no file. It makes:
- opencv.txt: the results of the three OpenCV resizes on synthetic images (the tests make the same images);
- ok.onnx: a small network with the contract of docs/seam-model.md, and files that break one rule each.
"""

from pathlib import Path

import cv2
import numpy as np
import onnx
from onnx import TensorProto, helper

OUT = Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "seam-model"


def fnv1a64(data: bytes) -> int:
    h = 0xCBF29CE484222325
    for b in data:
        h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def opencv_numbers() -> str:
    # The CPU path without IPP is the same on each machine for 8-bit images.
    cv2.ipp.setUseIPP(False)
    cv2.ocl.setUseOpenCL(False)
    y, x = np.mgrid[0:3240, 0:180].astype(np.int64)
    render = ((x * x * 7 + y * 13 + (x * y) % 251 + (y * y) // 17) % 256).astype(np.uint8)
    area = cv2.resize(render, (64, 544), interpolation=cv2.INTER_AREA)
    y, x = np.mgrid[0:1080, 0:60].astype(np.int64)
    mask = np.where(((x + y // 40) % 23 < 15) & (x >= 3), 255, 0).astype(np.uint8)
    small = cv2.resize(mask, (64, 544), interpolation=cv2.INTER_LINEAR)
    y, x = np.mgrid[0:136, 0:16].astype(np.int64)
    flow = np.stack(
        [((x * 31 + y * 17) % 97) / 8.0 - 6.0, ((x * 5 + y * 3) % 29) * 0.25 - 3.5], axis=2
    ).astype(np.float32)
    large = cv2.resize(flow, (60, 1080), interpolation=cv2.INTER_LINEAR)
    samples = " ".join(f"{v:.9g}" for v in large.reshape(-1)[::97])
    return (
        f"area {fnv1a64(area.tobytes()):016x}\n"
        f"mask {fnv1a64(small.tobytes()):016x}\n"
        f"flow {samples}\n"
    )


def network(variant: str) -> onnx.ModelProto:
    """flow_f = (0.01 pool(input_0), 0.5 pool(mask_1)); flow_b = (-0.02 pool(input_1), 0.25 pool(mask_0))."""
    names = {n: n for n in ["input_0", "input_1", "mask_0", "mask_1"]}
    if variant == "missing-name":
        names["mask_1"] = "mask1"
    pool = 8 if variant == "wrong-output" else 4

    batch = "N" if variant == "named-dims" else 1

    def value(name, channels, rows=544, dtype=TensorProto.FLOAT):
        return helper.make_tensor_value_info(names[name], dtype, [batch, channels, rows, 64])

    inputs = [
        value(
            "input_0",
            3,
            272 if variant == "wrong-shape" else 544,
            TensorProto.DOUBLE if variant == "wrong-type" else TensorProto.FLOAT,
        ),
        value("input_1", 3),
        value("mask_0", 1),
        value("mask_1", 1),
    ]
    factors = {"k_fu": 0.01, "k_fv": 0.5, "k_bu": -0.02, "k_bv": 0.25, "zero": 0.0}
    if variant == "large":
        factors["k_fu"] = 1e30
    if variant == "negative-flow":
        factors["k_fu"] = -0.05
    initializers = [helper.make_tensor(n, TensorProto.FLOAT, [], [v]) for n, v in factors.items()]
    if variant == "external-data":
        k = initializers[0]
        k.ClearField("float_data")
        k.data_location = TensorProto.EXTERNAL
        entry = k.external_data.add()
        entry.key, entry.value = "location", "weights.bin"
    if variant == "huge-tensor":
        # The number of elements overflows 64 bits to 4: more elements than the file has bytes.
        k = initializers[0]
        k.ClearField("float_data")
        k.dims[:] = [2**62 + 1, 4]
        k.raw_data = bytes(16)
    nodes = []

    def pooled(source, out, strip):
        attrs = {"kernel_shape": [pool, pool], "strides": [pool, pool]}
        if strip:
            nodes.append(helper.make_node("AveragePool", [names[source]], [out + "_3"], **attrs))
            nodes.append(helper.make_node("ReduceMean", [out + "_3"], [out], axes=[1], keepdims=1))
        else:
            nodes.append(helper.make_node("AveragePool", [names[source]], [out], **attrs))

    pooled("input_0", "p_fu", True)
    pooled("mask_1", "p_fv", False)
    pooled("input_1", "p_bu", True)
    pooled("mask_0", "p_bv", False)
    if variant == "nan":
        nodes.append(helper.make_node("Div", ["p_fu", "zero"], ["fu"]))
    else:
        nodes.append(helper.make_node("Mul", ["p_fu", "k_fu"], ["fu"]))
    nodes.append(helper.make_node("Mul", ["p_fv", "k_fv"], ["fv"]))
    nodes.append(helper.make_node("Mul", ["p_bu", "k_bu"], ["bu"]))
    nodes.append(helper.make_node("Mul", ["p_bv", "k_bv"], ["bv"]))
    first = "fu"
    if variant == "extra-input":
        inputs.append(helper.make_tensor_value_info("extra", TensorProto.FLOAT, [1, 1, 136, 16]))
        nodes.append(helper.make_node("Add", ["fu", "extra"], ["fu_extra"]))
        first = "fu_extra"
    if variant == "initializer-inputs":
        # An old exporter also lists each initializer as an input.
        inputs += [helper.make_tensor_value_info(n, TensorProto.FLOAT, []) for n in factors]
    nodes.append(helper.make_node("Concat", [first, "fv"], ["flow_f"], axis=1))
    nodes.append(helper.make_node("Concat", ["bu", "bv"], ["flow_b"], axis=1))
    shape = [batch, 2, 544 // pool, 64 // pool]
    # The file does not have the order of the contract: the library must find each tensor by its name.
    inputs.reverse()
    outputs = [helper.make_tensor_value_info(n, TensorProto.FLOAT, shape) for n in ["flow_b", "flow_f"]]
    graph = helper.make_graph(nodes, "seam-model-fixture", inputs, outputs, initializers)
    model = helper.make_model(
        graph, producer_name="insta360-stitch", opset_imports=[helper.make_opsetid("", 13)]
    )
    model.ir_version = 8
    return model


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "opencv.txt").write_text(opencv_numbers(), newline="\n")
    for variant in [
        "ok",
        "missing-name",
        "extra-input",
        "wrong-shape",
        "wrong-output",
        "wrong-type",
        "nan",
        "large",
        "negative-flow",
        "named-dims",
        "external-data",
        "huge-tensor",
        "initializer-inputs",
    ]:
        (OUT / f"{variant}.onnx").write_bytes(network(variant).SerializeToString())
    print(f"OpenCV {cv2.__version__}, onnx {onnx.__version__}: wrote {OUT}")


if __name__ == "__main__":
    main()
