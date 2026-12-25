# Model card: seamnet

Status: the selected network (run D of M3) is in insta360-stitch in each version after 0.0.4 (#152). This file states
the data and the method of the network, and its measures.

- File: `crates/insta360-stitch/models/seamnet-d.onnx`, 804,480 bytes, SHA-256
  `f96e4fbbb8da99c14273da6f67179a09ab1bac4d456066d008cc67ce702ebb2e`.
- Use: `--seam-model builtin` or `SeamModel::builtin()`. With `--seam-mix`, the DIS flow replaces it on near objects.
- It is not the default: the default is the DIS flow (see "GT1" and "Limits").
- Licence: MIT OR Apache-2.0, as the code of this repository.

## Purpose

The network estimates the flow between the two lens views at the seam of an Insta360 X5 video frame. It is for the
`--seam-model` slot of insta360-stitch. It has no other use.

## Data

- 71 clips of 19 recording occasions. The owner of this project recorded each clip with an Insta360 X5.
- Each occasion has one of three parts:
  - `train`: 16 occasions, 14,555 frames. Only these frames are in the training.
  - `select`: 2 occasions, one outdoor and one indoor, 1,375 frames. The validation pairs of S1, the selection of
    the checkpoint and the selection between runs use only this part.
  - `report`: 1 occasion, indoor, 198 frames. No training reads it. M3 measured it for run B, the run of the
    rule, and then for run D. After these two measures the owner selected run D (see Selection). Thus this part
    took part in a selection, and its numbers are not a clean measure. Its numbers for DIS and for the M2 baseline
    are those of M2.
- Limit of the part `report`: its place is also in 4 train occasions of other days. The indoor clips of `select`
  have the same objects in view, and they are not in `train`. Thus the numbers of `report` are for a
  known place with a new arrangement, not for a new place.
- The constants of the self-supervised loss and of R1 were chosen in M2 with strips of the outdoor
  occasion of `select` and of `report`, and the DIS flows of the library. M3 did not change them with data of `report`.
- The frames are grey strips of the seam area (64 x 544 pixels for each lens), made by `insta360-stitch seam-dump`.
- Synthetic pairs: a base image (a real belt of the data above, or a procedural texture) and a flow from a random
  depth scene. The generator is `seamnet/synth.py`. The ranges of gain, blur and noise come from the differences of
  the two lenses in the train clips (`seamnet/lens_stats.py`).
- The footage and the data made from it are not in this repository and are not released.

## What was not used

This section is about the selected network, run D.

- No data, label, loss or selection signal from the software of the camera manufacturer: not its network, not its
  exports, not its files. Checkpoints, loss weights, generator ranges and network sizes are selected with the
  measures S1, R1 and F1 of this card only.
- No third-party images, datasets or pretrained weights. The training starts from random weights.

A later experiment (M5, see "Later runs") used the flows of the network of Insta360 Studio on the train clips as
labels. Its runs are not selected and are not released. Run D was made before it.

## Network

- A shared encoder for the two strips, a cost volume of the cosine similarity for 27 shifts across the seam, one
  aggregation stage for each direction with a soft-argmin and a residual, and two flows as output.
- 178,000 parameters. The ONNX file is 0.80 MB (opset 17, fixed shapes).
- Inputs and outputs: the slot contract ([Seam model](../../docs/seam-model.md)).

## Training

- Stage `synth`: 40,000 steps on 20,000 synthetic pairs with the supervised loss (Charbonnier distance to the
  label, weight 0.3 where the other lens does not see the point). The checkpoint with the lowest S1 "all" (step
  38,000) starts the next stage.
- Stage `mixed`: 20,000 steps. Each step has the supervised loss of a synthetic batch and the self-supervised loss
  of a batch of real train strips, with the weight 3.0 (run D; runs B and C use 1.0 and 0.3).
- Self-supervised loss (`seamnet/losses.py`): soft census distance (7 x 7) between a strip and the other strip
  after the flow, a forward-backward check, a cost for pixels without a valid match (0.4) and for pixels whose
  target is out of the strip (0.5), the logarithm of the distance between a flow and the reverse of the other flow
  (weight 0.1), and an edge-aware smoothness term. The logarithm keeps the pull small where the two true flows do
  not agree: behind an object near the camera.
- Augmentation: photometric changes for each pair; a flip along the seam and a swap of the two lenses (each lens
  takes the place of the other, mirrored across the seam), each for half of the pairs.
- AdamW, rate 5e-4 with warm-up and cosine decay, batch 16.
- The runs stopped at the end of their schedules. A budget of 6 hours of graphics processor time set the number
  of runs. S1 "all" still fell slowly at the end of the stage `mixed`. In the stage `synth` it was 0.573 at step
  38,000 and 0.577 at step 40,000.

## Selection

The rule, fixed before the runs: remove each run whose S1 "near" is more than 10% above the lowest S1 "near" of
all runs. Of the others, take the lowest mean R1 of the 5 clips of `select` (205, 241, 245, 269, 270).

| run | S1 near | mean R1 | mean F1 |
|---|---|---|---|
| DIS (the flow of the library without a model) | | 12.63 | 0.457 |
| M2 baseline (stage `real` only; 269 and 270 were in its train part) | 12.45 | 12.21 | 0.218 |
| A: stage `synth` only | 1.54 | 13.07 | 0.495 |
| B: `mixed` from A, real weight 1.0 (the run of the rule) | 1.65 | 11.74 | 0.154 |
| C: `mixed` from A, real weight 0.3 | 1.57 | 11.81 | 0.168 |
| D: `mixed` from A, real weight 3.0 (selected by the owner) | 1.78 | 11.63 | 0.156 |

Run A shows that the synthetic pairs alone do not give a network for real strips: it is worse than DIS on each
real clip and its flow is not stable.
Run D has the lowest mean R1 on the real clips. Its F1 is almost that of run B, and both are much lower than the F1
of DIS. The rule removed it, because its S1 "near" is 16% above that of run A, and selected run B. From C to B to D, a higher real
weight gives a lower R1 and a higher S1 "near".
After the measure of run B on `report`, run D was also measured on `report`. There too it has a lower mean R1
(12.45) than run B (12.60). DIS has 12.43. The owner then selected run D in place of run B. This is a change of
the rule after the results: the selection now prefers R1 on real clips to S1 "near".

The values that made this selection were not the values of this card. They counted all 60 flow columns of a network,
but with a network the stitch reads only the columns 18 to 41 and repeats them to the sides. Thus F1 was too low for
the runs B, C and D and too high for run A, and on `report` run D looked better than DIS (12.39 against 12.45). All
R1, F1 and GT1 values of this card are measured again on the columns that the stitch reads. With them, the rule
selects the same run (B), and run D still has the lowest R1.

## Measures

S1: flow error on 500 synthetic validation pairs made from belts of `select`, in input pixels (lower is better).
The pairs are a stored file. Thus each run gets the same pairs.

| | all | near objects | thin objects | unseen areas |
|---|---|---|---|---|
| zero flow | 2.50 | 13.59 | 8.56 | 3.66 |
| M2 baseline | 2.21 | 12.45 | 8.12 | 3.67 |
| run B | 0.59 | 1.65 | 3.42 | 1.24 |
| run D (selected) | 0.64 | 1.78 | 3.61 | 1.34 |

R1: census distance (0 to 48) of the two belts of a clip after the flow of the library (lower is better).
The pixels that count are the same for each flow. A pixel that a flow sends out of the overlap of the two lenses
counts as a pixel without a flow.
F1: change of the flow between dumped frames (each 2nd frame of the clip), in belt pixels. The flows are those of
one frame: the library does not take the mean of frames in a dump.

The part `select` (used for the selection):

| clip | R1 no flow | R1 DIS | R1 M2 baseline | R1 selected | F1 DIS | F1 M2 baseline | F1 selected |
|---|---|---|---|---|---|---|---|
| 205 | 16.64 | 12.40 | 11.93 | 10.59 | 0.228 | 0.135 | 0.118 |
| 241 | 13.57 | 10.32 | 9.66 | 8.64 | 0.209 | 0.114 | 0.105 |
| 245 | 15.34 | 11.62 | 10.96 | 10.12 | 0.247 | 0.124 | 0.115 |
| 269 | 17.94 | 13.75 | 13.53 | 13.69 | 0.679 | 0.365 | 0.213 |
| 270 | 18.91 | 15.08 | 14.96 | 15.09 | 0.921 | 0.353 | 0.228 |

The part `report` (used for the selection of run D, see Selection):

| clip | R1 no flow | R1 DIS | R1 M2 baseline | R1 run B | R1 selected | F1 DIS | F1 M2 baseline | F1 run B | F1 selected |
|---|---|---|---|---|---|---|---|---|---|
| 254 | 18.55 | 10.05 | 11.25 | 10.53 | 10.42 | 0.427 | 0.178 | 0.152 | 0.153 |
| 255 | 18.17 | 14.26 | 13.76 | 14.29 | 14.07 | 0.540 | 0.221 | 0.158 | 0.172 |
| 256 | 18.63 | 14.10 | 14.32 | 14.15 | 14.04 | 0.537 | 0.147 | 0.127 | 0.127 |
| 257 | 16.53 | 12.19 | 12.75 | 12.60 | 12.45 | 0.323 | 0.085 | 0.068 | 0.067 |
| 259 | 17.02 | 11.55 | 11.44 | 11.45 | 11.25 | 0.288 | 0.076 | 0.067 | 0.066 |
| mean | 17.78 | 12.43 | 12.70 | 12.60 | 12.45 | 0.423 | 0.141 | 0.114 | 0.117 |

GT1: distance between the flow and the shift that block matching finds on an object at the seam, in belt pixels
(lower is better). 11 clips of one day: a box (37 x 48 cm) and a pole at measured distances, with the lens guards
on. The training did not read these clips, and run D was selected before they existed. A 12th clip, with the box at
approximately 0.15 m, has no match and is not in the measure.

| object | clips | DIS | run D |
|---|---|---|---|
| box, 0.5 m | 2 | 1.23 | 2.06 |
| box, 1 m | 1 | 1.72 | 0.76 |
| box, 1.5 m | 1 | 1.38 | 0.62 |
| box, 2 m | 2 | 1.05 | 0.43 |
| pole, 0.15 m | 1 | 0.49 | 13.41 |
| pole, 0.5 m | 2 | 0.89 | 1.65 |
| pole, 2 m | 2 | 1.20 | 0.89 |
| mean of the 11 clips | 11 | 1.122 | 2.259 |

Run D is better than DIS at 1 m and more. It is worse at 0.5 m and less: its shift for a near object is too small.

Seam mix (`--seam-mix`): the DIS flow where its size is more than 5 belt pixels, the network where it is less than 3,
and a mix between them.

| flow | GT1 | mean R1 of `select` | mean F1 of `select` |
|---|---|---|---|
| DIS | 1.122 | 12.63 | 0.457 |
| run D | 2.259 | 11.63 | 0.156 |
| run D and the seam mix | 0.815 | 11.37 | 0.326 |

The limits 3 and 5 were chosen with GT1. Thus GT1 is not an independent test of the mix.

R2 and T1 below are from before a small change in the strips of a video (at most one lens pixel, see
[Cameras](../../docs/cameras.md)). They were not measured again.

R2: share of the seam tiles with more than 1 pixel of difference from the export of Insta360 Studio (lower is
better). No selection used it.

| no flow | DIS | M2 baseline | run B | run D |
|---|---|---|---|---|
| 85.5% | 60.8% | 52.4% | 43.7% | 44.7% |

The target of the project was less than 30%. No run reached it.

T1: time of the network for each frame, one thread, tract: 63 ms on a Ryzen 9 3900X (the flow step is 73 to 77 ms
with the network and 48 ms with DIS). 132 to 147 ms on an Intel N355, measured in M0 with random weights; the time
does not depend on the weights. The flow step with the seam mix is approximately 80 ms on the Ryzen. On the N355 it
is 195 to 202 ms, against 139 to 152 ms with run D and 120 to 140 ms with DIS.

## Later runs

After M3, more runs tried to make the network better on near objects. None replaced run D.

| run | method | GT1 | mean F1 | result |
|---|---|---|---|---|
| D, second seed | as run D | 2.166 | 0.157 | mean R1 11.62 (run D: 11.63) |
| G3B (M4b) | synthetic pairs only, with a consistency loss and the lens guard band | 1.402 | 0.202 | GT1 is worse than DIS |
| G3S (M4c) | as G3B, with another object width in each lens | 1.482 | 0.222 | GT1 is worse than DIS |
| T1 (M5) | as G3B, with labels from the Studio network, weight 1 | 1.614 | 0.129 | GT1 is worse than DIS |
| T3 (M5) | as T1, weight 3 | 1.880 | 0.126 | GT1 is worse than DIS |

G3B, G3S, T1 and T3 have a mean R1 of 14.1 to 14.8, worse than DIS (12.63). The owner kept run D after each round.
G3S was refused for its F1 (0.460 against the limit 0.453, that of DIS), measured on all 60 columns. On the columns
that the stitch reads it passes the limit, but its GT1 is worse than DIS. The other runs of M4 that this limit refused
have a GT1 of 1.55 to 1.83, also worse than DIS.
GT1 and R1 do not agree: a higher weight of the real strips gives a lower R1 and a higher GT1.

## Limits

- Objects nearer than approximately 1 m: run D gives a shift that is too small, and it can tear a very near pole.
  Use `--seam-mix` or the DIS flow there.
- The part `report` took part in the selection of run D. The only measure of run D on an occasion that its selection
  did not read is GT1.
- On the part `report`, the selected run is not better than DIS by R1: its mean is 12.45 and that of DIS is 12.43. It
  is better on 3 of the 5 clips. Only run D was trained with a second seed (mean R1 of `select` 11.62
  against 11.63), so the noise of a small difference is not well known. The gain over DIS (1.5 to 1.8) is only on
  the 3 outdoor clips, and these are clips of `select`. On the 7 indoor clips (269, 270 and the part `report`) the
  selected run is between 0.37 worse and 0.30 better than DIS. All indoor clips are of one place, with objects very
  near the camera.
- The selected run has a higher S1 "near" (1.78) than runs A, B and C: on synthetic pairs it is less accurate at
  objects near the camera.
- A low F1 does not show that a flow is stable at the accuracy of DIS. A zero flow has an F1 of 0, and the M2
  baseline, whose flows are small, has an F1 that is half that of DIS. The clips of F1 are not only clips from
  a tripod.
- R1 counts only areas with detail. It says nothing about flat areas. With the lens guard, the overlap of the two
  lenses is narrow: R1 sees little of an object near the camera, because its correct flow leaves the overlap.
  Thus R1 can not show the gain of S1 "near" on real clips.
- S1 is a measure on synthetic pairs. Run A shows that a low S1 does not make a network good on real strips.
- S1 "thin" is 3.61 pixels: thin objects near the camera are not solved.
- The M2 baseline was selected with data that included the part `report`. Its row in that table is not a clean
  comparison.
- GT1 has 11 clips of one day with two objects, all with the lens guards on. Between runs, a difference of less than
  approximately 0.2 is noise. The reference is block matching. DIS also matches blocks, so GT1 possibly favours DIS.
- In side-by-side videos, the difference between DIS, run D and the mix is small. DIS and the mix can break a line at
  the seam near a close object where run D does not.
- Only the X5 with 2880 x 2880 lens streams was used. Other cameras and stream sizes are not examined.
