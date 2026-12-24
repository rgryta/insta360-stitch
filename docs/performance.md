# Performance

## Photos

The CLI stitches a photo of 11904x5952 pixels on the processor in approximately 2.1 s (1.2 s on the GPU). This time includes the JPEG
decode and encode, on a desktop computer with 24 threads. The rows are independent, thus the
library uses all processor cores. The JPEG encode uses the same threads: each row of blocks is a stripe that
ends with a restart marker, thus the threads encode stripes at the same time. With one stitch thread (`--threads 1`), the CLI takes 16 s. The seam flow and the colour
fusion are calculated one time for each photo (0.4 s for the seam flow, on one thread).

The CLI needs approximately 240 MB of memory for this photo (310 MB with the GPU). The decoded source uses 212 MB.
On the processor, the CLI stitches 64 rows at a time (256 rows on the GPU) and gives them directly to the JPEG encoder. Thus, it does not keep
the full output in memory.

## Videos

The stitch of one 8K frame (7680x3840, yuv420p):

| Computer | 1 thread | All threads |
|---|---|---|
| Desktop, 24 threads | 0.6 s | 53 ms |
| Intel Core 3 N355, 8 cores, with other services running | 1.2 s | approximately 0.45 s |

The stitch needs approximately 200 MB of memory at 8K. ffmpeg needs more (see
[Hardware encoding](hardware-encoding.md)).

The full `video` command, with the commands of
[Hardware encoding](hardware-encoding.md):

| Computer | Video | Speed, stitch on the processor | Speed, stitch on the GPU | Peak memory |
|---|---|---|---|---|
| Desktop, 24 threads, RTX 4070 Ti, NVENC | 8K, 24 fps | 2.7 frames/s | 8.1 frames/s | 4.7 GB |
| Desktop, NVENC | 5.7K, 60 fps | 4.6 frames/s | 14.2 frames/s | 2.8 GB |
| Desktop, NVENC | 4K, 120 fps | 8.0 frames/s | 16.6 frames/s | 1.5 GB |
| Desktop, libx264 (the default) | 8K, 24 fps | 1.9 frames/s | 3.3 frames/s | 11.4 GB |
| Intel Core 3 N355, VAAPI, `--threads 6`, other services running | 8K, 24 fps | 0.4 frames/s | 0.8 frames/s | 2.3 GB |
| Intel Core 3 N355, VAAPI, `--width 1920`, other services running | 5.7K, 60 fps | 2.5 to 2.9 frames/s | 6.8 to 6.9 frames/s | 0.7 GB |

The rows include the denoise, which is on by default (see [the CLI documentation](cli.md#denoise)).
The denoise runs on the same processor or GPU as the stitch. At 8K, the denoise is the slowest step. Without the
denoise (`--no-denoise`), an 8K video goes at 6.6 frames/s (processor) and 9.7 frames/s (GPU) on the desktop with
NVENC, and at 1.1 and 4.5 frames/s on the N355. The integrated GPU of the N355 is slow for the denoise: with the
denoise, an 8K video takes 5 times as long. The denoise uses approximately 400 MB more memory at 8K.
With libx264, the encoder is also slow. The seam flow
of each frame (approximately 0.1 s) runs on two threads at the same time as the stitch of an earlier
frame. On the desktop with NVENC, an 8K video took 30% more time with the seam flow than with
`--no-seam-flow` (measured one after the other), and the CLI keeps 3 more decoded frames (130 MB at 8K). All rows were measured
on 2026-12-21 (peak memory of the CLI and ffmpeg together, with the stitch on the processor). During the N355 runs, the
load average was 22 to 28 (the other services and the test). With the stitch on the GPU (the default when
there is one), 120 frames of 8K take 13 s in place of 46 s on the desktop (NVENC), and 157 s in place
of 247 to 302 s on the N355 (VAAPI and QSV, other services running). Without the denoise, they take 11 s in place
of 18 s on the desktop, and 31 s in place of 104 s on the N355. See [the CLI documentation](cli.md#video).
