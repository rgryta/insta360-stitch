# CLI

```sh
insta360-stitch gpx VID_20260101_100000_00_001.insv track.gpx   # Writes the GPS track as a GPX file
insta360-stitch info VID_20260101_100000_00_001.insv      # Shows the trailer data as JSON
insta360-stitch list DCIM/Camera01      # Shows which files belong together, as JSON
insta360-stitch photo IMG_20260101_100000_00_002.insp out.jpg
insta360-stitch preview VID_20260101_100000_00_001.insv poster.jpg   # Writes the small preview from the camera
insta360-stitch video VID_20260101_100000_00_001.insv out.mp4 --preset veryfast
insta360-stitch video VID_20260101_110000_00_001.insv VID_20260101_110000_00_002.insv out.mp4   # A split recording
```

Use `insta360-stitch <command> --help` for all the options of a command. `--threads` is an option
of all commands: it sets the threads of the stitch (1 to 1024). The default is one thread for each CPU core.
Use fewer threads to keep CPU time for other services on the same computer. The seam flow, the colour fusion
and the JPEG encode of a photo use the same threads. `--gpu auto|off` is also an option of all commands, as
"Image Processing Acceleration" in Insta360 Studio: `auto` (the default) uses the GPU for the photo stitch, the video stitch and the denoise when there is one, `off`
always uses the processor.

The output replaces a file that has the same name. The CLI refuses an output that is the input, that has the
extension of a camera file (`.insv`, `.insp`, `.lrv`), or that is a recording of the camera with another extension: thus a
mistake in the command does not replace a recording.
The extension of the output does not set the format: `photo` and `preview` always write a JPEG, and `video` always
writes an MP4. `gpx`, `photo` and `preview` write to `<output>.<process>-<n>.part` and then rename it. If you stop the
process (kill), this file stays: delete it.

The CLI refuses a file of a camera or an accessory that it does not support, and gives the reason. `info` shows the
reason too. See the [validated camera matrix](cameras.md).

The exit code is 0 when the command succeeds. On an error, the CLI writes `insta360-stitch: <error>` on the error
output, and the exit code is 1. A wrong option gives the exit code 2.

## Info

The `info` command writes the data of the trailer as JSON. It also works for a file that the library cannot stitch, for example
of a camera with one lens:

