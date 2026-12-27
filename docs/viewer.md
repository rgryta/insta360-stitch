# Viewer

`insta360-stitch-viewer` is a window that shows the photos and the videos of the camera as a 360-degree view. It
stitches the picture when it shows it: you do not export a file first. It has no sound.

There is no download yet. To build it, you need Rust 1.95 or later and a GPU (Vulkan, DirectX 12 or Metal). For videos,
`ffmpeg` and `ffprobe` must be on the `PATH`.

```sh
cargo run --release -p insta360-stitch-viewer                                     # An empty window
cargo run --release -p insta360-stitch-viewer -- VID_20260101_100000_00_001.insv  # Opens the file
```

Select **Open**, drop a file on the window, or give the file on the command line. The viewer opens `.insp`, `.jpg`,
`.insv` and `.lrv` files of the [supported cameras](cameras.md). It finds the other files of a recording by their names,
in the same folder: the second lens, the next parts of a split recording and the small copy (`.lrv`). If it cannot show
a file, the window gives the reason.

| Control | Result |
|---|---|
| Drag the picture | Turns the view |
| Mouse wheel | Zooms, from 30 to 120 degrees |
| Double-click the picture | Sets the first view again |
| Space | Plays or stops |
| Left, Right | Goes one frame back or forward |
| Home, End | Goes to the first or the last frame |
| Drag the timeline | Goes to that time |

## The quality of the picture

- **During a drag on the timeline**, the picture comes from the small copy. Without a small copy, it is the key frame
  before that time, thus the picture can be 1 or 2 seconds early.
- **When you stop**, the viewer stitches the frame of the recording with the seam correction and the colour fusion. It
  does not remove the noise.
- **During the play**, the picture comes from the small copy. **Full quality** plays the recording itself, with a width
  of 3840 pixels and without the seam correction. If the computer is too slow for this, the viewer does not show all
  the frames, and the time stays correct.

The camera does not write a small copy in all modes. If you copy only the `.insv` file to the computer, the viewer uses
the recording for all these pictures.
