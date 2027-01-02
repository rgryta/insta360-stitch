# Validated camera matrix

The library stitches only the cameras and the accessories in this document. For all other cameras and accessories,
it gives an "unsupported" error. The library does not refuse a file because of its recording mode (but see
[Other modes](#other-modes) for an HDR bracket of 2 photos). The tables give the modes that we compared with Insta360
Studio. [Comparison](comparison.md) shows pictures. To add a camera or an accessory, see
[Contributing](development.md#contributing).

## Cameras and accessories

| Camera | Accessory (offset state) | Calibration | Status |
|---|---|---|---|
| Insta360 X5 | Premium lens guard (5) | v6, changed to the lens-guard design | Validated against Insta360 Studio |
| Insta360 X5 | No guard (0) | v6 | Validated against Insta360 Studio |
| Insta360 X5 | Standard lens guard (4) | v6, changed to the same design as the premium guard | Validated on one video |
| Insta360 X4 | No guard (0), standard guard (4), premium guard (5) | v6, with one design for each guard | Validated on one video |
| Insta360 X4 Air | No guard (0), standard guard (4), premium guard (5) | v6, with one design for the two guards | Validated on one video |
| Insta360 X6 | No guard (0), standard guard (4), premium guard (5) | v6, with one design for the two guards | Validated on one video |
| Insta360 X3 | No guard (0) | v3 | Validated on one photo and one video |
| Insta360 ONE X2 | No guard (0) | v3, or the first calibration (field 5) if v3 is the default of all cameras | Validated on two photos and one video |
| Insta360 ONE X | No guard (0) | First calibration (field 5) | Validated on one photo and two videos; the level of a video is different (see below) |
| Insta360 X4 | Invisible Dive Case (3), above water and under water | v6 or v3, with the curve of the dive case | Compared on one recording (see [Dive case](#dive-case-of-the-x4)) |
| All cameras | Other diving housings, ND filters, other states | - | Refused: not measured |
| Other cameras, for example the ONE R and the ONE RS | - | - | Refused |
| X3, ONE X2, ONE X | Lens guards | - | Refused: we have no file with a guard |

If the camera itself found the guard (metadata field 104), this value replaces the guard of the settings (field 68), as in
Insta360 Studio.

An X5 file without the v6 calibration uses the v3 calibration, or the first calibration (field 5) if there is no v3,
with the polynomial of the lens type. For such a file, the library also refuses the standard guard. For the X4, the X4 Air
and the X6, the v6 or the v3 calibration is necessary.

Without a guard, the library uses the v6 calibration without a change, as Insta360 Studio does.

## Modes

The difference is the mean absolute difference against the export of Insta360 Studio (0 to 255
levels, all channels, frame 0 for a video; lower is nearer). Most of the remaining difference of a
video comes from the two video encoders. We measured the Difference column again on 2026-12-06 (main after #136). The rotation is the rotation that aligns our video with
the Studio video best, on some frames of each clip. The rotation cost compares the high-pass images
of the two videos after that rotation (lower is nearer).

| Type | Mode | Guard | Lens image or stream | Crop (field 27) | Output | Difference | Rotation | Rotation cost |
|---|---|---|---|---|---|---|---|---|
| Photo | 72 MP | Premium | 5952x5952 | None | 11904x5952 | 0.43 | - | - |
| Photo | 72 MP, HDR | Premium | 5952x5952 | None | 11904x5952 | 1.02 | - | - |
| Photo | 18 MP | Premium | 2944x2944 | 5396 of 5376 | 5888x2944 | 0.93 | - | - |
| Photo | 72 MP | None | 5952x5952 | None | 11904x5952 | 0.46 | - | - |
| Video | 8K, 24 fps, 3 s | Premium | 3840x3840 | 5312 of 5376 | 7680x3840 | 3.59 | 0.00 to 0.02 degree | 0.07 |
| Video | 8K, 30 fps, 6 s | None | 3840x3840 | 5312 of 5376 | 7680x3840 | - | 0.00 to 0.03 degree | 0.05 to 0.06 |
| Video | 8K, 30 fps, 15 s and 70 s | Premium | 3840x3840 | 5312 of 5376 | 7680x3840 | - | less than 0.15 degree on the measured frames | 0.05 to 0.09 |
| Video | 5.7K, 24 fps, 3 s | Premium | 2880x2880 | 5312 of 5376 | 5760x2880 | 4.02 | 0.01 to 0.03 degree | 0.08 to 0.09 |
| Video | 5.7K, 60 fps, 4 s | Premium | 2880x2880 | 5312 of 5376 | 5760x2880 | 3.59 | 0.01 to 0.02 degree | 0.08 |
| Video | 4K, 120 fps, 3 s | Premium | 1920x1920 | 5312 of 5376 | 3840x1920 | 2.95 | 0.02 to 0.18 degree | 0.06 to 0.09 |

With `--stabilization follow` (Studio "Direction Lock" on), the 70 s clip is within 0.2 degree of the
Studio export on all measured frames (level within 0.01 degree).

On the 70 s clip, the rotation is less than 0.03 degree, except 0.12 degree at the first measured
frame. On a 15 s clip with fast turns (up to 390 degrees per second), all measured frames are within
0.06 degree of Studio. On a clip of 37 s, single frames are up to 0.2 degree from Studio. Some recordings tell a time to cut at the start and at the end (the camera trim, ExtraMetadata fields 154
and 155, for example 3 s at each end: 89 frames at 29.97 fps). Studio removes these frames by default. `Recording`
and the CLI also remove them by default (see [CLI](cli.md#time-range)); `camera_trim: false` and `--no-camera-trim` keep all
frames. `Trailer::trim_ms` has the trim.

Other tests also use clips at 25 fps (see [CLI](cli.md#denoise)).

The library does not read the RAW photos (`.dng`).

The low-resolution video copies (`.lrv`) have the two lenses side by side in one stream of 1664x832. The camera puts
these pictures approximately 0.35 pixel to the right of and below the pictures of the recording (4 recordings of 3 sizes,
both lenses), and the CLI corrects it. We compared them with our stitch of the recording, not with Insta360 Studio.

## X4, X4 Air, X6 and the standard guard of the X5

We have one video of each of these cameras, and no photo. For the guards that a video did not have, we changed the
guard in a copy of the file or in Insta360 Studio: this compares the calculation, but not a real guard. The shift is the median distance between our picture
and the Studio picture in tiles of 1/24 of the height, more than 8 degrees from the seam, after we removed the mean
shift of the frame.

| Camera | Guard | Lens stream | Output of the comparison | Frames | Shift (pixels) | At the seam (pixels) |
|---|---|---|---|---|---|---|
| X4 | Standard | 1920x1920 | 3840x1920 | 3 | 0.30 to 0.43 | 0.12 to 0.43 |
| X4 | None (changed) | 1920x1920 | 3840x1920 | 2 | 0.30 | 0.14 to 0.40 |
| X4 | Premium (changed) | 1920x1920 | 3840x1920 | 2 | 0.29 to 0.31 | 0.13 to 0.43 |
| X4 Air | None | 3840x3840 | 7680x3840 | 2 | 0.26 to 0.30 | 0.53 to 0.60 |
| X4 Air | Standard, premium (changed) | 3840x3840 | 7680x3840 | 1 | 0.24 | 0.40 to 0.41 |
| X6 | None | 1920x1920 | 3840x1920 | 3 | 0.30 to 0.41 | 0.35 to 1.80 |
| X6 | Standard, premium (changed) | 1920x1920 | 3840x1920 | 2 | 0.30 to 0.37 | 0.39 to 0.45 |
| X5 | Standard (changed), TimeShift | 3840x3840 | 7680x3840 | 3 | 0.33 to 0.39 | 0.63 to 1.53 |

- The X6 records 10-bit video with a limited range, and the Studio export has a limited range too. The CLI changes the
  video to full range and 8 bits, or 10 bits with [`--ten-bit`](cli.md#10-bit-video). The comparisons here are with
  8 bits. In one frame with a clear colour difference between the lenses, the colour fusion
  decreased the mean difference from Studio (blurred, less than 3 degrees from the seam) from 2.6 to 1.5 levels. In two
  other frames, it decreased from 1.4 to 1.3 and 1.4 levels. The Studio export is approximately 0.6 level darker than the
  source.
- The seam flow of these cameras uses the limits and the strip masks of the X5.

## Dive case of the X4

Insta360 Studio has a lens curve (angle to radius) for the dive case above water (its lens type 87) and one under
water (lens type 86). The library fits the radial terms and the focal length of the calibration to this curve. This is
our own fit: the largest difference from the curve is 0.35% of the radius at 90 degrees. It is near the centre of the
lens, and not at the seam.

We compared one 8K recording with the exports of Insta360 Studio at two times (above water and under water), each with
the two Studio settings. The comparison used stitches of the low-resolution copy (`.lrv`) at 3328x1664, scaled to
1664x832. The mean absolute difference (0 to 255 levels, grey) was 6.5 above water and 2.7 under water with the
correct setting, and 10.7 to 28.6 with the other one. With one frame of the recording (7680x3840) at each time, the
difference (all channels) was 9.0 above water and 4.4 under water, and 31.7 and 12.8 with the other setting. We have no
dive case file of a different camera.

## X3, ONE X2 and ONE X

The shift is the median distance between the same points in our picture and in the Studio picture, after we removed the
rotation between the two pictures.

| Camera | Recording | Output of the comparison | Frames | Shift (pixels) | Rotation (degrees) |
|---|---|---|---|---|---|
| X3 | Photo | 11968x5984 | 1 | 0.19 | 0.00 |
| X3 | Video, 2 files | 5760x2880 | 4 | 0.28 to 0.44 | 0.01 |
| ONE X2 | Photo | 6080x3040 | 2 | 0.22 to 0.25 | 0.00 |
| ONE X2 | Video, 2 files | 5760x2880 | 4 | 0.32 to 0.38 | 0.07, only the heading |
| ONE X | Photo | 6080x3040 | 1 | 0.29 | 0.51, only the heading |
| ONE X | Timelapse, 2 files | 5760x2880 | 5 | 0.34 to 0.56 | 0.5 to 1.7 (up to 5.7 in other frames) |
| ONE X | Video at 50 frames/s, 1 file | 3840x1920 | 7 | 0.18 to 0.44 | 4.2 to 9.1, the level |

- These cameras write a video as one file for each lens. The CLI finds the second file
  ([CLI](cli.md#recordings-with-two-files)). At 50 frames/s, the ONE X writes one file with the two lenses side by side.
- Some ONE X2 cameras write a v3 calibration that is the same for all cameras. As Studio, the library then uses the
  first calibration of the file. With the default v3, the shift of the video was 7 to 8 pixels.
- The gyroscope of the ONE X has a large bias. Studio uses an older filter for this camera only, thus the level of a
  moving camera is different. We measured the vertical edges in 25 frames of the timelapse: the median error of the level
  was approximately 4 degrees with the library and 8 degrees with Studio. In 13 frames of the 50 frames/s video, we
  measured the horizon of the sea: 1.0 degree with the library and 7.1 degrees with Studio. Thus, the library does not
  copy that filter.
- We have no 5.7K video of the ONE X that is not a timelapse.

## How the library got to these values

Each step ports one part of Insta360 Studio. The differences of the 72 MP photo (premium guard) and
of the 8K/24 video:

| Step | Photo | Video, frame 0 | Video, rotation cost |
|---|---|---|---|
| First calibration, empirical field of view | 7.3 | 20.0 | 0.30 |
| v6 calibration, lens-guard and crop conversions | 6.8 | 8.1 | 0.09 |
| Mean gravity for IMU streams shorter than 10 s | 5.3 | 9.2 | 0.09 |
| Nominal alignment of the motion sensor | 0.75 | 3.78 | 0.07 |
| Export blend (6 degrees, lens masks) and colour fusion | 0.72 | 3.76 | 0.07 |
| Seam flow of the photo export (DIS) | 0.58 | 3.76 | 0.07 |
| Seam strips, mask and search as Studio, colour fusion bands as Studio (#92 to #94), and later changes | 0.43 | 3.59 | - |

- Seam flow: the difference does not show all of the effect. At the seam, the share of the 96 x 96
  tiles (at 4096 pixels width) that are more than 1 pixel from the Studio export goes from 41% to
  0% for the 72 MP photo. For the 18 MP photo, it does not go down (43% without the flow, 49% with
  it), because Studio uses its neural flow for that photo, not the DIS flow (see below).
- Colour fusion of a video: Studio calculates the colour fusion for each frame, and it starts from the solution of
  the frame before. The library does the same (#71). The library samples the video band without the seam flow,
  because Studio uses its neural flow there (#33, #94). Before #71 and #94, on 3 frames of the 8K/24 clip, the mean difference to the Studio frame within 6 degrees of the seam
  goes from 6.66, 7.51 and 7.25 to 6.34, 7.23 and 7.12 levels, and it does not change away from the seam.
- Block denoise of a video (on by default, `--no-denoise` turns it off): the noise in flat areas against the Studio export, as a ratio of
  the same measure. Both files were encoded with `hevc_nvenc` at the Studio bit rate. On the four clips A
  to D (4K/120, 5.7K/60, 5.7K/24, 8K/24) the ratio goes from 1.19 to 1.35 without the filter to 1.00 to 1.08
  with it, the luma PSNR to the Studio frame goes up by 0.1 to 0.5 dB, and the chroma PSNR by 1 to 2 dB. A
  night clip (8K/30, a normal video) went from 1.07 to 0.81 (0.93 with a window of 3 frames instead of 7). The camera
  chip filtered this clip in time (`mctf_process_type` 2), and Studio does not denoise such a clip. Now the CLI
  does not filter it, as Studio (#126): without the filter, the ratio is 1.005. Since then, the CLI also uses the
  Studio settings for each recording mode and ISO: on two `PUREVIDEO` clips the ratio is 0.98 and 1.10 (1.1 is the
  effect of the encoder alone). We measured the clips A to D before these changes.
- Seam flow of a small photo: by default, Studio uses its neural flow when the longer side of the
  source is less than 7681 pixels. This is the case for the 18 MP photo (5888 x 2944). The 72 MP
  photo (11904 x 5952) uses the DIS flow. For photos, the library has the DIS flow only (#33). For the 18 MP photo, the
  share of the seam tiles that are more than 1 pixel from the Studio export is 49%, against 0% for
  the 72 MP photo.
- Seam flow of a video: Studio uses a neural flow for videos; by default, the library uses the DIS flow of the
  photo export with the mean of 5 frames. On 7 clips (4K/120, 5.7K/24 and 60, 8K/24 and 30, with and
  without the lens guard, 3 s to 114 s; 20 frames each), the share of the seam tiles that are more
  than 1 pixel from the Studio export goes from 80% to 56% with the DIS flow. The flow is better than no flow on 133 of
  the 140 frames. The remaining difference is largest on fast objects near the camera. After this measurement, we
  changed the strips of a video: they use our lens positions, without the factor size / (size - 1) of a photo. On
  5 clips (10 to 12 frames each), the mean shift at the seam from the Studio export goes from 1.94 to 1.79 pixels with
  the DIS flow. The mean of each clip goes down (for one clip, the change is not significant). The built-in
  network or a network that you supply ([Seam model](seam-model.md)) can replace the DIS flow; #33 has a measurement.
- Short IMU streams: as Studio (`GyroProcessImpl::inputGyroDataBatchWithBoxGravityFilter`), a stream
  shorter than 10 s gets one gravity, the mean of all its samples.
- Motion sensor alignment: before, the library also turned the motion sensor by the calibration
  rotation of lens 0. Studio does not: the level was 0.3 to 0.6 degree different.
- Gyroscope bias: as Studio (`InertialStatistic`), the library removes the gyroscope bias of the last
  still period before it integrates the gyroscope: the mean rate of 501 samples (at the 1 kHz sensor
  rate) when the camera does not turn. None of the test clips has such a still period, thus this
  does not change them. It is for clips from a tripod.

## Other modes

The library also stitches these modes. [CLI](cli.md) gives the comparisons with Insta360 Studio.

- Bullet Time: the lens streams have half the height (2880 x 1440 at 120 fps, 1472 x 736 at 240 fps). Studio exports
  only a flat view (`--bullet-time-view`).
- Timelapse: the video uses the attitude that the camera calculated for each frame.
- TimeShift: the video uses the capture time of each frame, and `follow` by default.
- HDR bracket of 3 or more photos (`--bracket`). The library refuses a bracket of 2 photos.

## Not implemented

- The neural seam flow of Studio (#33). The library uses the DIS flow. For a video, you can use the
  network of this project or supply one ([Seam model](seam-model.md)).
- The purple-fringe removal of Studio (#35). You can use `--defringe` with the network of this project
  ([CLI](cli.md#fringe-filter)): its result is not the same as that of Studio.
- The audio wind filter of Studio (#90). The CLI copies the audio. You can use `--wind-filter` with a public model
  ([CLI](cli.md#wind-filter)): its result is not the same as that of Studio.
- The anti-flicker filter of Studio (#138).
- Other cameras, for example the ONE R and the ONE RS (#58).

## Calibrate button

The calibrate function of the camera changes the motion sensor calibration (field 31) and some
other metadata. Insta360 Studio does not use field 31 for the stitch or for the stabilization: the
Studio exports of a video before and after the calibration agree with the library, which does not
use field 31. The stitch calibration of the lenses must be done outside and was not tested.
