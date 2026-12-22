# Comparison with Insta360 Studio

These pictures show the same files, stitched with this library and with Insta360 Studio. The camera is an Insta360 X5
with the premium lens guard. The pictures have no edits except the crop, the scale and the labels.

| | This library | Insta360 Studio |
|---|---|---|
| Version | `main` of 2026-12-21 and 2026-12-22, after 0.0.4 | 6.0.8 for Windows |
| Photos | `insta360-stitch photo in.insp out.jpg --quality 98` | "Panoramic photo", default settings ("Optical Flow Stitching") |
| Video | `insta360-stitch video in.insv out.mp4 --stabilization follow --studio-encode=hevc_nvenc` | "360 Video", default settings ("AI Stitching", "Direction Lock" on) |

"No seam correction" is this library without the seam flow: `--no-seam-flow` for the video, and a changed build for the
photos (the CLI has no option for this).

## Panorama

A photo of 11904x5952 pixels, made smaller here:

![A terrace with a wooden deck and trees, from insta360-stitch and from Insta360 Studio](images/panorama-terrace.jpg)

![Mist between mountains and pine trees, from insta360-stitch and from Insta360 Studio](images/panorama-mist.jpg)

## Where the seam is

Each lens sees a little more than one half of the scene. The two halves meet on a circle around the camera. In the
panorama, this circle is a wave. The bright pixels are those that the seam correction changes:

![The terrace panorama with bright pixels along the seam](images/seam-map.jpg)

## At the seam

These crops have the full size of the photo or the video.

A pine branch near the camera. Without the correction, the needles are blurred, because the two lenses see them at
different positions:

![Pine needles: no seam correction, insta360-stitch, Insta360 Studio](images/seam-pine.jpg)

A roof and houses far away. Here the lenses almost agree, and the correction is small:

![A roof and houses: no seam correction, insta360-stitch, Insta360 Studio](images/seam-roof.jpg)

The brake lever of a motorcycle, from the 8K video. Without the correction, the lever has a gap:

![A brake lever: no seam correction, insta360-stitch, Insta360 Studio](images/seam-lever.jpg)

## Video

A view of 95 degrees to the side, with the seam at the mirror. The video is stabilized:

![A motorcycle ride through a forest: insta360-stitch and Insta360 Studio](images/ride.webp)

The brake lever:

![A brake lever: no seam correction, insta360-stitch, Insta360 Studio](images/clip-lever.webp)

The edge of the mirror and the paving behind it, at half speed:

![A mirror and paving: no seam correction, insta360-stitch, Insta360 Studio](images/clip-paving.webp)

## Where Studio is better

A shoe near the camera, on the seam. With this library, the toe of the shoe on the right has a double edge. With
Studio, it is cleaner:

![Two shoes: no seam correction, insta360-stitch, Insta360 Studio](images/seam-shoe.jpg)

Objects very near to the camera are the most difficult for the seam correction. The
[validated camera matrix](cameras.md#not-implemented) gives the functions of Studio that this library does not have.

## Measured difference

The mean absolute difference to the Studio export, in levels (0 to 255, all channels; lower is nearer). "At the seam" is
the area that the seam correction changes.

| File | Full image | At the seam, no correction | At the seam, this library |
|---|---|---|---|
| Photo of the terrace | 0.80 | 7.78 | 1.68 |
| Photo of the mist | 0.72 | 6.83 | 1.44 |
| Photo of the shoes | 2.06 | 11.09 | 2.17 |
| Video, one frame | 6.89 | - | - |

The value of the video is higher because the asphalt and the leaves have much fine texture, and each program filters and
encodes it differently. On frames made 8 times smaller, the difference is 3.47. The
[validated camera matrix](cameras.md) has the measurements of more modes.
