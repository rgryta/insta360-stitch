# seamnet

Training of the neural network that insta360-stitch has for its `--seam-model` slot
(`crates/insta360-stitch/models/seamnet-d.onnx`). [Seam model](../../docs/seam-model.md) gives the contract of the
slot, and [the model card](MODEL_CARD.md) gives the data, the method and the measures of the network. The library
and the CLI do not need this folder.

## Rules

- The training data is only footage that the owner recorded, and synthetic data made from it.
- The selected network (run D) uses no data, label, loss or selection signal from the software of the camera
  manufacturer. One later experiment (M5, `--teacher`) used the flows of the Studio network as labels. Its runs are
  not selected and not released.
- The network of the camera manufacturer, and all files made from it, are not in this repository.
- No third-party images, datasets or pretrained weights. The training starts from random weights.
- The footage and the data made from it are not in this repository.

## Layout

- `seamnet/`: the network, the export to ONNX, the synthetic generator, the losses, the measures and the
  training command.
- `tests/`: one test file for each module.
- `splits.example.toml`: an example of `splits.toml`, the file with the recording occasion of each clip and its
  part: `train`, `select` (for the selection of checkpoints and runs) or `report` (for the reported numbers; it also took
  part in the selection of run D, see the [model card](MODEL_CARD.md)).
  Git ignores `splits.toml`, because the names of the clips give the time of personal recordings.

The data, the virtual environment and the training runs are on the Linux file system, not in this folder:

```
export UV_PROJECT_ENVIRONMENT=/root/seam/venv
uv sync --python 3.13
uv run pytest -q
```

The dumps come from the hidden command `insta360-stitch seam-dump`. A release does not have it: build the CLI with
the feature `seam-dump`.

```
cargo build --release -p insta360-stitch-cli --features seam-dump
```

## Commands

All data paths are examples. Run the commands in this folder.

```
# 1. The dumps: one folder for each clip.
insta360-stitch seam-dump clip.insv /root/seam/data/real/clip --every 5 --limit 400 --belts-every 4

# 2. The differences of the two lenses in the train dumps. They set the ranges of the generator.
uv run python -m seamnet.lens_stats --data /root/seam/data/real --splits splits.toml --out /root/seam/data/lens_stats.json

# 3. A page of synthetic pairs, for a person to examine. It has real frames: keep it out of this folder.
uv run python -m seamnet.synth --sheet /root/seam/runs/sheet.png --data /root/seam/data/real --lens-stats /root/seam/data/lens_stats.json

# 4. The training. The stages: real (self-supervised on real strips), synth (labels), mixed (the two).
uv run python -m seamnet.train --stage synth --steps 60000 --out /root/seam/runs/synth \
    --data /root/seam/data/real --lens-stats /root/seam/data/lens_stats.json \
    --validation /root/seam/data/validation-select.npz
#    The first run makes the file of --validation from the part select. Give the same file to each run: S1 is
#    then comparable. A file that was made from another part is refused.

# 5. The ONNX file for `--seam-model`.
uv run python -m seamnet.export /root/seam/runs/synth/best.pt /root/seam/runs/synth/model.onnx

# 6. R1, F1 and the flow time on clips of the part select or report. Without --model: the DIS flow.
uv run python -m seamnet.measure --bin insta360-stitch --work /root/seam/tmp/measure --model model.onnx clip.insv
```

The measures (R1, F1 and GT1 use the flow of a network as the stitch reads it: the columns 18 to 41, repeated to the
sides):

- S1: the error of the flow on synthetic validation pairs, in input pixels. The training log has it.
- R1: the census distance of the two belts of a clip after the flow of the library. Lower is better.
  A pixel that the flow sends out of the overlap of the two lenses counts as a pixel without a flow.
- F1: the change of the flow between frames. Lower is more stable.
- GT1: the error of the flow, in belt pixels, on an object at a measured distance. `python -m seamnet.gt1 --help`
  gives the options; the start of `seamnet/gt1.py` tells how to record the clips.
