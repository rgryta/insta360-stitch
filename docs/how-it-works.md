# How it works

These are the steps from the file of the camera to the panorama. [Comparison](comparison.md) shows the result next to
Insta360 Studio.

1. **Trailer.** Insta360 adds a trailer with records to the end of the JPEG or MP4 file. The
   library reads the headers first. Then it reads only the records that it needs. Thus, a video
   of one hour needs only some MB of reads. A stabilized video also reads the full IMU record
   (approximately 72 MB for one hour at 1 kHz).
2. **Calibration.** As Insta360 Studio (`RenderModelType::GetOffsetInUsed`), the library uses the
   v6 calibration of the file (metadata field 111) if the file has it. For each lens, v6 gives a
   unified (MEI) projection with 13 distortion terms, the center and the rotation. Before the
   projection, the library does the same two changes as Studio:
   - With a lens guard, Studio changes each lens to the lens-guard design (for the X5: lens type
     115, `ins::OffsetConvert::convertOffset` type 0x35). It sets xi and the radial terms of that
     design, and it fits the focal length again (least squares on the angle-to-radius curve of the
     lens, from 0 to 100 degrees; for the X6, only the radius at 90 degrees). For the X5, the image radius becomes
     approximately 2.4 % larger.
   - A video shows only a part of the calibration frame (field 27: 5312 of 5376 pixels). The
     library moves the lens centers for this crop.

   Then the library scales the calibration to the size of the lens image. If ffmpeg makes the lens
   streams smaller before the stitch (a small `--width`), the library scales the model of the full
   stream with the pixel rule of ffmpeg: position u goes to (u + 0.5) k - 0.5. A file without v6 uses
   the v3 calibration (field 54), which is the same projection with 5 distortion terms. A file without v3, or with
   the default v3 of the ONE X2, uses the first calibration (field 5): the radius, the center and the rotation of each lens, and a
   polynomial for the lens type.
3. **Level.** The library integrates the motion sensor data. It gets the mean gravity and makes it
   smooth. Then it uses the value at the time of the first frame. Thus, the horizon is level and
   the sky is up, at all camera angles. For a photo or the first frame, the library decodes only
   the first two minutes after the first frame. A stabilized video uses the full IMU stream and the
   value at the time of each frame. As Insta360 Studio, an IMU stream shorter than 10 s gets one
   gravity, the mean of all its samples, and one levelling rotation. Before the integration, the
   library removes the gyroscope bias that it measures when the camera is still, as Insta360 does.
   As in Studio, the motion sensor has the nominal alignment of the camera body: the rotations of
   the calibration belong to the lenses only.
4. **Projection.** Each output pixel is a ray. The lens model gives the position of each ray in
   the two lenses.
5. **Blend.** As the Studio export, a linear ramp of 6 degrees at 90 degrees from the lens axes
   joins the two lenses. Near the bottom of the camera, the ramp becomes wider, and a mask of each
   lens image removes the parts that show the camera body (from 90.5 degrees straight down). If
   the ramp meets a masked part, the image uses a ramp of 50 degrees.
6. **Colour fusion.** As Studio ("Chromatic Calibration"), the library compares the two
   lenses in a band of 4 rows (approximately 7 degrees) at the seam and corrects the colour of each lens near the seam,
   so that they agree. For a photo, the band samples go through the seam flow (step 7), as in
   Studio. A video gets its own correction for each frame, as in Studio. Use
   `--no-color-fusion` to stitch a video without this step.
7. **Seam flow.** As the Studio photo export, the library finds the parallax between the
   two lenses at the seam: an object near the camera is at a different position in each lens.
   It makes a grey strip of 60 x 1080 pixels along the seam circle for each lens, and calculates
   the optical flow between the two strips in each direction (DIS, ported from OpenCV, with the
   Insta360 changes: masks, flow limits and weights for rows of low texture). In the band of 82 to
   98 degrees from the axis of lens 0, each lens then moves its samples toward the other lens, so
   that the two lenses agree at the centre of the seam. A video uses this flow for each frame (with a
   very small difference in the scale of the strips, see [Cameras](cameras.md)),
   with the mean of the flows of the frames t - 2 to t + 2 for frame t. Studio does the same with a
   neural flow for videos and for photos smaller than 7681 pixels (the 18 MP mode). For a video, the
   library has a neural network of its own (`--seam-model builtin`), and you can supply your own as an
   ONNX file (`--seam-model model.onnx`, see
   [Seam model](seam-model.md)). Use `--no-seam-flow` to stitch a video without this step.
