# Viewer

`insta360-stitch-viewer` is a window that shows the photos and the videos of the camera as a 360-degree view. It
stitches the picture when it shows it: you do not export a file first.

Each [release](https://github.com/rgryta/insta360-stitch/releases) has the viewer for Linux, macOS
and Windows (`insta360-stitch-viewer-<version>-<system>`). The programs are not signed: Windows and macOS show a warning
at the first start. The program for Linux needs glibc 2.35 or later (Ubuntu 22.04, Debian 12). You need a GPU (Vulkan,
DirectX 12 or Metal). For videos, `ffmpeg` and `ffprobe` (version 5.1 or later) must be on the `PATH`. Ubuntu 22.04 has an
older version.

To build it, you need Rust 1.95 or later. On Linux, you also need the development files of ALSA (`libasound2-dev` on
Debian and Ubuntu).

```sh
cargo run --release -p insta360-stitch-viewer                                     # An empty window
cargo run --release -p insta360-stitch-viewer -- VID_20260101_100000_00_001.insv  # Opens the file
```

Select **Open**, drop a file on the window, or give the file on the command line. On Linux with Wayland, a drop does
nothing: use **Open**. The viewer opens `.insp`, `.jpg`,
`.insv` and `.lrv` files of the [supported cameras](cameras.md). It finds the other files of a recording by their names,
in the same folder: the second lens, the next parts of a split recording and the small copy (`.lrv`). If it cannot join
one of the parts, it shows the parts before that one, and a note gives the reason. If it cannot show a file, the window
gives the reason.

| Control | Result |
|---|---|
| Drag the picture | Turns the view |
| Mouse wheel | Zooms, from 30 to 120 degrees |
| Double-click the picture | Sets the first view again |
| Space | Plays or stops |
| M | Sound off or on |
| Left, Right | Goes one frame back or forward |
| Home, End | Goes to the first or the last frame |
| Drag the timeline | Goes to that time |
| **Dive case above water** | For a file of the X4 in its dive case: uses the lens model for above water. Without it, the picture has the lens model for under water. The video starts again. |

## The sound

A play has the sound of the file, and the picture follows the sound. "360° audio" plays the sound from all directions:
the sound does not turn with the view. If there is no sound device, or if it goes away, the video plays without sound.
If the computer is too slow for the picture, the sound has gaps.

## The quality of the picture

- **During a drag on the timeline**, the picture comes from the small copy. Without a small copy, it is the key frame
  before that time, thus the picture can be 1 or 2 seconds early.
- **When you stop**, the viewer stitches the frame of the recording with the seam correction and the colour fusion. It
  does not remove the noise.
- **During the play**, the picture comes from the small copy. **Full quality** plays the recording itself, with a width
  of 3840 pixels. If the computer is too slow for this, the viewer does not show all the frames, and the time stays
  correct.

During a drag and a play, the GPU draws the view directly from the two lens pictures (see
[Live view](library.md#live-view)), without the seam correction and the colour fusion. An object near the camera can then be
double at the seam until you stop.

The camera does not write a small copy in all modes. If you copy only the `.insv` file to the computer, the viewer uses
the recording for all these pictures.
