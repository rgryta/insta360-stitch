# defringe

Training of the small network that insta360-stitch has for `--defringe` (`crates/insta360-stitch/models/defringe.bin`).
[Fringe filter](../../docs/cli.md#fringe-filter) tells what the filter does. The library and the CLI do not need this
folder.

## Rules

- The training data is only footage that the owner recorded, exported with Insta360 Studio.
- The network learns from the pictures of these exports. The network of Insta360 Studio, and all files made from it, are
  not in this repository, and the training does not use them.
- No third-party images, datasets or pretrained weights. The training starts from random weights.
- The footage and the data made from it are not in this repository.

## Method

Insta360 Studio has no option for its fringe filter. It runs the filter when the file has the value 2 in the
ExtraMetadata field 156 (`remove_purple_fringing`: the app must do it). A copy of the file with the value 1 (the camera did
it) gives the same export without the filter. The difference of the two exports is what the network learns.

The commands use the environment of [seam-model](../seam-model/README.md), and also `ffmpeg` and `ffprobe`:

```
alias python='uv run --project ../seam-model python'
python pairs.py copy IN.insv COPY.insv          # Then export IN.insv and COPY.insv in Studio with the same settings
python pairs.py make COPY.mp4 IN.mp4 data clip  # The data of one clip, from the key frames
python train.py data net.pt a:4 b:4 c:2 d:1     # The clips, and how often the training uses each
python score.py data net.pt e                   # On a clip that is not in the training
python model.py net.pt ../..                    # Writes the weights and the test reference of the library
uv run --project ../seam-model pytest -q
```

- `pairs.py` finds the frames in which Studio really filtered: it does not filter all frames of a clip, and its log is not
  correct about this.
- The two exports have different noise from the video encoder. Thus, the loss and the score compare smoothed changes.
- The network learns the full change of Studio, which also takes the blue out of blue objects. The rule `only_thin`
  comes after the network and keeps the wide blue areas.
- The argument `penalty` of `train` was 0 and 1 in the first runs. The value 4 has fewer wrong changes, with almost the
  same result on the fringes.

## Model card

- 3,038 weights, 32-bit floats, 12,152 bytes. Licence: MIT OR Apache-2.0, as the code of this repository.
- Input: Y, U and V at a width of 1920 pixels. Output: the change of U and V.
- Training: 9,000 steps of 64 crops of 96 x 96 pixels, approximately 4 minutes on an RTX 4070 Ti, on 6 clips of an X5: a
  street at night (A), a street at dusk (B), a bright room (C), another indoor clip (D), and the room of C with less light, in
  which Studio did not filter (E, F). The weights of the clips are 4, 4, 2, 1, 1 and 1.
- Test only: the room with a light between that of C and E, in which Studio did not filter (G), and one public clip of
  an X4 Air (H), in which Studio removed only a part of the fringes.

"Left" is the part of the change of Studio that is missing, without the wide blue areas. "Wrong" is the part of the other
pixels that change by more than 2 levels.

| clip | left, clip not in the training | wrong | left, network of the library | wrong |
|---|---|---|---|---|
| A | 38% | 0.24% | 33% | 0.26% |
| B | 35% | 0.29% | 31% | 0.21% |
| C | 32% | 0.03% | 23% | 0.04% |
| G | | | (no filter) | 0.25% |
| H | | | 74% | 0.63% |

The columns for a clip that is not in the training come from three more runs of 5,000 steps, each without that clip.

Limits:

- 6 clips are few, and clip C has the only fringes in a daylight-bright picture. Branches and railings against a bright sky
  are rare in the training.
- Small pieces of blue sky behind a fence can become slightly grey.
- A fringe that is wider than approximately 7 pixels (at a width of 1920) stays: the rule takes it for a blue object.
- The switch of the library (off at 0.1% changed pixels, on at 0.2%) comes from these 8 clips. It does not separate the
  clips C and G: both get approximately a third of the filter.
