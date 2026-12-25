"""The sizes and names of the seam-model slot of insta360-stitch (docs/seam-model.md)."""

IN_W, IN_H = 64, 544  # network input
OUT_W, OUT_H = 16, 136  # network output
BELT_W, BELT_H = 60, 1080  # belt of the library
RENDER_W, RENDER_H = 180, 3240  # the belt before its reduction
CELL = 4  # input pixels for each output cell
FLOW_COLS = (18, 41)  # the first and last flow column that the stitch reads with a model (`Geometry::EXPANDED`)
INPUT_NAMES = ("input_0", "input_1", "mask_0", "mask_1")
OUTPUT_NAMES = ("flow_f", "flow_b")
