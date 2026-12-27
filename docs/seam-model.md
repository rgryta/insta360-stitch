# Seam model

Insta360 Studio makes the seam flow of a video with a small neural network. This library has a slot for such a
network, and it has a network of its own for the slot (see [The network of this project](#the-network-of-this-project)).
The library uses the network for the seam flow of each video frame, in place of the DIS flow. The DIS flow stays the
default. You can also supply a network of your own as an ONNX file.

- CLI: `insta360-stitch video --seam-model builtin in.insv out.mp4` for the network of this project, or
  `--seam-model model.onnx` for your own file (see [CLI](cli.md#seam-flow)).
- Rust: the feature `seam-model`, `SeamModel::builtin`, `SeamModel::open` and `FrameStitcher::with_seam_model` (see
  [Library](library.md)).
- Node.js and Python: the option `seamModel` / `seam_model` of the video stitcher, with `builtin` or the path of your own
  file (see [Library](library.md#video)).

## The network of this project

The library contains one network for the slot (`crates/insta360-stitch/models/seamnet-d.onnx`, 0.8 MB, 178 000
parameters, the same licence as the code). It obeys the contract below.
The [training code](../training/seam-model/README.md) and the [model card](../training/seam-model/MODEL_CARD.md) are
in this repository. The clips are not.

- It was trained only on clips from an X5 of the project owner and on synthetic pairs made from these clips. It was
  not trained on the network of Insta360 Studio or on its output.
- It is not the default, because the measurements do not agree on which flow is better:

| Measurement | DIS flow | This network | This network and `--seam-mix` |
|---|---|---|---|
| Seam tiles with more than 1 pixel of difference from the Insta360 Studio export (lower is better) | 61% | 45% | not measured |
| Mean error from the shift that block matching finds at the seam, in strip pixels (lower is better) | 1.12 | 2.26 | 0.81 |
| Change of the flow from frame to frame, in strip pixels (lower is better) | 0.46 | 0.16 | 0.33 |

- We measured the first row before a small change in the strips of a video (at most one lens pixel, see
  [Cameras](cameras.md)).
- The network flow is near the Studio export and it is stable from frame to frame. On objects near the camera (less
  than approximately 1 m), the DIS flow is better. `--seam-mix` uses the DIS flow there.
- The block matching works similarly to the DIS flow. Thus, the second row possibly favours the DIS flow.
- In side-by-side videos, the difference between the three flows is small.

## What file fits the slot

The slot has the interface of the network that Insta360 Studio uses for the seam flow of a video. Thus, two types of
file fit:

- A network that you train for this interface.
- The network of your own Insta360 Studio installation, after you convert it to ONNX. This conversion is your own
  work and your own responsibility. This project does not supply that network, and it does not supply the steps or
  the tools to get it.

The network of this project is also a file of the first type.

## The contract of the file

All tensors are 32-bit floats. The layout is NCHW (batch, channel, row, column).

| Name | Direction | Shape | Contents |
|---|---|---|---|
| `input_0` | input | `[1, 3, 544, 64]` | The grey strip of lens 0: values 0 to 255, the same value in the 3 channels |
| `input_1` | input | `[1, 3, 544, 64]` | The grey strip of lens 1 |
| `mask_0` | input | `[1, 1, 544, 64]` | 1 where lens 0 can use the strip pixel, 0 where it cannot, values between them at the border |
| `mask_1` | input | `[1, 1, 544, 64]` | The same for lens 1 |
| `flow_f` | output | `[1, 2, 136, 16]` | The flow from lens 0 to lens 1 |
| `flow_b` | output | `[1, 2, 136, 16]` | The flow from lens 1 to lens 0 |

- A strip shows the seam circle. The 544 rows go along the seam, from -200 to +200 degrees (0 is the zenith, the
  nadir is in the strip two times). The 64 columns go across the seam, approximately 22 degrees in total, and column 0 is on the
  side of lens 0.
- Channel 0 of a flow is u (columns, across the seam). Channel 1 is v (rows, along the seam). The unit is one cell of
  the output (4 pixels of the input).
- The same parallax has opposite signs in `flow_f` and `flow_b`. An object near the camera gives a negative u in
  `flow_f` and a positive u in `flow_b`.
- The network does its own normalisation of the inputs.

The library checks the file when it opens it:

- The file must have all its data in it. A file with external data is refused.
- The inputs and outputs must have exactly these six names. The library finds them by name, not by position.
- Each declared type must be float32. Each declared dimension that is a number must be the one of the table. A
  dimension with a name is permitted: the library sets it.
- The outputs must have the shape of the table after the library sets the inputs.
- If the network gives a value that is not a number, or a value that is too large for a flow (1 000 000 or more),
  the frame is an error and the stitch stops.

The library runs the network of the file in your process. A wrong file can use all the memory of the computer, or
run for a very long time, when the library loads or runs it. Use only a file from a source that you trust.

The ONNX library is [tract](https://github.com/sonos/tract) 0.23. It supports the common operators of ONNX operator
sets 9 to 18. If the file has an operator that tract does not have, the library gives an error when it opens the
file.

## What the library does around the network

These are the steps of Insta360 Studio for a video, as far as we know them:

1. It renders the strip of each lens and reduces it to 64 x 544 pixels (the area resize of OpenCV).
2. It makes one mask for each lens. With the premium lens guard, each lens loses 16 strip columns on the side of the
   other lens. Without the guard, no columns are removed. In the rows near the nadir, each mask loses the pixels
   outside the field of view of its lens.
3. It runs the network.
4. It makes the two flows agree. In u, the larger flow wins. Where only one lens sees a cell, the other flow is the
   opposite of its flow. Where the two flows disagree and one is in the range of a real parallax, that one wins.
5. In the first and the last 17 % of the rows (near the nadir), it limits the flow to 0.45 of the width that the two
   masks share.
6. It scales the flows to the 60 x 1080 strip of the DIS flow (bilinear).
7. From there, the steps are those of the DIS flow (see [Seam flow](how-it-works.md)), with one
   difference: the band where the lenses move is 32 degrees wide (74 to 106 degrees from the axis of lens 0), not
   16 degrees. A sample position outside the centre 24 columns of the strip uses the flow of the nearest of these
   columns.

## Mix with the DIS flow

A network can be weak on objects near the camera, and the DIS flow can be weak on objects farther away. The seam mix
(`--seam-mix`, `FrameStitcher::with_seam_mix`) uses the two flows of each frame:

- For each strip pixel and each direction, the library looks at the size of DIS u (the movement across the seam,
  without its sign).
- Where DIS moves less than 3 strip pixels (an object farther than approximately 1.2 m), the flow is the network
  flow.
- Where DIS moves more than 5 strip pixels (an object nearer than approximately 0.75 m), the flow is the DIS flow.
- Between 3 and 5 strip pixels, the flow is a mix: the share of DIS increases linearly from 0 to 1.

The distances are for an X5 with the lens guard, from our measurements. The mix comes before the mean of the 5
frames. Each frame then also calculates the DIS flow, at the same time as the network (with the feature
`parallel`, which is on by default). On our desktop computer, the flow of a frame took 80 ms with the mix and 75 ms
with the network only. A computer with few processor cores has less time to spare for the DIS flow.

## Limits

- The library cannot see if the network uses a different convention, for example input values 0 to 1, or the two
  outputs in the opposite order. Such a file gives a wrong seam and no error. Compare a frame with and without
  `--seam-model`.
- Videos only. A photo always uses the DIS flow.
- The CLI, the Rust library and the packages for Node.js and Python only. The packages for Kotlin and Java do not have the
  slot for now.
- Not with `--bullet-time-view`: that view has no seam flow.
- Studio uses the mean of the flows of 5 frames (t - 2 to t + 2). The CLI does this. With the Rust library, the
  caller does it (`FrameFlow::mean`).
- Studio has one more rule for a camera that does not move (it keeps most of the flow of the frame before). The
  library does not have this rule.
- The steps above are from an analysis of Studio. They are not compared with a Studio export for each camera mode.
  The stitch with a model can be different from the stitch of Studio.