| Key | Value |
|---|---|
| `stitchable`, `reason` | If the library can stitch the file. If not, the reason. |
| `camera` | The name of the camera, for example `Insta360 X5`. `null` if the file does not have it. |
| `lensType` | The lens type of the camera (113 for the X5). |
| `accessory`, `offsetState` | The name and the number of the lens guard or accessory: for example `Protect_A` (4, the standard guard), `Protect_S` (5, the premium guard), `DivingWater23` (3, the dive case of the X4, see [Dive case](#dive-case)), `DivingWater` (2) or `Filter_ND16` (7). Without one, `null` and 0. |
| `recordingMode`, `subMediaType` | The name and the number of the recording mode, for example `VIDEO_TIMESHIFT` (9). `null` if the file has none. |
| `hdr` | `true` for an HDR video, and for a photo of an HDR bracket. |
| `iso` | The ISO of the recording, or `null` with automatic exposure. |
| `calibration` | The size of the calibration frame (`width`, `height`). |
| `localTime` | The local time of the camera at the recording. |
| `startTimeMs` | The UTC time at the start of a video, in ms from 1970-01-01. `null` for a photo, and for many videos of the X3 and the older cameras: they do not have it. |
| `position` | The first GPS position (`latitude` and `longitude` in degrees, `altitude` in metres), or `null` without GPS data. |
| `streams` | The lens streams of a video: the size of one lens (`width`, `height`), `fps`, `frameCount`, `seconds` and `tenBits`. `null` for a photo, and when the file of the second lens (`_10_`) is not in the folder. For a long recording, these are the values of this file, not of all the parts. |
| `firstFrameUs` | The time of the first frame on the clock of the motion sensor (µs). |
| `imuSamples` | The number of motion sensor samples in the first 120 s. |
| `flickerSpansMs` | The spans with flicker (see [Anti-flicker](#anti-flicker)). |
| `highlightsMs` | The highlight marks that you set during the recording, in ms from the first frame. For a TimeShift, this is the time of the recording, not that of its shorter video. |
| `preview` | The size of the small preview of the camera (`width`, `height`), or `null`. |

## List

The `list` command writes the files of a folder as JSON, in groups. A group is one recording or one photo. It has more than one
file for a long recording (its parts, in order) and for the photos of an HDR bracket or a burst:

```json
[
  [
    {
      "path": "DCIM/Camera01/VID_20260101_100000_00_001.insv",
      "secondLens": null,
      "smallCopy": "DCIM/Camera01/LRV_20260101_100000_01_001.lrv"
    }
  ]
]
```

`secondLens` is the file of lens 1 of an older camera (`_10_`), and `smallCopy` is the `.lrv` file. To stitch a recording, give the
`path` of all the files in its group to `video`. The command uses only the names: it does not open the files, and it does not
look in the folders in this folder.

## Preview

The `preview` command writes the small panorama that the camera stores in the file, as a JPEG (quality 92) with an
XMP GPano packet. The command does not stitch. A file without a preview gives an error.

## GPX

The `gpx` command writes the GPS track of a video or photo as a GPX 1.1 file, as the "Export GPX file" option
of Insta360 Studio. The camera records the GPS position approximately 10 times each second. The file has one
point for each second that has a valid position: the first position of that second, with the altitude and the
UTC time. A second without a position has no point. Thus, the points and the times are the same as in the
Studio file.

By default, the command smooths the positions as Studio does: a constant-velocity Kalman filter for the
latitude, the longitude and the altitude, with a time step of 0.1 s. At the start of a video, the camera repeats an old
position. As Studio, the command does not use a position before the start time of the video (a time in the
trailer). If the video has no later position, the command writes no file and gives an error, as Studio writes no
GPX file. A photo has no start time, thus the command uses all its positions. In our tests (13 videos), the track
points are the same as in the Studio file. The header is different: Studio writes `creator="Insta360 Studio"`, a
link, a creation time and the track name `Insta360 GPS Data`. With `--raw`, the command writes the positions of the
camera. These are approximately 6 m (median) from the smoothed positions in our test.

A file without GPS data (the GPS of the camera was off) gives an error.

## Photo

The `photo` command keeps the full resolution. It adds an XMP GPano packet, thus other viewers
open the photo as a 360 panorama. The output keeps the EXIF data of the input, for example the capture time and the GPS
position. `--quality` sets the JPEG quality (1 to 100, default 95). The JPEG encoder uses
AVX2 if the processor has it. If not, it uses its plain code. The bytes are then a little different, but the quality
is the same.

The command stitches the photo on the GPU when there is one (with Vulkan, DirectX 12 or Metal), and shows the name of
the GPU. Nearly every pixel is within 2 levels of the stitch on the processor. On a 72 MP photo, the JPEG has a PSNR of 72 dB
against the processor. With an RTX 4070 Ti and 24 processor threads, the command takes 0.9 s in place of 1.6 s. On an
Intel N355 with its integrated GPU, it took 3.2 s in place of 10 to 15 s (on a server with other work, when the JPEG
encode used only one thread). The GPU needs more
memory, because the photo is on the processor and on the GPU while it goes to the GPU: on the N355 and on the RTX 4070 Ti,
the peak resident memory of the process is 310 MB in place of 240 MB. Without a GPU, the processor does the stitch, and the command shows the reason. To use
the processor when there is a GPU, use `--gpu off` or set the environment variable `INSTA360_STITCH_NO_GPU` (to any
value). The command releases the decoded photo when the GPU has it: if the GPU then fails, the command stops with
the error and does not go back to the processor. Then use `--gpu off`.

If a part of the picture data of the photo is damaged or not there, the output shows only the part that the decoder
could read, and the command ends with an error. The decoder does not see all damage: a part that is all zeros can give
a wrong picture without an error. A copy that did not finish has no trailer at its end: the command gives an error and
no output.

### HDR bracket (external HDR)

An HDR bracket (AEB) is three or more photos of the same scene with different exposures, taken a few seconds apart. Each
file has its own IMU data, thus the level of the horizon is a little different in each photo (0.2 to 0.4 degrees in
our test). In our test, Insta360 Studio stitched all the exposures of a bracket with the level of the first photo, so
that they line up for the merge. `--level-from` does the same: it takes the level from the IMU data of the photo that
you give.

```sh
insta360-stitch photo IMG_..._011.insp 011.jpg
insta360-stitch photo IMG_..._012.insp 012.jpg --level-from IMG_..._011.insp
insta360-stitch photo IMG_..._013.insp 013.jpg --level-from IMG_..._011.insp
```

We checked this on one bracket of three photos. Without `--level-from`, the Y PSNR against the exports of Studio was
33 dB for the first photo and 24 dB for the two others, which were 2.6 and 4.8 pixels off (at 4096 pixels of width).
With it, the two others reach 34 and 35 dB, and they are within 0.01 pixel of Studio. The first photo was also the 0 EV
photo, with the middle brightness. Thus, we do not know which of these Studio uses to select it.

#### Merge of a bracket

`--bracket` merges the photos of one bracket into one photo before the stitch, as the "Merged Photo" export of
Studio. Give the first photo as the input and each other photo with `--bracket`:

```sh
insta360-stitch photo IMG_..._001.insp merged.jpg --bracket IMG_..._002.insp --bracket IMG_..._003.insp
```

The merge works on the two fisheye images of each photo:

1. The photos are sorted by their brightness. The photo with the middle brightness is the reference.
2. Each other photo is turned a little so that it lines up with the reference, as Studio does. The command tracks
   points from the reference to the photo, finds the rotation of the camera that moves the points, and samples the
   photo again with that rotation.
3. Where another photo does not agree with the reference (for example, a person moved), the pixels come from the
   reference, with the brightness changed to that of the photo.
4. Each pixel of each photo gets a weight from its brightness and its colour saturation. The well exposed pixels get
   the highest weight.
5. The grey images are blended with the weights in bands of increasing size, and a local tone map makes the
   result.
6. The full-size photos are mixed with the weights, scaled to the brightness of the blend.

The merged photo is stitched with the calibration of the reference photo and with the level of the input (or of
`--level-from`). A bracket of 3 or more photos is supported. We checked brackets of 3, 5 and 7 photos. A bracket of
2 photos is not supported.

We checked the merge with five brackets (3, 5 and 7 photos) against the merged exports of Studio: 28 to 35 dB Y
PSNR (the best single photo of each bracket: 19 to 28 dB), and a mean difference of less than 1 level.

The rotation of step 2 is not identical to that of Studio. Studio finds it from random samples of the points, thus
its rotation changes by up to approximately 1 pixel between exports. In a bracket where the camera moved by
approximately 3 pixels, both rotations agree with the movement to approximately 1 pixel. Where the camera did not
move, our rotation is smaller than that of Studio. The rotation adds approximately 2 s for each photo.

The merge holds all the photos in memory: approximately 0.25 GB for each 72 MP photo, and 0.3 GB more. A bracket of 3
photos needs 1.0 GB, and a bracket of 7 photos needs 2.0 GB.

## Video

The `video` command needs `ffmpeg` and `ffprobe` (version 5.1 or later) on the `PATH`, or their paths in `--ffmpeg` and
`--ffprobe`. ffmpeg
decodes the two lens streams, the tool stitches each frame, and a second ffmpeg encodes the result. The three steps
run at the same time. The command writes the stitched video to a work folder next to the output
(`insta360-stitch-<process>-<time>-<n>`) and deletes it at the end. If you stop the process (kill), the folder
stays: delete it.

The input can also be the small copy that the camera writes next to a recording (`LRV_..._01_001.lrv`), for example for
a fast draft. The output is then 1664x832, or the `--width` that you give. All other options work as for the recording.

The command stitches the frames on the GPU when there is one (with Vulkan, DirectX 12 or Metal), and shows the name of
the GPU. The seam flow and the colour fusion solve stay on the processor. On two test clips, 99.96 % of the output
bytes were the same as the stitch on the processor, and almost all other bytes were different by 1 (3 bytes of 265
million were different by 3 to 10). On the same GPU, each run gives the same bytes. 120 frames of 8K
(`--hwaccel auto --encoder hevc_nvenc`) take 13 s in place of 46 s on a desktop with an RTX 4070 Ti, and 157 s in
place of 247 to 302 s on an Intel N355 with its integrated GPU (`--hwaccel vaapi --encoder hevc_qsv`, on a server
with other work). These times include the denoise (the default). With `--no-denoise`, they are 11 s in place of 18 s
and 31 s in place of 104 s. The process uses 520 MB in place of 850 MB on the N355, and 780 MB in place of 790 MB on
the desktop (with `--no-denoise`: 455 MB in place of 375 MB, and 580 MB in place of 390 MB). The GPU needs an output
width that is a multiple of 8. Without a GPU, the processor does the stitch, and the command shows the reason. To use
the processor when there is a GPU, use `--gpu off` or set the environment variable `INSTA360_STITCH_NO_GPU` (to any
value).

### Dive case

The CLI stitches files of the Insta360 X4 in its Invisible Dive Case (offset state 3). The file records the dive case,
but not if the camera was under water, and the two need different lens models. Give it with `--dive-case`, as the two
"Diving Shell" options of Insta360 Studio:

| `--dive-case` | Use |
|---|---|
| `underwater` (the default) | The camera was under water. |
| `above-water` | The camera was in the air, for example on the boat. |

Without the option, the CLI shows a warning. The option applies to all frames of the output. For a recording that is
partly under water, stitch the parts with `--start` and `--end`. The `photo` command has the same option, and the
library too (see [Dive case](library.md#dive-case)).

### Recordings with two files

The X3, the ONE X2 and the ONE X write one file for each lens: `VID_..._00_001.insv` has lens 0 and the metadata, and
`VID_..._10_001.insv` has lens 1. Give the `_00_` file: the CLI uses the `_10_` file that is next to it. If that file has a
different name or folder, give its path with `--second-lens <FILE>`. The CLI refuses the `_10_` file as the input,
because it has no metadata. It also refuses the `_10_` file as the output.

The two files must have the same length. If the difference is half a second or more, the CLI gives an error: one file is of
another recording, or it is not complete. For an incomplete file, the error gives the `--end` time that makes a video of the
part that both files have. The viewer shows that part, with a note.

### Long recordings in more parts

The camera splits a long recording into more files. At 8K, the X5 starts a new file after 30 minutes. The names have the
same date and time, and only the last number changes: `VID_..._00_001.insv`, `VID_..._00_002.insv`. Give all the files, in
this order, before the output. The CLI makes one video of them:

- The motion data and the exposure times of the files become one set. Thus, the view does not jump at the join, and the
  seam flow, the colour fusion and the denoise continue over it.
- The audio continues without a gap or a click. In our recording, the camera writes the sound packet after packet into the
  next file.
- If the last frames of a file are missing, but the exposure table of the camera has them, the last frame that is there
  repeats until the next file. Thus, the picture, the view and the sound of the next file keep their time.
- `--start` and `--end` are times in the full recording. The camera trim applies to the start of the first file and to
  the end of the last file.
- The metadata of the video (for example `creation_time`) is that of the first file.

The CLI refuses a file that does not continue the file before it: a different camera, picture size or frame rate, or a first
frame that is more than 1 s from the end of the file before. A longer time is only possible if the exposure table of the
file before goes on to that frame. A TimeShift, a timelapse and a Bullet Time clip of more
than one file are not supported, because we have no such recording. If you give only a part, the video has only that part,
and the CLI shows the name of the next one. We tested this on one X5 recording with two files.

For the X3 and the older cameras, give only the `_00_` file of each part. The CLI finds each `_10_` file by its name;
`--second-lens` is only for a recording of one part. We have no split recording of these cameras.

### Stabilization

By default, the video is stabilized as in Insta360 Studio: the horizon is level and the view
direction does not change, also when the camera turns (`--stabilization lock`).

| `--stabilization` | Horizon | View direction |
|---|---|---|
| `lock` (default, not for TimeShift) | Level | Fixed, as Insta360 Studio with "Direction Lock" off |
| `follow` | Level | Follows the smoothed heading of the camera, as Insta360 Studio with "Direction Lock" on |
| `off` | The orientation of the first frame for all frames | Turns with the camera |

A TimeShift recording (hyperlapse) uses `follow` by default, as Insta360 Studio. The camera keeps only some of the
frames that it captures, and the file gives the time of each one. The rotation of each frame comes from that time, and
not from the frame rate. We checked three X5 clips (a speed of 10, a speed of 60 and the automatic speed) against the
Studio export: the rotation of the frames that we sampled is within 0.5 degrees, and the Y PSNR is 32 to 35 dB (at
1920 x 960, 8 frames of each clip).

A timelapse has no IMU stream. The camera stores the attitude that it calculated for each frame, and the video uses it
with `lock`, as Insta360 Studio. We checked one X5 timelapse (lens streams of 5632 x 5632 pixels, 68 frames, a still camera that was
turned by 50 degrees at the end) against the Studio export: the rotation of the 14 frames that we sampled is within
0.06 degrees, and the Y PSNR is 34 to 37 dB (at 1920 x 960, three groups of 8 frames, with `--width 8000` as the
Studio export). By default, the output keeps the resolution of the lenses (11264 x 5632).

When the camera is not upright at the first frame, the level of the first frame also keeps the heading of the camera y
axis, as Insta360 Studio. We checked two timelapses of a tilted camera (27 and 54 degrees) against the Studio export:
the heading is within 0.05 degrees (before: 2.0 and 0.6 degrees off), and the Y PSNR is 31 to 38 dB (before: 21 to 28 dB).

A Bullet Time recording has lens streams with half the height (2880 x 1440 at 120 fps, 1472 x 736 at 240 fps). Each
stream shows the lower half of its lens, thus the upper half of the panorama stays black. The CLI stitches it as a 360
video. Insta360 Studio exports Bullet Time only as a flat video (16:9 and other ratios), thus we did not compare the
360 output with Studio: we checked the position of the band with the border of the lens circle in the streams, and by
eye.

`--bullet-time-view` exports a Bullet Time clip as Insta360 Studio does: a flat 16:9 video. The view looks along the
stick, and the world up is at the top of the image. The view follows the stick direction after a Gaussian smoothing
(sigma 0.11 s). The projection is stereographic with a horizontal field of view of 143 degrees. Each frame shows at
29.97 fps (slow motion), and the video has no audio. The view has no seam flow, because the stick is on the seam. We
compared two clips (120 fps and 240 fps) with the Studio export: the Y PSNR is 18.5 and 18.6 dB (a rectilinear view
without smoothing: 15.2 and 14.9 dB). The colour and the brightness of the Studio export are different, thus the
PSNR stays low. `--width` sets the width of the flat video. This option does not go with `--stabilization`.

A video without motion data gives an error, also with `--stabilization off`: the file must have an IMU stream, or the
attitude of each frame (a timelapse). If the IMU stream is too short for stabilization, the CLI shows a warning and uses
`--stabilization off`. If the motion data is damaged or ends before the video, the CLI makes the video and
shows a warning with the number of frames that are not stabilized. With `--stabilization off`, these frames have no
rolling shutter correction. If the exposure table does not have all
frames, the CLI shows a warning, and the frame times come from the frame rate. See
[Video orientation](how-it-works.md#video-orientation).

### Encoder and decoder

The encoder is libx264 by default (libx265 with [`--ten-bit`](#10-bit-video)). `--crf` (0 to 51, default 20) and `--preset` (default `medium`) set its quality
and speed. They have an effect only with libx264 and libx265. Use `--encoder` and `--encoder-arg` for a
different encoder, for example a hardware encoder. `--hwaccel` sets the hardware decoder of
ffmpeg, for example `auto`, `vaapi`, `qsv`, `cuda` or `d3d11va`. `--decoder-threads` sets the threads of
the decoder for each lens stream (default 2). Use `--decoder-arg` for more ffmpeg options of the
decoder, for example `-hwaccel_device`. Give one word with each `--encoder-arg` or `--decoder-arg`, and repeat the
option. An option of the user replaces a default of the tool. A `-vf` option does not remove the filters of the
tool: the tool puts its filters before the filters of the user.

For a faster video, use `--hwaccel auto` and a hardware encoder. With `auto`, ffmpeg uses the CPU
decoder when it finds no hardware decoder. On a computer without an NVIDIA GPU, `auto` can show
`Cannot load libcuda.so.1` and `Device creation failed`: ffmpeg tries CUDA first, then it uses the next
decoder. The video is correct. To remove these messages, set the decoder, for example `--hwaccel vaapi`.

A hardware decoder can show wrong pictures for a damaged recording and give no message. The CLI then gives no
[error](#errors). To look for damage, stitch without `--hwaccel`.

On a computer with an NVIDIA GPU, use `--encoder hevc_nvenc` with the quality options of [Hardware encoding](hardware-encoding.md): without them, ffmpeg uses its
low default bitrate. On a desktop at 8K, it was approximately 2 times faster than libx264, and
`--hwaccel cuda` made it approximately 30% faster again. `hevc_vaapi` and `hevc_qsv` also need the
device and the upload of the frames to the GPU. The defaults stay the CPU decoder and
libx264, because not all computers have a working hardware decoder or encoder.

For commands with Intel VAAPI and NVIDIA NVENC, see [Hardware encoding](hardware-encoding.md).

### 10-bit video

`--ten-bit` makes a video with 10 bits for each sample in place of 8. All steps of the CLI then use 10 bits: the decode,
the stitch, the colour fusion, the denoise and the encode. Only the search for the seam flow and for the movement of the
denoise blocks uses 8 bits. Use the option for a 10-bit recording (the Insta360 X6 records 10 bits), when you want to
change the colours later: a smooth area such as the sky then has approximately 3 times as many levels. By default, the
video has 8 bits, as the Insta360 Studio export with its default settings. The option does not make an HDR video: the
colours stay BT.709.

- The encoder is then libx265 (HEVC Main 10), because many players cannot play H.264 with 10 bits. `--studio-encode`,
  `--studio-encode=hevc_nvenc`, `--encoder hevc_nvenc` and `--encoder av1_nvenc` also work. `h264_nvenc` of the tested
  NVIDIA GPU cannot encode 10 bits: the CLI then ends with an error. We did not test the VAAPI and QSV encoders.
  The VAAPI command of [Hardware encoding](hardware-encoding.md) has `format=nv12`, which is 8 bits: use `format=p010`.
- It is slower and uses more memory. On a desktop with an RTX 4070 Ti, 30 frames of 8K took 8.5 s in place of 5.0 s
  (`--hwaccel cuda --encoder hevc_nvenc`), and the CLI used approximately 1.35 GB in place of 0.7 GB.
- The output has the same colours and geometry as the 8-bit output: in two frames of an X6 video, the mean
  difference was 0.3 to 0.4 level of 8 bits. Near the seam, some small areas can be different by more, because the seam
  flow changes with very small changes of its input.

### Studio-like encode

`--studio-encode` makes the output like the Insta360 Studio export: HEVC (libx265, Main profile, tag `hvc1`),
full range BT.709, no B-frames, and one key frame each second (a GOP of the rounded frame rate, so 30 at
29.97 fps). The bitrate is the bitrate of the whole `.insv` file (its size divided by the duration of the
video). On four clips, the Studio export had this bitrate within 1.4%; the sum of the bitrates of the two lens
streams was up to 5% too low. `--preset` still sets the speed. `--studio-encode` does not go with `--encoder` or
`--crf`; `--encoder-arg` options come last and can change the result.

`--studio-encode=hevc_nvenc` uses the NVIDIA encoder, as Studio does on a computer with an NVIDIA GPU. It has
the settings that Studio sets (the bitrate, no B-frames, the GOP); all other settings are the ffmpeg defaults.
The file is not the same size as the Studio export: Studio has its own ffmpeg 6 build. On one clip, the Studio
frames encoded with these settings and ffmpeg 8 were 16% smaller than the Studio export. `--preset` has no
effect with `hevc_nvenc`.

The encoder aims for the bitrate over the whole video, thus a short clip can end a few percent under it (a clip
of 4 s ended 4% under). The file is large: approximately 150 Mbit/s for an X5 clip at 8K, as the Studio export.

### Rolling shutter

By default, the CLI corrects the rolling shutter of the camera, as Insta360 Studio does: each
sensor row gets the rotation at its own time. Use `--no-rolling-shutter` to stitch without this
correction. See [Rolling shutter](how-it-works.md#rolling-shutter).

### Seam flow

By default, the CLI aligns the two lenses at the seam with the seam flow of the photo export: each
frame gets the mean of the flows of the frames t - 2 to t + 2. Objects near the camera then do not
show two times at the seam. Use `--no-seam-flow` to stitch without it: the stitch is faster and
uses less memory. See [Seam flow](how-it-works.md).

Insta360 Studio uses a neural network for the seam flow of a video. Use `--seam-model builtin` for the network of
this project (in the CLI, 0.8 MB), or `--seam-model <FILE>` to supply your own as an ONNX file: the network then makes
the flow of each frame, in place of the DIS flow. For a file with the name `builtin`, give `./builtin`.
[Seam model](seam-model.md) gives the network of this project, its measurements, the contract of the file and the
files that fit.

- The CLI reads and checks the file before it reads the video. A file that does not obey the contract is an error.
- `--seam-model` does not go with `--no-seam-flow` or `--bullet-time-view`.
- `--seam-mix` (only with `--seam-model`) mixes the network flow with the DIS flow: the DIS flow for objects near
  the camera, the network flow for the rest. Each frame then also calculates the DIS flow, at the same time as the network. See
  [Seam model](seam-model.md#mix-with-the-dis-flow).

### Colour fusion

By default, the CLI matches the colours of the two lenses at the seam, as the Studio export
("Chromatic Calibration"). It calculates the correction for each frame, and it changes only the pixels
near the seam. Use `--no-color-fusion` to stitch without it. When the stitch is the slow step (a fast
encoder), an 8K video took approximately 11% more time with the colour fusion. The colour
fusion needs full range. A video with a limited range (the X6) becomes full range in the decoder.

### Time range

By default, the CLI stitches the whole video, minus the camera trim (see below). `--start` and `--end`
(seconds) stitch a part of it. A frame
is in the range when its time, the frame number divided by the frame rate, is from `--start` to `--end`. The
tolerance is 1 ms. Insta360 Studio keeps the frames of a trimmed project in the same way: every source frame
in the time range, with no resampling. For example, `--start 2.96963 --end 66.7` of a 29.97 fps video gives 1911
frames, the number that Studio wrote for that trim.

Some recordings tell a time to cut at the start and at the end of the video (the camera trim, for example 3 s
at each end). Insta360 Studio cuts it by default, and the CLI does the same. The first frame is
(int)(start trim × fps / 1000). The last frame is (int)((duration − end trim) × fps / 1000), and the stitch
includes it. All times are in ms. For example, a 451-frame video at 25 fps with a trim of 3000 ms at each end
gives frames 75 to 376 (302 frames), as the Studio export. `--start` or `--end` replaces the trim at that end.
`--no-camera-trim` stitches the full video. If the trim leaves no frame, the CLI does not apply it.

Without an end time (no `--end` and no end trim), Insta360 Studio exports up to the duration of the file, in whole
microseconds: floor(duration × fps) + 1 frames. When the duration is exactly a whole number of frames, this is one
frame more than the file has, and the export repeats the last frame. The CLI does the same. For example, a timelapse
of 90 frames (3.003000 s at 29.97 fps) gives 91 frames, and a timelapse of 8 frames (0.266933 s) gives 8 frames, as
the Studio exports.

A Bullet Time clip has no camera trim. Insta360 Studio cuts it to the part in which the camera turns around the
stick, and the CLI does the same. The CLI follows a horizontal direction of the world in camera coordinates, 50
times each second. It finds the longest part in which this direction turns in a plane, or turns in one direction
by more than 1.5 rad/s for 0.8 s. The cut keeps that part without its first 2 s and its last 1 s. If the part is
3 s or shorter, the CLI keeps all frames. The times change to frames on the Studio timeline of the clip (29.97 fps,
slowed down 8 times for 240 fps and 4 times for 120 fps). Thus, the first and the last frame are multiples of 8 (or
4). For example, a 240 fps clip of 1942 frames gives frames 568 to 1568 (1001 frames), as the Studio export. The
CLI writes the cut on the error output. `--start`, `--end` and `--no-camera-trim` change it as for the camera trim.

- The decoder seeks to the start, and it stops after the last frame of the range. ffmpeg also decodes some frames before
  and after the range. If they are damaged, the CLI ends with the error for a damaged recording, but the pictures of the
  range can be good.
- The audio gets the same range. The CLI copies it, thus ffmpeg cuts it at a packet (approximately 21 ms). The file has
  no audio from before the start. With
  `--wind-filter`, ffmpeg decodes the audio, thus it cuts the audio at the sample.
- The motion sensor data of the whole video is still read. At the start and the end of the range, the seam flow
  and the denoise have fewer frames beside a frame.

### Denoise

By default, the CLI filters the noise as the Studio block denoise does, because the Studio export does it too.
Use `--no-denoise` to stitch without the filter: the stitch is then faster. On a desktop with an RTX 4070 Ti, 120
frames of 8K take 13 s with the filter and 11 s without it (46 s and 18 s without the GPU). On an Intel N355 with its
integrated GPU, they take 157 s and 31 s (247 to 302 s and 104 s without the GPU). The filter averages each frame with the 3 frames before it and the 3 frames after it. A search for each
block of 16 x 16 pixels finds where the block moved, and a pixel gets less weight when it differs more from
the pixel of the frame itself. A block that does not match gets no weight. The result stays within the limit
(see below) of the original pixel.

Studio does not denoise a video that the camera chip already filtered in time (ExtraMetadata field 149
`mctf_process_type` = 2, for example some normal videos and some night videos that are not `PUREVIDEO`). For these videos, the CLI does not filter,
and the CLI shows a message. The export logs of Studio 6.0.8 for 46 clips show this rule: Studio filtered all clips
with the types 1 (off) and 4 (`PUREVIDEO`), and no clip with type 2.

- The CLI uses the setting of Studio for the recording. The knee (the difference below which a pixel of
  another frame has the full weight) and the limit come from the ISO and from a group of the recording: the
  recording mode, the size of the frame, the HDR field and, for some modes, the frame rate. A normal 8K video at ISO 100 has a knee of 9.4 levels
  and a limit of 4 levels; both increase with the ISO (at ISO 5000 and more: 28 and 20 levels). 4K, 5.7K HDR and
  some other modes have a lower knee, and `PUREVIDEO` (the night mode, which the camera filters in time) has the
  lowest knee. With automatic exposure the camera does not give the ISO (`info` shows `iso` as `null`), and the
  CLI uses the values of the lowest ISO, as Studio does for an ISO of 0. The CLI shows the knee and the limit.
- `--denoise-strength` multiplies the knee and the limit: more than 0 and at most 16, 1 by default. A larger
  factor filters more noise, and it changes the pixels more. The limit is rounded to a whole level, and it is at
  least 1 level. `--denoise-strength` does not go with `--no-denoise`.
- We checked the filter with Studio exports of 15 clips: one still scene at automatic exposure (two clips) and at ISO
  100, 400, 1600 and 6400, four older clips at automatic exposure (8K at 24 fps, 5.7K at 24 and 60 fps, and 4K at 120
  fps), one more still scene at ISO 1600 (at 25 and at 29.97 fps), and three clips with fast camera motion (ISO 1600
  at 25 and at 29.97 fps, and ISO 6400 at 25 fps). We used 14 frames of each, encoded as Studio encodes. With the
  strengths of the earlier ISO rule, the noise in flat areas is 0.93 to 1.14 times the noise of Studio. With the
  Studio settings, 10 of these clips give the same values (within 0.01), and two `PUREVIDEO` clips give 0.98 and
  1.12. A clip that Studio does not filter gives 1.1, because the encoder also changes the noise. The difference of the fine
  detail (high-pass) to the Studio frames is smaller than with the earlier versions of the filter on all clips. The
  difference of the full luma is up to 2% larger on two clips with fast motion. We looked at the parts with the
  fastest motion by eye and found no ghosts.
- In version 0.0.3 and earlier, the noise was 1.2 to 1.4 times the noise of Studio. The cause was the block search: in
  a flat area it found the shift whose noise was most similar to the frame, and the average of such blocks keeps the
  noise. Now each block takes the median shift of the 3 x 3 blocks around it.
- The block search uses the method of Studio: a hexagon search over a pyramid of sizes, with predicted shifts. It
  stops at the half size, thus the shifts are even, as in Studio. On the 10 clips with the Studio settings, the
  difference of the fine detail to the Studio frames is 1% smaller on average (up to 3.5% at ISO 6400), and the
  difference of the full luma is smaller on 9 clips (0.2% larger on one). The noise is 0.97 to 1.18 times the noise of
  Studio, and the `PUREVIDEO` clips give 0.98 and 1.10. The speed is the same.
- The CLI does the filter on the GPU when there is one (with Vulkan, DirectX 12 or Metal), and shows the name of the
  GPU. The result is the same to the byte as on the processor. An 8K frame takes approximately 55 ms on an RTX 4070 Ti
  and 330 ms on 24 processor threads.
  Without a GPU, the processor does the filter, and the CLI shows the reason. To use the processor when there is a GPU, use `--gpu off`
  or set the environment variable `INSTA360_STITCH_NO_GPU` (to any value).
- It needs approximately 7 frames of memory, on the processor and on the GPU. On the processor it is slow at 8K: on
  12 cores, 63 frames of 8K took 13 s without the filter and 27 s with it. The CLI uses the threads of `--threads`.

### Wind filter

By default, the CLI copies the audio. Use `--wind-filter` to filter the wind noise of the audio with the public
DeepFilterNet3 model (see `NOTICE`). The model (8 MB) and its inference code (tract) are part of the CLI (the
library feature `wind-filter`). The Windows program is approximately 35 MB.

- ffmpeg decodes the first audio stream to 2 channels at 48 kHz. The output has no other audio streams. The X5 records
  one stream at 48 kHz: stereo, or 4 channels with the setting "360° audio". From 4 channels, the filter uses only
  channel 0 (the sound from all directions) for the two sides, thus the output has no directions. ffmpeg mixes a
  different number of channels to 2 channels.
- The filter writes the filtered audio to `audio.f32` in the work folder: 384 kB for each second of audio (1.4 GB for
  each hour). The encoder encodes it as AAC at 256 kbit/s, 48 kHz, 2 channels. The Insta360 Studio export uses
  128 kbit/s. The X5 records AAC at approximately 190 kbit/s, thus this second encode loses some quality. On 3 clips,
  the difference to the filtered audio (signal-to-noise ratio of the samples) was 20 to 29 dB at 128 kbit/s, 32 to
  40 dB at 192 kbit/s, 39 to 44 dB at 256 kbit/s, and not better at 320 kbit/s.
- The result is not the same as the Studio export: Studio uses its own model, with different weights. The filter
  changes only the frequencies below 200 Hz, and it removes at most 7 dB there (it mixes the input back in at this
  level). We compared 8 clips (14 s to 6 min) with their Studio exports in 5 bands (20 to 100, 100 to 300, 300 to
  1000, 1000 to 4000 and 4000 to 16000 Hz). Studio lowers 20 to 100 Hz by 2 to 9 dB, and on two clips that we
  recorded while walking, also the higher bands by up to 5 dB. With these two values, the sum of the squared
  differences to Studio (in dB) is 85, without the filter 397, and with the model on all frequencies at least 216.
- DeepFilterNet3 is a model for speech. Below 200 Hz, it can also lower the bass of music and the sound of the
  place.
- The filter runs before the stitch, on one processor thread, and the CLI writes its time. On a desktop computer,
  34 s of audio took 1.5 s (approximately 22 times faster than real time, with the load of the model).
- If the file has no audio, the CLI writes a message, and the video has no audio.
- `--wind-filter` does not go with `--bullet-time-view`: that view has no audio.

### Fringe filter

A bright edge (a lamp, a lit sign, the sky between branches) can have a thin purple or blue border, because a lens
focuses the blue light a little differently. Use `--defringe` to remove it. It is off by default.

- As Studio, the CLI filters only a video in which the camera asks for it (ExtraMetadata field 156
  `remove_purple_fringing` = 2). All our videos of the X5 and the X4 Air have this value. The videos of the X4 and the
  X6 do not have the field: the CLI then does not filter, and shows a message.
- The filter changes only the colour, not the brightness. It looks at the frame at a width of approximately 1920 pixels.
- A small network (3,038 weights, 12 kB) finds the fringes. It is our own design, not the network of Studio. We trained it from
  random weights on 6 clips, with the difference between two Studio exports of each clip: with and without the
  fringe filter of Studio. See the [training code and the model card](../training/defringe/README.md).
- Studio also takes the blue out of blue objects near a bright edge, for example a neon tube. This filter keeps them: it
  changes only thin bands of blue, up to approximately 7 pixels at a width of 1920. Thus, a wider fringe stays.
- The filter fades in when it finds fringes in more than 0.1% of the pixels, and it is fully on at 0.2%. A change from off to on takes 30 frames.
- On clips that the network did not learn from, 32% to 38% of the fringe stayed (measured against the change of Studio,
  without the blue objects). On one X4 Air clip, it was 74%. Small pieces of blue sky behind a fence can become slightly grey.
  On one X5 8K clip, the filter took away more blue than Studio did, in 0.4% of the colour samples.
- It runs on the processor. On a desktop with 12 cores, an 8K frame takes approximately 0.15 s: 60 frames took 20 s with the
  filter and 11 s without it.

### Anti-flicker

The library does not have the anti-flicker option of Insta360 Studio. The filter of Studio aligns the frames with a
neural flow model, which the library cannot use. `info` shows where the camera found flicker: `flickerSpansMs` is a
list of `[start, end]` spans in ms from the first frame. Studio filters only the frames in these spans (cut to the
exported range), and offers the option only for a file with spans.

### Output width

The video output is two times as wide as one lens stream, for example 7680x3840 for the 8K video of
the X5. This width keeps approximately the resolution of the lenses. To change it, use `--width`
with a multiple of 4 from 16 to 16384 (a width below 128 needs `--no-denoise`). Many phones and browsers can decode H.264 only to a
width of 4096. For these devices, use `--width 3840`. For an output that is narrower than two lens
streams, ffmpeg scales the lenses down before the stitch.

### Output file

The MP4 file has 360 video metadata (Google Spherical Video V1 and V2). Thus, players that read
this metadata show the video as a sphere. The `moov` box is at the start of the file, thus a player
can start before the full download. If the video of ffmpeg is not an MP4 file that can have the metadata (for example,
a fragmented MP4 from an `--encoder-arg`), the tool keeps it as ffmpeg wrote it and shows a warning: then the `moov`
box is at the end of the file. A `--bullet-time-view` video is flat: it has
no 360 video metadata, and its `moov` box is at the end of the file.

The output keeps the global metadata of the `.insv` file, for example `creation_time`, the audio
and the colour tags (BT.709). The output always has full range.

When the recording has GPS data, the output has its first position, as the video of a phone. Photo programs show the video
on a map with it. Thus, each person who gets the file can see where you made it. To leave the position out, use
`--encoder-arg=-metadata --encoder-arg=location=`.

The tool writes its temporary files in a folder next to the output, not in the system temporary
folder. That folder can be in memory, and a long 8K video can be larger than the memory. Thus,
make sure that the output folder has space for approximately two times the size of the video (and, with
`--wind-filter`, 384 kB for each second of audio).

### Errors

If a part of the recording is damaged, the output has all the frames and stays in step with the audio. A damaged frame
shows the nearest good picture. The CLI then ends with an error that gives a frame shortly before the damage. If ffmpeg
cannot read the end of the recording, the output has only the frames before it, and the error gives the number of these
frames. A copy that did not finish has no trailer at its end: the CLI refuses it.

The CLI knows of damage only from the messages of ffmpeg, and ffmpeg does not find all damage. We damaged one frame at a
time in HEVC streams of the X5:

- A frame that was all zeros: ffmpeg found it in all of 36 tests.
- A frame with zeros in its second half: ffmpeg found it in 70 of 72 tests.
- A small damaged part (4 kB of zeros or of random bytes): ffmpeg found it in 74 of 144 tests, but only in 12 of 48 tests
  with lens streams of 3840x3840 or more. With `--hwaccel cuda`, it found approximately half as many.

Damage that ffmpeg does not find can give wrong pictures without an error: the exit code is then 0.

The video of a damaged recording does not replace an output file that is already there from an earlier run: the new
video stays in the temporary folder next to the output, and the error gives its path.

If the camera did not write a frame, the output repeats the frame before it. This is not an error. If the frame times
of a recording are not usable (the video would be more than 10 times longer than its frames, or the two lens streams end
more than 1 s apart with the same number of frames), the CLI shows a warning and does not use them: each frame of the
recording is one output frame.

If a read of the recording fails while ffmpeg copies or filters the audio (for example, a network drive that drops),
the CLI ends with an error and writes no output. Try again. If the part stays unreadable, `--encoder-arg=-an` makes the
video without audio. Audio that has wrong data, but that ffmpeg can read, is not an error.

If the CLI cannot move the finished video to the output (for example, another program has the output file open), the
video stays in the temporary folder next to the output. The error gives its path. This is also the result if the CLI
cannot add the 360 video metadata (for example, the disk is full): the output file of an earlier run does not change.

If the ffmpeg encoder or decoder stops, the CLI stops with an error that gives its exit status.
A process that the system stopped because of too little memory gives a signal (for example
`signal: 9 (SIGKILL)`). Then use fewer decoder threads or a hardware encoder (see
[Hardware encoding](hardware-encoding.md)).