8. **Denoise.** By default (`--no-denoise` turns it off), the library filters the noise of a video as the Studio block
   denoise does: it averages each frame with the 3 frames before and after it, along the motion of each
   block of 16 x 16 pixels, with a weight that is lower for pixels that differ more. The setting comes from the
   ISO and the recording mode, as in Studio. The CLI and the packages (except iOS) do it on the GPU when there is
   one, with the same result.

For the measured difference to Insta360 Studio, see the
[validated camera matrix](cameras.md).

## Video orientation

Each frame of a video has its own rotation. The library integrates the motion sensor for the full
recording and levels it with the gravity, as for a photo (Insta360 uses the same integration for
X5 video: attitude filter 10, `BRUTE_INTEGRATE`). The time of each frame is as in Insta360
(`GyroTimeConverter`): the middle of its exposure (the exposure table gives the end of each
exposure and its duration) plus the gyro delay of the metadata (field 28, 1.6 ms on the X5). Frame
0 is the exposure that ends at the first-frame time of the metadata. Lens 1 uses its own exposure
table (record 0xc00) if the file has one. With these times, the rotation of each frame agrees with
the export of Insta360 Studio: on 8K, 5.7K and 4K clips, the remaining difference is
0.2 degree or less, also in fast turns.

Lock is the Studio export with "Direction Lock" off (`kStill`): the view direction stays fixed in
the world. The gyroscope has a small drift, thus the direction can turn slowly in a long video.
Follow is the Studio export with "Direction Lock" on (`kZDirectional`): the view turns with the
heading of lens 1 (the ray to the centre of its image), smoothed as in Studio: one sample for each
frame, a centred mean over 3 s and 300 passes of a 3-tap mean. Where the lens axis points within
30 degrees of the vertical, the heading of the camera up axis bridges the gap. On a 70 s 8K/30 clip,
Follow agrees with the Studio export within 0.2 degree.

## Rolling shutter

The sensor reads its rows one after the other: the time from the first to the last row is the
rolling shutter time of the metadata (field 25: 21.2 ms at 8K, 9.2 ms at 5.7K/60, 5.5 ms at
4K/120). If the camera turns, each row sees the scene from a different direction. As Insta360
Studio (`FlowstateRender2::backMapPoint`), the library gives each row of each lens its own time,
`t - sweep / 2 + sweep * v / size`, with v the row in that lens image (the top row is the first)
and size its number of rows. A Bullet Time stream has only the lower half of the rows of each lens,
and the sweep (4.6 ms at 120 fps) is for these rows only.
For each grid point, the rotation at the frame time gives the row in each lens. Then the rotation
at the time of that row gives the position in that lens. The view correction of the frame (Lock,
Follow or Off) stays the same for all its rows. On the test clips, this makes the output nearer
to the Studio export. Use `--no-rolling-shutter` to stitch without this correction.

## Frame stitch

The stitch of each frame calculates the exact lens model on a grid, with the rotation of the
frame: one ray for each 8 x 8 output pixels at 7680 x 3840 (approximately 0.375 degree), and one
ray for each pixel up to a width of 960. Between the grid points, the library interpolates the lens positions
linearly, because they change slowly. Thus, an 8K frame needs trigonometry for only 1/64 of its
pixels. Outside the seam, only one lens is sampled. The chroma samples (4:2:0, left siting) use the
same grid. Insta360 Studio uses a similar design on the GPU: a lens lookup map and a rotation
matrix for each frame.

The grid agrees with the lens model within 0.02 pixel, and a frame is within 0.01 level (mean) of
the exact stitch of each pixel.

For a video without stabilization, the library can also make remap planes for an ffmpeg-only
pipeline (`video_maps`). They take less than one second for a 7680x3840 video, and they use
approximately 265 MB at this width.

With the feature `gpu`, `FrameStitcher::gpu_video` does the same steps on the GPU: the grid, the colour gains of the
grid points, the seam blend and the colour fusion. The CLI uses it when there is a GPU. The photo stitch also runs on
the GPU (`Stitcher::photo_gpu`, `GpuStitcher`). To use the processor, give `--gpu off` or set the environment variable
`INSTA360_STITCH_NO_GPU`. If the GPU gives an error, try `--gpu off`.
