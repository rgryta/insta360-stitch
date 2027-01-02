# Library

The core does not decode images, encode images or run ffmpeg. It reads the trailer from a
seekable source and stitches decoded pixels. For a stabilized video, `Recording` and `VideoStitcher` stitch
each decoded frame with its own rotation (see [Video](#video)).
The `Denoiser` filters the noise of stitched video frames. It is in all packages, but not in the iOS library. Thus, the core stays small, and your
application keeps its image pipeline and its transcode settings. The `Denoiser` runs on the GPU when there is
one, with the same bytes as on the processor. In Rust, this needs the feature `gpu` (see [Rust](#rust)). The packages
for Node.js, Python, Kotlin and Java have it. To use the processor, give the GPU option `off` (see
[The GPU option](#the-gpu-option)) or set the environment variable `INSTA360_STITCH_NO_GPU`. The read-only property `gpu` gives the name of the GPU, or null when the processor filters
the frames. Then `gpuReason` (Python: `gpu_reason`) gives the reason: no GPU, a GPU that cannot do it (for example
too few storage buffers), the GPU option `off`, `INSTA360_STITCH_NO_GPU`, or, in Rust, a build without the feature `gpu`. The full photo stitch also runs on the GPU when there is one;
see [Photo stitch on the GPU](#photo-stitch-on-the-gpu).

The X3, the ONE X2 and the ONE X write a video as one file for each lens. Open the `_00_` file: it has the metadata and
the stream of lens 0. The `_10_` file has the stream of lens 1. In the files of the other cameras, the first video stream
is lens 1 and the second is lens 0.

## Rust

```sh
cargo add insta360-stitch                  # The processor only
cargo add insta360-stitch --features gpu   # Also the GPU
```

The core needs Rust 1.91 or later. The default feature `parallel` uses all processor cores (rayon). The feature `gpu`
adds the GPU path (wgpu with Vulkan, DirectX 12 or Metal). Without it, `GpuStitcher` and `GpuPhoto` do
not exist, and the GPU option has no effect.

The feature `wind-filter` is off by default. It adds the module `wind_filter`: `filter_audio(read, write)` filters
the wind noise of audio with the public DeepFilterNet3 model (see `NOTICE`). The input is interleaved stereo samples
at 48 kHz, as 32-bit floats in little-endian byte order (`CHANNELS`, `SAMPLE_RATE`). The output has the same format
and the same number of samples, at the same times. The function returns the number of samples of each channel. The
model is 8 MB, and its inference code (tract) adds approximately 28 MB to a program (17 MB when tract is built for
size, as the release profile of this repository does: `opt-level = "s"` for the tract packages). The CLI uses this
feature for `--wind-filter`. The packages for Node.js, Python, Kotlin and Java do not have it. For Windows on ARM,
tract compiles its assembly files with clang: clang must be on the `PATH`. The result is not the same as the wind
filter of Insta360 Studio.

The feature `seam-model` is off by default. It adds `SeamModel`: a neural network for the seam flow of a video (see
[Seam model](seam-model.md)). `SeamModel::builtin()` gives the network of this project, which is in the library.
`SeamModel::open(path)` reads and checks an ONNX file of your own. A clone is cheap and shares the network.
With `seam_model` of the `FrameOptions`, `VideoStitcher` uses the network in place of the DIS flow. With `seam_mix`, it mixes the network flow with the
DIS flow (see [Seam model](seam-model.md#mix-with-the-dis-flow)). The feature uses tract, as `wind-filter`, and
has the same limits: Windows on ARM needs clang. The CLI uses it for `--seam-model`. The packages for Node.js, Python,
Kotlin and Java have it. `SeamModel::named(name)` takes `builtin` or a path, as the CLI.

`Defringer` removes the purple fringes from the frames of a stitched video, in place:
`Defringer::new(width, height, ten_bits)`, then `apply(frame)` for each frame in order, after the denoise. `Trailer::studio_defringes` tells whether the camera asks
for it. All packages have it, also the iOS library.

The main entry points: `read_trailer` reads the trailer from a seekable source, and `Stitcher::new` makes the stitcher.
Then use `Stitcher::photo`, `photo_into` or `photo_bands` for a photo, `Stitcher::frame_stitcher` for a
video. Give it the size of the lens streams in the file and the `FrameOptions`: the output width, the new size if you
scale the streams down before the stitch (`scaled_lens_size`), the lenses of a small copy (`.lrv`), and 10 bits. For
frames with 10 bits, also give `ten_bits` to `Denoiser::new`. A frame then has 2 bytes for each sample, the low byte first (`yuv420p10le` of ffmpeg), with
full range. The packages for Node.js, Python, Kotlin and Java have it too.

`Recording::open` prepares the camera data of a full video recording, as the CLI does. Give it the files of the
recording (`RecordingPart::open`) and the options (`RecordingOptions`). The number of frames and the frame rate can be `None`:
they then come from the header of the file. The parts of a split recording become one recording. The result has the `stitcher`, the range of output frames that Insta360 Studio keeps (`first`), and the
rotation of each frame of that range (`rotations`). Output frame n is at the time n / fps. When the camera did not write
a frame, show the frame before it again: the filter `fps` of ffmpeg does this, but not at the end of a file (see
[Video](#video) for the filter). If `file_times` is `false`, the
frame times of the files are not usable: use each frame of the files as one output frame. `notes` has the messages for
the user. `decoder_args` and `encoder_args` give the arguments of ffmpeg (see
[The arguments of ffmpeg from the library](#the-arguments-of-ffmpeg-from-the-library)). The packages for Node.js, Python, Kotlin and Java have it too.

`VideoStitcher` stitches the frames of a video with the seam flow and the colour fusion, on the GPU when there is one.
Give it a `FrameStitcher` and the rotations of a `Recording`. `push(frame)` takes the decoded frames in order and gives
the stitched frames in the same order: the first one comes with the fourth frame, or one frame later on the GPU. This is
because the stitch of a frame runs at the same time as the seam flow of a later frame. Without the seam flow, the first
one comes with the first frame, or one frame later on the GPU. After the last frame, call `finish()` until it gives
`None`. For a jump, `frame(n, picture)` gives frame n at once, and `seek(n)` starts the sequence again at frame n. A
frame of a jump can be a little different at the seam, because its seam flow does not use the frames near it and its
colour fusion does not use the frames before it. On the processor, the sequence is the same to the byte as the video of
the CLI without the denoise. Push the stitched frames into a `Denoiser` for the denoise. The packages for Node.js, Python, Kotlin and Java have it too. The iOS library
stitches on the processor.

`LiveView` gives the data to draw a video or a photo on a screen without a stitch of the full sphere (see
[Live view](#live-view)). The packages for Node.js, Python, Kotlin and Java have it too, also the iOS library.

`video_key_samples` gives the numbers of the key frames of a video track. A decoder gives such a frame faster than the
other frames: use it for a fast picture while a user moves along the timeline.

`read_preview` and `preview_rgb` give the camera preview. `Stitcher::photo_of_bracket` merges the photos of an HDR
bracket and stitches the result (`merge_bracket` only merges them). `Trailer::gps_track` and
`Trailer::gpx` give the GPS track, and `Trailer::highlights_ms` gives the highlight marks. The marks of a TimeShift are in
the time of the recording, not in that of its shorter video: `Recording::highlights_ms` gives the time of the video.
All packages have these functions. For the functions that group the files and read the header of a video, see
[The files of the camera](#the-files-of-the-camera). See the API documentation on docs.rs.

## Node.js

```js
import sharp from 'sharp';
import { Insta360File } from '@cradgear/insta360-stitch';

const path = 'IMG_20260101_100000_00_002.insp';
const file = await Insta360File.open(path); // Does not stop the event loop
if (file.stitchable) {
  const { data, info } = await sharp(path).raw().toBuffer({ resolveWithObject: true });
  const stitched = await file.stitchPhoto(data, info.width, info.height, info.channels); // Does not stop the event loop
  await sharp(stitched, { raw: info }).jpeg({ quality: 95 }).toFile('out.jpg');
} else {
  console.log(file.unsupportedReason);
}
```

`await file.preview()` gives the small equirectangular preview that the camera stitched, as
`{ width, height, rgb }`. Use it as a poster or a thumbnail, or when `file.stitchable` is false.
`file.previewSize` is `null` if the file has no preview.

```js
const { width, height, rgb } = await file.preview();
await sharp(rgb, { raw: { width, height, channels: 3 } }).jpeg().toFile('poster.jpg');
```

`await addSphericalMetadata(ffmpegOutput, finalOutput)` adds the 360 video metadata to a stitched video. Do not use
`-movflags +faststart` in ffmpeg, because `addSphericalMetadata` also moves the `moov` box to the
start. `addSphericalMetadata` refuses a fragmented MP4 file (`-movflags frag_keyframe`), and a file a little smaller than
4 GB with 32-bit data offsets. It writes a
temporary file next to the output and renames it. Thus, after an error, the output did not change.

Do not change or transfer the input buffer of `stitchPhoto`, `stitchPhotoBand`, `stitchPhotoBands`, `stitchBracket`, `addPhotoMetadata`, `Denoiser.push`,
`Defringer.apply` or a `VideoStitcher` until the promise is done: they read the buffer without a copy.

Each stitch uses one thread of the libuv thread pool until it is complete. The pool has 4 threads.
To make it larger, set `UV_THREADPOOL_SIZE`.

The package needs Node.js 18 or later. Other members of `Insta360File`: `localTime`, `offsetState`, `isPureVideo`, `isHdr` and
`iso`. The module also has `cameraUtcOffsetMinutes(localTime, utcUnixSeconds)`. A `Denoiser` has `frameBytes`, the size of one frame.

### Stabilized video

See [Video](#video) for the input frames and the ffmpeg command.

```js
import { Recording } from '@cradgear/insta360-stitch';

const parts = [{ path: 'VID_20260101_100000_00_001.insv' }]; // One for each file of the recording
const recording = await Recording.open(parts);
const video = await recording.videoStitcher(3840); // The size of the lens streams in the file
for await (const frame of framesOf(decoder.stdout, video.inputFrameBytes)) {
  const stitched = await video.push(frame); // A Buffer, or null for the first 3 frames (4 on the GPU)
  if (stitched) encode(stitched);
}
for (let last; (last = await video.finish()); ) encode(last);
video.close();

// Cuts the output of ffmpeg into frames.
async function* framesOf(stream, size) {
  let frame = Buffer.allocUnsafe(size);
  let used = 0;
  for await (const chunk of stream) {
    for (let at = 0; at < chunk.length; ) {
      const copied = chunk.copy(frame, used, at);
      at += copied;
      used += copied;
      if (used === size) {
        yield frame;
        frame = Buffer.allocUnsafe(size);
        used = 0;
      }
    }
  }
}
```

`recording.first` and `recording.count` are the range of frames that Insta360 Studio keeps: decode only these frames.
The second argument of `Recording.open` is the frame rate, and a part can have a `frameCount`. Without them, they come from the
header of the file. The third argument has the options `stabilization` (`'lock'`, `'follow'` or `'off'`),
`rollingShutter`, `start`, `end`, `cameraTrim`, `bulletTimeView` and [`diveCase`](#dive-case). The options of `videoStitcher` are `width`,
`scaledLensSize`, `smallCopy`, `tenBits`, `seamFlow`, `colorFusion`, `seamModel`, `seamMix` and `gpu`.

For a jump, `await video.frame(n, frame)` gives frame n of the range at once, and `await video.seek(n)` starts the
sequence again at frame n (see [A stitched frame for each position](#a-stitched-frame-for-each-position)). `video.gpu` and `video.gpuReason` tell which one stitches the frames. As for the `Denoiser`,
await each call before the next call, and call `close()` at the end.

### The data of a recording

```js
file.isTimeShift; // true for a TimeShift (hyperlapse) recording
file.isBulletTime;
file.highlightsMs; // The highlight marks, in ms from the first frame: [500, 3033.333]
file.gpsTrack(); // [{ timeMs, latitude, longitude, altitude }, ...]: one point for each second, empty without GPS data
const gpx = file.gpx(); // The text of a GPX file, or null without GPS data
if (gpx) await writeFile('track.gpx', gpx);
```

`timeMs` is the UTC time in ms from 1970-01-01. The positions are smooth, as in the GPX file of Insta360 Studio. For the
positions as the camera recorded them, use `gpsTrack(false)` and `gpx(false)`.

### HDR bracket

`stitchBracket` merges the photos of an HDR bracket (3 or more exposures) and stitches the result, as Insta360 Studio.
Give the decoded RGB pixels (3 channels) of all the photos, in any order. Use the file of the first photo: the output has
its level. A bracket of 2 photos gives the "unsupported" error.

```js
const file = await Insta360File.open(paths[0]);
const raws = await Promise.all(paths.map((path) => sharp(path).removeAlpha().raw().toBuffer()));
const stitched = await file.stitchBracket(raws, width, height);
```

### Purple fringes

`Defringer` removes the purple fringes at bright edges from the frames of a stitched video. Use it after the denoise when
`file.studioDefringes` is `true`: then Insta360 Studio does it too. The frames are as for the `Denoiser`, and each call
gives the frame that you pushed. The input does not change. For frames with 10 bits (`yuv420p10le`), set the third argument to `true`.

```js
const defringer = new Defringer(7680, 3840);
for (const frame of frames) encode(await defringer.apply(frame));
defringer.close();
```

### Denoise

`Denoiser` is the block denoise of the CLI (on by default there): a temporal filter of stitched frames. A frame is planar
YUV 4:2:0 with 8 bit samples (`width * height * 3 / 2` bytes: Y, then U, then V). For frames with 10 bits
(`yuv420p10le`), set the sixth argument to `true`. Push the frames in order. The
filtered frame n comes out when you push the frame n + 3, and `finish` gives the last 3.

```js
import { Denoiser } from '@cradgear/insta360-stitch';

const denoiser = await Denoiser.create(7680, 3840); // The size of the frames: even, at least 64
for (const frame of frames) {
  const filtered = await denoiser.push(frame); // A Buffer, or null for the first 3 frames
  if (filtered) encode(filtered);
}
for (let last; (last = await denoiser.finish()); ) encode(last);
denoiser.close();
```

A `Denoiser` holds native memory and GPU memory (hundreds of MB for an 8K video), and the garbage collector does not
know its size: call `close()` after the last frame. After an error in the loop, close it too (`try`/`finally`).
`close()` returns immediately. The memory is free a moment later, when a thread of the libuv pool has released it.

Await each call before the next call: a call during another call is an error, because the frames have an order. Each
call uses a thread of the libuv pool. The optional third argument is the strength (1 by default). `Denoiser.create`
starts the GPU on the libuv pool too; `new Denoiser(...)` does the same work, but it stops the event loop until the
GPU is ready. `denoiser.gpu` and `denoiser.gpuReason` tell which one filters the frames.

Insta360 Studio sets the filter from the recording mode, the frame size and the ISO. `file.denoiseSettings(lensSize,
fps)` gives the same setting (`lensSize` is the width of a lens stream of the file), as the CLI uses it. Give it as
the fourth argument; the third argument (the strength) then multiplies it. When `file.studioDenoises` is `false`, the
camera chip already filtered the video in time, and Studio does not denoise it (the CLI then does not filter).

```js
const settings = file.denoiseSettings(3840, 29.97); // file is an Insta360File
const denoiser = await Denoiser.create(7680, 3840, 1, settings);
```

## Browser

`@cradgear/insta360-stitch-web` is the library for web pages. It is WebAssembly: the file stays on the
computer of the user, and you do not need a server for the stitch. It stitches photos, without the GPU, and it gives the
data to play a video in a live view. [This page](https://rgryta.github.io/insta360-stitch/)
uses it (its code is in [`site/`](https://github.com/rgryta/insta360-stitch/tree/main/site)).

```js
import { init, Insta360File, addPhotoMetadata } from '@cradgear/insta360-stitch-web';

await init(); // Loads insta360-stitch.wasm from the folder of index.js
const file = await Insta360File.open(blob); // The File of an <input type="file">
if (file.unsupportedReason) throw new Error(file.unsupportedReason);

const picture = await createImageBitmap(blob);
const { width, height } = picture;
const context = new OffscreenCanvas(width, height).getContext('2d');
context.drawImage(picture, 0, 0);
const raw = context.getImageData(0, 0, width, height);
raw.data.set(file.stitchPhoto(raw.data, width, height, 4));
context.putImageData(raw, 0, 0);

const jpeg = await context.canvas.convertToBlob({ type: 'image/jpeg', quality: 0.95 });
const done = await addPhotoMetadata(new Uint8Array(await jpeg.arrayBuffer()), blob);
```

- **Use a Worker.** A stitch uses one thread and stops the page until it is complete: approximately 30 seconds for a photo of
  the X5 in full size. To use more processor cores, start some Workers and give each one a part of the rows (`firstRow` and
  `endRow` of `stitchPhotoBands`). With 4 Workers, the same photo needs approximately 7 seconds.
- **Memory.** Each Worker has its own copy of the photo: approximately 600 MB for a photo of the X5 in full size. On a phone,
  use fewer Workers or make the photo smaller first.
- **At once.** `liveView` shows the photo without a stitch (see [Live view](#live-view)).

For a video, `Recording` reads the headers and the motion data, and the browser decodes the pictures:

```js
const recording = await Recording.open(blob); // For the X3, the ONE X2 and the ONE X: also the file of the second lens
const view = recording.liveView();
const videos = recording.lensVideos.map((lens, n) => {
  const video = document.createElement('video');
  Object.assign(video, { src: URL.createObjectURL(lens), muted: n > 0, playsInline: true });
  return video;
});
videos[0].requestVideoFrameCallback((now, { mediaTime }) => {
  const points = view.points(directions, Math.round(mediaTime * recording.fps));
  // Draw the mesh with the two videos as textures: texImage2D takes a <video>.
});
```

- **One `<video>` for each lens.** A browser plays only the first video track of a file. Thus each item of `lensVideos` is the
  same file with only the track of its lens. It does not copy the data. A small copy (`.lrv`) has one video with the two lenses.
- **Keep them together.** The two videos can be some frames apart. Show two pictures of the same frame, and change the
  `playbackRate` of the second video a little. [`site/player.js`](https://github.com/rgryta/insta360-stitch/blob/main/site/player.js)
  does this.
- **H.265.** Most cameras record H.265. Chrome, Edge and Safari play it on most devices. The small copies are H.264, which
  each browser can play.

## Python

```python
from PIL import Image
from insta360_stitch import Insta360File, UnsupportedError

file = Insta360File("IMG_20260101_100000_00_002.insp")
source = Image.open("IMG_20260101_100000_00_002.insp").convert("RGB")
stitched = file.stitch_photo(source.tobytes(), *source.size)  # Releases the GIL
Image.frombytes("RGB", source.size, stitched).save("out.jpg", quality=95)
```

These operations also have an async form: `Insta360File.open_async`, `stitch_photo_async`,
`stitch_photo_band_async`, `preview_async` and `add_spherical_metadata_async`. These are native
coroutines. They do the work on a different thread, thus the event loop does not wait:

```python
stitched = await file.stitch_photo_async(source.tobytes(), *source.size)
```

Each async call starts its own thread and allocates its own output. Thus, `asyncio.gather` over
many photos stitches all of them at the same time and needs memory for all of them. To limit the
memory, use an `asyncio.Semaphore`. The library works on as many photos at the same time as the processor has
threads (32 at most). The other calls wait for their turn. If you cancel an async call, the work continues to the end on
its thread, and the result is not used. Do not change its input buffer until that work is complete.

The sync forms release the GIL. Thus, you can also use them from many threads at the same time.

On Linux, do not use the start method `fork` of `multiprocessing` (the default before Python 3.14) if the parent process
stitched before: the threads of the library are not in the child process, and a stitch in it can wait and never end. Use
`multiprocessing.get_context("spawn")` or `"forkserver"`.

The Python package has a wheel for the free-threaded Python 3.14t. For a later free-threaded version, build the
package from the source code. In free-threaded Python, the module does not turn the GIL on. Free-threaded Python 3.13t is not supported, because PyO3 does not
support it. For all other Python versions from 3.11, one `abi3` wheel is sufficient.

The stitch functions of the Python package accept `bytes`, `bytearray`, `memoryview` and C-contiguous
`uint8` arrays, for example NumPy arrays. They read the data without a copy. Do not change the data
while the function runs.

Other members of `Insta360File`: `preview()` and `preview_size` (the small preview of the camera), `local_time`,
`offset_state`, `is_pure_video`, `is_hdr` and `iso`. The module also has
`camera_utc_offset_minutes(local_time, utc_unix_seconds)`. A `Denoiser` has `frame_bytes`, the size of one frame.

### Stabilized video

See [Video](#video) for the input frames and the ffmpeg command.

```python
from insta360_stitch import Recording, VideoStitcher

recording = Recording(["VID_20260101_100000_00_001.insv"])  # The path of each file of the recording
video = VideoStitcher(recording, 3840)  # The size of the lens streams in the file
while frame := decoder.stdout.read(video.input_frame_bytes):
    stitched = video.push(frame)  # None for the first 3 frames (4 on the GPU)
    if stitched:
        encode(stitched)
while last := video.finish():
    encode(last)
```

`recording.first` and `recording.count` are the range of frames that Insta360 Studio keeps: decode only these frames.
The second argument of `Recording` is the frame rate, and a part can be a path with its number of frames
(`("VID_20260101_100000_00_001.insv", 300)`). Without them, they come from the header of the file. The options of `Recording`
are `stabilization` (`"lock"`, `"follow"` or `"off"`), `rolling_shutter`, `start`, `end`,
`camera_trim`, `bullet_time_view` and [`dive_case`](#dive-case). The options of `VideoStitcher` are `width`, `scaled_lens_size`, `small_copy`,
`ten_bits`, `seam_flow`, `color_fusion`, `seam_model`, `seam_mix` and `gpu`.

For a jump, `video.frame(n, frame)` gives frame n of the range at once, and `video.seek(n)` starts the sequence again at
frame n (see [A stitched frame for each position](#a-stitched-frame-for-each-position)). `video.gpu` and `video.gpu_reason` tell which one stitches the frames. The async forms are
`Recording.open_async`, `push_async`, `finish_async` and `frame_async`. The constructor of `VideoStitcher` and of `Denoiser`
starts the GPU, which can take seconds, and has no async form: in asyncio, use
`await asyncio.to_thread(VideoStitcher, recording, 3840)`.

### The data of a recording

```python
file.is_time_shift  # True for a TimeShift (hyperlapse) recording
file.is_bullet_time
file.highlights_ms  # The highlight marks, in ms from the first frame: [500.0, 3033.333]
file.gps_track()  # [(time_ms, latitude, longitude, altitude), ...]: one point for each second, empty without GPS data
file.gpx()  # The text of a GPX file, or None without GPS data
```

`time_ms` is the UTC time in ms from 1970-01-01. The positions are smooth, as in the GPX file of Insta360 Studio. For the
positions as the camera recorded them, use `gps_track(smooth=False)` and `gpx(smooth=False)`.

### HDR bracket

`stitch_bracket` merges the photos of an HDR bracket (3 or more exposures) and stitches the result, as Insta360 Studio.
Give the decoded RGB pixels (3 channels) of all the photos, in any order. Use the file of the first photo: the output has
its level. A bracket of 2 photos gives the "unsupported" error. `stitch_bracket_async` is the async form.

```python
file = Insta360File(paths[0])
stitched = file.stitch_bracket([np.asarray(Image.open(path)) for path in paths], width, height)
```

### Purple fringes

`Defringer` removes the purple fringes at bright edges from the frames of a stitched video. Use it after the denoise when
`file.studio_defringes` is `True`: then Insta360 Studio does it too. The frames are as for the `Denoiser`, and each call
gives the frame that you pushed. The input does not change. For frames with 10 bits (`yuv420p10le`), use `ten_bits=True`. `apply_async` is
the async form.

```python
defringer = Defringer(7680, 3840)
for frame in frames:
    encode(defringer.apply(frame))
```

### Denoise

`Denoiser` is the block denoise of the CLI (on by default there): a temporal filter of stitched frames. A frame is planar
YUV 4:2:0 with 8 bit samples (`width * height * 3 // 2` bytes: Y, then U, then V). For frames with 10 bits
(`yuv420p10le`), use `ten_bits=True`. Push the frames in order. The
filtered frame n comes out when you push the frame n + 3, and `finish` gives the last 3.

```python
from insta360_stitch import Denoiser

denoiser = Denoiser(7680, 3840)  # The size of the frames: even, at least 64
for frame in frames:
    filtered = denoiser.push(frame)  # bytes, or None for the first 3 frames. Releases the GIL
    if filtered:
        encode(filtered)
while (last := denoiser.finish()) is not None:
    encode(last)
```

`push_async` and `finish_async` are the async forms. If you cancel one of these calls, its filtered frame is lost: do
not use this denoiser again. Do not call the denoiser from two threads or tasks at the
same time: a call during another call raises `ValueError`, because the frames have an order. The optional third
argument is the strength (1 by default). The constructor releases the GIL while the GPU starts. `denoiser.gpu` and
`denoiser.gpu_reason` tell which one filters the frames.

Insta360 Studio sets the filter from the recording mode, the frame size and the ISO.
`file.denoise_settings(lens_size, fps)` gives the same setting as `(knee, limit)` (`lens_size` is the width of a lens
stream of the file), as the CLI uses it. Give it as `settings`; `strength` then multiplies it. When
`file.studio_denoises` is `False`, the camera chip already filtered the video in time, and Studio does not denoise it
(the CLI then does not filter).

```python
settings = file.denoise_settings(3840, 29.97)  # file is an Insta360File
denoiser = Denoiser(7680, 3840, settings=settings)
```

## Kotlin

The Kotlin Multiplatform library is `eu.gryta:insta360-stitch` on Maven Central, since version 0.0.3. It has these
targets: the JVM (Linux, macOS and Windows, x64 and arm64), Android 16 or later (arm64-v8a, and x86_64 for the
emulator), and iOS (devices, and the simulator on Apple silicon). For iOS, there is no Swift package: use the library
from Kotlin. If your framework also shows these classes to Swift, an exception of a `suspend` function is an error
there (`try await`). The slow operations are `suspend` functions. They run on `Dispatchers.IO`.

```kotlin
// build.gradle.kts
dependencies { implementation("eu.gryta:insta360-stitch:<version>") }
```

```kotlin
import eu.gryta.insta360stitch.Insta360File

Insta360File.open("IMG_20260101_100000_00_002.insp").use { file ->
    if (file.stitchable) {
        val stitched = file.stitchPhoto(rgb, width, height, 3) // Decoded pixels in, stitched pixels out
    } else {
        println(file.unsupportedReason)
    }
}
```

An `Insta360File` holds native memory. Close it after use (`use {}`). A call after `close()` throws
`IllegalStateException`. `close()` waits for the calls that run on other threads. Thus, do not call it on the main (UI)
thread of an app while a stitch runs: the app does not respond for some seconds. Put the `use {}` into the coroutine that stitches. If you do not close a file, a
cleaner frees the memory after the garbage collector finds the file: `java.lang.ref.Cleaner` on the JVM and Android,
the Kotlin/Native cleaner on iOS.

If you cancel a coroutine, the native work continues to the end, and the result is not used. The cancelled call
returns only when the native work is complete. A `cancel()` of a Java future does not stop the native work either.

### Android

Android apps often have a `content://` URI and no file path. Open the file from its descriptor. The library keeps its
own duplicate of the descriptor, thus you can close yours after `open`. The library does not move the file position of
the descriptor, thus you can also decode the image from the same descriptor. The file must allow random access: a
descriptor of a pipe gives `Insta360UnsupportedException`, because the library cannot find the trailer.

```kotlin
val file = contentResolver.openFileDescriptor(uri, "r")!!.use { Insta360File.open(it) }
```

For a video, give the open files to `RecordingPart` (Java: `RecordingParts.of`), and close them after `Recording.open`:

```kotlin
val recording = contentResolver.openFileDescriptor(uri, "r")!!.use {
    Recording.open(listOf(RecordingPart(it)))
}
```

`lensStreams` and `addPhotoMetadata` take an open file too (Java: `OpenFiles.lensStreams` and `OpenFiles.addPhotoMetadata`).
`addSphericalMetadata` needs file paths, also on Android. Give it files in the cache folder of the app.

For a stabilized video, see [Stabilized video](#stabilized-video-2). For a player, see [Live view](#live-view).

To stitch a full-resolution photo, use the `Bitmap` form. It reads and writes the pixels of the bitmaps directly, thus
no pixel buffer is on the Java heap:

```kotlin
val source = BitmapFactory.decodeFile(path, BitmapFactory.Options().apply { inPreferredConfig = Bitmap.Config.ARGB_8888 })
val stitched = Insta360File.open(path).use { it.stitchPhoto(source) }
source.recycle()
FileOutputStream(output).use { stitched.compress(Bitmap.CompressFormat.JPEG, 95, it) }
```

The source must be an opaque `ARGB_8888` software bitmap. A different config, a `HARDWARE` bitmap and a recycled bitmap
give `IllegalArgumentException`. A full-resolution X5 photo (11904 x 5952) needs approximately 570 MB of native memory:
the source bitmap (271 MB), the output bitmap (271 MB) and the work memory of the stitch. In an Android 16 emulator
with 2 GB of memory, the stitch of such a photo on the processor took 8.5 s. On a Pixel 7 (Android 17), the stitch
takes approximately 3.3 s on the GPU and 12.5 s on the processor. On the processor, the peak native heap was 570 MB.
On the GPU, the stitch needs approximately 212 MB more (see [Photo stitch on the GPU](#photo-stitch-on-the-gpu)).
The row stride of the source bitmap must be its width x 4, else the call gives `IllegalArgumentException`. The pixels of a bitmap are not on the Java heap, thus the
heap limit of the app does not apply to them.

### Stabilized video

See [Video](#video) for the input frames and the ffmpeg command. It is on all targets, also iOS.

```kotlin
val parts = listOf(RecordingPart("VID_20260101_100000_00_001.insv")) // One for each file of the recording
Recording.open(parts).use { recording ->
    recording.videoStitcher(3840).use { video -> // The size of the lens streams
        val frame = ByteArray(video.inputFrameBytes)
        repeat(recording.count) {
            input.readFully(frame) // A DataInputStream with the output of ffmpeg
            video.push(frame)?.let(::encode) // null for the first 3 frames (4 on the GPU)
        }
        while (true) encode(video.finish() ?: break)
    }
}
```

`recording.first` and `recording.count` are the range of frames that Insta360 Studio keeps: decode only these frames.
`RecordingPart` can also have the number of frames, and the second argument of `Recording.open` is the frame rate. Without them,
they come from the header of the file. `RecordingOptions` has `stabilization`, `rollingShutter`, `start`, `end`,
`cameraTrim`, `bulletTimeView` and [`diveCase`](#dive-case).
`VideoStitcherOptions` has `width`, `scaledLensSize`, `smallCopy`, `tenBits`, `seamFlow`, `colorFusion`, `seamModel`,
`seamMix` and `gpu`.

For a jump, `video.frame(n, frame)` gives frame n of the range at once, and `video.seek(n)` starts the sequence again at
frame n (see [A stitched frame for each position](#a-stitched-frame-for-each-position)). On the JVM and Android, `video.gpu` and `video.gpuReason` tell which one stitches the frames. The calls must be
one after the other, as for the `Denoiser`.

An input frame of an 8K video has 44 MB (88 MB with 10 bits), and the stitcher holds some frames in native memory. On a
phone, use the small copy (`.lrv`) for the play and the drag.

### A video on Android

A phone has no ffmpeg: decode the frames with `MediaExtractor` and `MediaCodec`.

- **Number of frames and frame rate.** Do not take them from Android, which can round the frame rate to a whole number. Leave
  them out: the library reads them from the header of the file.
- **Decoders.** Use one `MediaExtractor` and one `MediaCodec` for each track, and open the file once for each extractor: two
  extractors on one file descriptor change the read position of each other. The default decoder of a phone can be too small
  for a lens stream of an 8K video (3840 x 3840). First look for one with `isSizeSupported` of its `VideoCapabilities`. When no
  decoder has it, try each one, the hardware decoders first, and use the first one that gives a picture: the limits in the list
  can be too low. The hardware decoder of a Pixel 7 lists 3840 x 2176, and it decodes the two lens streams of an X5 8K video.
- **Which frame.** Frame n of the range is at the time (`recording.first` + n) / fps. Seek to the key frame before this time
  (`SEEK_TO_PREVIOUS_SYNC`), and decode to the last picture that is not later than this time plus half a frame.
- **Lenses.** In a `.insv` file with two video tracks, lens 0 is the second one. In a `.lrv` file, lens 0 is the left half of the
  picture: the `lensSize` is then half the width, with `smallCopy = true`.
- **Pixels.** An `Image` of `MediaCodec` has rows with padding, and often U and V in turns. The stitcher needs the planes
  without a gap. This function fills `frame` with one input frame of 8 bits:

```kotlin
/** `images`: the pictures of the two tracks, lens 0 first, or the one picture of a small copy. */
fun lensFrame(images: List<Image>, lensSize: Int, frame: ByteArray) {
    var at = 0
    val line = ByteArray(2 * lensSize)
    for (i in 0..2) { // Y, U, V
        val size = if (i == 0) lensSize else lensSize / 2
        for (lens in 0..1) {
            val plane = images[lens % images.size].planes[i]
            val pixels = plane.buffer
            val left = if (images.size == 1) lens * size * plane.pixelStride else 0
            for (y in 0 until size) {
                // One read for each row is much faster than one read for each pixel.
                val start = y * plane.rowStride + left
                if (plane.pixelStride == 1) {
                    pixels.get(start, frame, at, size)
                } else {
                    pixels.get(start, line, 0, (size - 1) * plane.pixelStride + 1)
                    for (x in 0 until size) frame[at + x] = line[x * plane.pixelStride]
                }
                at += size
            }
        }
    }
}
```

- **Range.** The stitcher needs full range. When `KEY_COLOR_RANGE` in the output format of the decoder is
  `COLOR_RANGE_LIMITED` (X6), change each sample, else the picture has too little contrast: Y to `(y - 16) * 255 / 219`, U and V
  to `(c - 128) * 255 / 224 + 128`, not less than 0 and not more than 255. With 10 bits: `(y - 64) * 1023 / 876` and
  `(c - 512) * 1023 / 896 + 512`, from 0 to 1023.
- **10 bits.** `MediaCodec` gives P010, which has the value in the upper 10 bits. Shift each sample 6 bits to the right for
  `tenBits = true`.
- **Output.** A stitched frame has the planes Y, U and V in full range, with the colours of BT.709. For a view in 360 degrees,
  load them as three textures and change them to RGB in the shader.
- **A video file.** To save a clip, encode the stitched frames with `MediaCodec` and write them with `MediaMuxer`. The encoder of a
  phone can be too small for 7680 x 3840: use the option `width`, for example 3840. In the format of the encoder, set
  `KEY_COLOR_RANGE` to `COLOR_RANGE_FULL`, `KEY_COLOR_STANDARD` to `COLOR_STANDARD_BT709` and `KEY_COLOR_TRANSFER` to
  `COLOR_TRANSFER_SDR_VIDEO`, else players show too much contrast. Frame n gets the time n / fps.
- **The sound of a clip.** Copy the samples of the sound track from `MediaExtractor` to `MediaMuxer`, without a new encode. Start at
  the time `recording.first` / fps, stop after `recording.count` frames, and subtract the start from each time. For a recording of
  more than one file, `recording.partFrames` gives the number of frames of each file.
- **The position and the metadata.** Before `start()`, give the first point of `recording.gpsTrack()` to `setLocation` of the
  `MediaMuxer`. `MediaMuxer` has no function for the date of the recording. When the file is complete, `addSphericalMetadata`
  makes a copy that players show in 360 degrees. Both files must be in a folder of the app: then copy the result to its
  `content://` URI.
- **Photos.** Many phones cannot show a texture of 11904 pixels. For the screen, decode the photo with `inSampleSize = 2`: the
  stitch of the smaller bitmap is correct, and it needs a quarter of the memory.

### A video on iOS

iOS has no ffmpeg either. Read the frames with an `AVAssetReader` that has one output for each video track. In a `.insv` file with
two video tracks, lens 0 is the second one. Ask for `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange`: iOS then changes the
range of an X6 recording. This format has U and V in turns in one plane, and rows with padding: write them as the planes Y, U
and V without a gap, the two lenses one after the other in each plane, as the Kotlin function above. For the output, the same
rules apply as on Android, with `AVAssetWriter`. We did not test this part on a device.

### Denoise

`Denoiser` is the block denoise of the CLI (on by default there): a temporal filter of stitched frames. It is on the JVM and
Android, and not on iOS. A frame is planar YUV 4:2:0 (`width * height * 3 / 2` bytes: Y, then U, then V). For samples with
10 bits in two bytes (`yuv420p10le`), use `tenBits = true`.
Push the frames in order. The filtered frame n comes out when you push the frame n + 3, and `finish` gives
the last 3.

```kotlin
Denoiser(7680, 3840).use { denoiser -> // The size of the frames: even, at least 64
    for (frame in frames) denoiser.push(frame)?.let(::encode) // null for the first 3 frames
    while (true) encode(denoiser.finish() ?: break)
}
```

The calls must be one after the other: a call during another call throws `IllegalStateException`, because the
frames have an order. The optional third argument is the strength (1 by default). A `Denoiser` holds native memory:
close it after use. The constructor starts the GPU, which can take seconds: `Denoiser.create(...)` (a `suspend`
function) does it on `Dispatchers.IO`. `denoiser.gpu` and `denoiser.gpuReason` tell which one filters the frames.

The denoise of 7680 x 3840 frames needs approximately 500 MB of GPU memory, or approximately 470 MB of native memory
on the processor. The memory changes with the number of pixels: 5760 x 2880 frames need approximately 280 MB on the
GPU. A phone has no separate GPU memory, thus this memory comes from the memory of the phone. Each `push` also copies
the frame into native memory and gives a new `ByteArray` for the result. On a phone with 6 to 8 GB, an app that holds
many frames on the Java heap can be stopped by the low-memory killer.

Insta360 Studio sets the filter from the recording mode, the frame size and the ISO. `file.denoiseSettings(lensSize,
fps)` gives the same setting (`lensSize` is the width of a lens stream of the file), as the CLI uses it. Give it as
the fourth argument; the third argument (the strength) then multiplies it.
When `file.studioDenoises` is `false`, the camera chip already filtered the video in time, and Studio does not denoise
it (the CLI then does not filter).

```kotlin
val settings = file.denoiseSettings(3840, 29.97) // file is an Insta360File
val denoiser = Denoiser(7680, 3840, 1f, settings)
```

`file.iso` (an `Int`, in Java an `Integer`) is the ISO that was set by hand, or null for automatic exposure. It is on
iOS too.

Other members of `Insta360File`: `localTime`, `offsetState`, `isPureVideo`, `isHdr`, `previewSize` and `preview()`. The module
also has `cameraUtcOffsetMinutes(localTime, utcUnixSeconds)`. `Insta360UnsupportedException.reason` gives the
reason. `photoGpu`, `photoGpuReason` and `denoiseSettings` are only on the JVM and Android, thus common
(multiplatform) code cannot use them.

### The data of a recording

These members and the two parts below are on iOS too.

```kotlin
file.isTimeShift // true for a TimeShift (hyperlapse) recording
file.isBulletTime
file.highlightsMs // The highlight marks, in ms from the first frame: [500.0, 3033.333]
file.gpsTrack() // GpsPoint(timeMs, latitude, longitude, altitude): one point for each second, empty without GPS data
file.gpx() // The text of a GPX file, or null without GPS data
```

`timeMs` is the UTC time in ms from 1970-01-01. The positions are smooth, as in the GPX file of Insta360 Studio. For the
positions as the camera recorded them, use `gpsTrack(false)` and `gpx(false)`.

### HDR bracket

`stitchBracket` merges the photos of an HDR bracket (3 or more exposures) and stitches the result, as Insta360 Studio.
Give the decoded RGB pixels (3 channels) of all the photos, in any order. Use the file of the first photo: the output has
its level. A bracket of 2 photos gives `Insta360UnsupportedException`. The photos stay on the Java heap during the call,
and the merge copies them into native memory.

```kotlin
val stitched = file.stitchBracket(listOf(normal, dark, bright), width, height)
```

### Purple fringes

`Defringer` removes the purple fringes at bright edges from the frames of a stitched video. Use it after the denoise when
`file.studioDefringes` is `true`: then Insta360 Studio does it too. The frames are as for the `Denoiser`, and each call
gives the frame that you pushed. The input does not change. For frames with 10 bits (`yuv420p10le`), set the third argument to `true`.

```kotlin
Defringer(7680, 3840).use { defringer -> for (frame in frames) encode(defringer.apply(frame)) }
```

The jar needs Java 21 or later. The Android library needs Android 16 (API level 36) or later: set `minSdk` to 36, and
`compileSdk` to 36 or later (37 or later for version 0.0.5 and before). Its native libraries are for arm64-v8a and x86_64,
aligned to 16 KB pages.

The library needs Kotlin 2.3 or later in your project. The Android Gradle plugin 9 contains a Kotlin compiler, which can be
older (that of version 9.5 is 2.2.10). For a newer one, put this at the start of the `build.gradle.kts` of the project:

```kotlin
buildscript { dependencies { classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.4.21") } }
```

## Java

Maven and plain Java projects use the JVM artifact `eu.gryta:insta360-stitch-jvm`. Each slow operation has a blocking
form and a `CompletableFuture` form. The future forms run on a shared thread pool, or on the `Executor` that you give.
The executor is the last argument, except for `openAsync(path, executor, gpu, diveCase)` and
`Denoiser.createAsync(width, height, strength, settings, executor, gpu, tenBits)`: there, other options come after it. The
Java forms also include `previewAsync` and `Insta360Stitch.addSphericalMetadataAsync`.

```java
import eu.gryta.insta360stitch.Insta360File;
import eu.gryta.insta360stitch.Insta360Stitch;
import java.util.concurrent.CompletableFuture;

try (Insta360File file = Insta360File.open("IMG_20260101_100000_00_002.insp")) { // throws IOException
    if (file.isStitchable()) {
        byte[] stitched = file.stitchPhoto(rgb, width, height, 3);
        CompletableFuture<byte[]> later = file.stitchPhotoAsync(rgb, width, height, 3);
        byte[] same = later.join(); // Wait for each future before the block closes the file
    }
}
Insta360Stitch.addSphericalMetadata("ffmpeg-output.mp4", "final.mp4");
```

`Size` and `PreviewImage` are Java records (`size.width()`). The `equals` of `PreviewImage` compares the byte array by
identity.

`Denoiser` (see "Denoise" in the Kotlin section) has the same forms: `push` and `finish` block and can throw
`IOException` (a checked exception), and `pushAsync` and
`finishAsync` give a `CompletableFuture<byte[]>` (the value is `null` when no frame is ready).
`stitchPhotoBand` and `stitchPhotoBands` also declare `IOException`.
`Denoiser.createAsync(7680, 3840)` starts the GPU on another thread and gives a `CompletableFuture<Denoiser>`.
`getGpu()` and `getGpuReason()` tell which one filters the frames.

```java
try (Denoiser denoiser = new Denoiser(7680, 3840)) { // push and finish throw IOException
    for (byte[] frame : frames) {
        byte[] filtered = denoiser.push(frame); // null for the first 3 frames
        if (filtered != null) encode(filtered);
    }
    for (byte[] last = denoiser.finish(); last != null; last = denoiser.finish()) encode(last);
}
```

A stabilized video (see [Stabilized video](#stabilized-video-2) in the Kotlin section): `push`, `finish` and `frame` block
and can throw `IOException`. `pushAsync`, `finishAsync` and `frameAsync` give a `CompletableFuture`, and so do
`Recording.openAsync` and `videoStitcherAsync`. The options have setters.

```java
var parts = List.of(new RecordingPart("VID_20260101_100000_00_001.insv")); // One for each file of the recording
try (Recording recording = Recording.open(parts);
        VideoStitcher video = recording.videoStitcher(3840)) { // The size of the lens streams in the file
    byte[] frame = new byte[video.getInputFrameBytes()];
    for (int n = 0; n < recording.getCount(); n++) {
        input.readFully(frame); // A DataInputStream with the output of ffmpeg
        byte[] stitched = video.push(frame); // null for the first 3 frames (4 on the GPU)
        if (stitched != null) encode(stitched);
    }
    for (byte[] last = video.finish(); last != null; last = video.finish()) encode(last);
}
```

`stitchBracket` and `Defringer.apply` block, and `stitchBracketAsync` and `applyAsync` give a
`CompletableFuture<byte[]>`. `GpsPoint` is a Java record.

The jar contains the native library for each desktop platform. At the first use, the library copies it to the
temporary folder (`java.io.tmpdir`) and loads it. Java 24 and later show a warning for this. To stop the warning,
start Java with `--enable-native-access=ALL-UNNAMED`. If the temporary folder is read-only or does not let programs run
(`noexec`), put the library in a different folder and start Java with
`-Dinsta360stitch.library=<path to the library file>`.

Java lets only one class loader load a library file. If more than one class loader in the process has the jar (web
applications in one server, plugins), each one after the first loads its own copy from the temporary folder. The files
stay there, and the next start uses them again. With `insta360stitch.library` there is no second copy: put the jar in a
class loader that the applications share.

## The files of the camera

These functions are in all packages, also in the iOS library:

| | Rust | Node.js, Kotlin | Python |
|---|---|---|---|
| Groups the files of a folder into recordings and shots | `group_files` | `groupFiles` | `group_files` |
| The size, the frame rate and the number of frames of the lens streams | `lens_streams` | `lensStreams` | `lens_streams` |
| The name of the camera, the recording mode and the lens guard or accessory. The library reads only the end of the file for this | `Trailer`: `camera`, `recording_mode`, `accessory` | `file.camera`, `file.recordingMode`, `file.accessory` | `file.camera`, `file.recording_mode`, `file.accessory` |
| If it is an HDR recording, and the UTC time at the start of a video (ms from 1970-01-01, empty for a photo and for many videos of the X3 and the older cameras) | `Trailer`: `is_hdr`, `start_time_ms` | `file.isHdr`, `file.startTimeMs` | `file.is_hdr`, `file.start_time_ms` |
| The highlight marks and the GPS track of a recording of more than one file | `Recording`: `highlights_ms`, `gps_track`, `gpx` | `recording.highlightsMs`, `gpsTrack`, `gpx` | `recording.highlights_ms`, `gps_track`, `gpx` |

The camera writes more than one file for a long video, for each lens of an older camera (X3, ONE X2, ONE X), for the small copy
and for the photos of an HDR bracket. `groupFiles` puts the names that belong together into one group, in the order of the
recording. It does not open the files. Each file of a group has `path`, `secondLens` (`second_lens`) and `smallCopy`
(`small_copy`), and the last two can be empty. The parts of a `Recording` need `path` and `secondLens`:

```js
for (const group of groupFiles(await readdir(folder))) { // With names only, run it in this folder
  if (/\.insv$/i.test(group[0].path)) await stitchVideo(await Recording.open(group));
}
```

In Python, this is `Recording([(f.path, None, f.second_lens) for f in group])`. In Kotlin, it is
`Recording.open(group.map { RecordingPart(it.path, secondLens = it.secondLens) })`. The photos of a burst are one group too:
stitch each one. `recordingMode` tells which it is: `PHOTO_HDR` is a bracket.

You can also open a file that the library cannot stitch, for example of a camera with one lens. `stitchable` is then `false`, and
the name of the camera, the time, the position and the preview are still there. In Rust, `Stitcher::new` does this, and
`Stitcher::unsupported_reason` gives the reason.

In Java, `groupFiles`, `lensStreams`, `addPhotoMetadata` and `viewDirections` are static methods of `Insta360Stitch`.

## Dive case

The X4 in its Invisible Dive Case needs one lens model under water and a different one above water. The file records the
dive case (the accessory is `DivingWater23`), but not where the camera was. Thus ask the user. Without the option, the
stitch uses the lens model for under water. A `Recording` then has a message about it in `notes`. The option has no effect on
other files.

| Language | Photo | Recording |
| --- | --- | --- |
| Rust | `trailer.dive_case = DiveCase::AboveWater` before `Stitcher::new(trailer)` | `RecordingOptions { dive_case: Some(DiveCase::AboveWater), ..Default::default() }` |
| Node.js | `Insta360File.open(path, 'auto', 'above-water')` | `Recording.open(parts, fps, { diveCase: 'above-water' })` |
| Browser | `Insta360File.open(blob, { diveCase: 'above-water' })` | `Recording.open(blob, undefined, { diveCase: 'above-water' })` |
| Python | `Insta360File(path, dive_case="above-water")` | `Recording(parts, dive_case="above-water")` |
| Kotlin | `Insta360File.open(path, diveCase = DiveCase.ABOVE_WATER)` | `RecordingOptions(diveCase = DiveCase.ABOVE_WATER)` |
| Java | `Insta360File.open(path, GpuMode.AUTO, DiveCase.ABOVE_WATER)` | `options.setDiveCase(DiveCase.ABOVE_WATER)` |

The other value is `underwater` (Rust: `Underwater`, Kotlin and Java: `UNDERWATER`).

## Video

`Recording` and `VideoStitcher` (Rust, [Node.js](#stabilized-video), [Python](#stabilized-video-1),
[Kotlin](#stabilized-video-2) and [Java](#java)) stitch a video with the stabilization, the seam flow and the colour fusion,
as the CLI. You decode the frames and encode the result.

An input frame is planar YUV 4:2:0 (`yuv420p`, or `yuv420p10le` for 10 bits) in full range, with the two lens pictures
stacked, lens 0 on top. Output frame n of the recording is at the time n / fps. This command gives these frames for a
recording of one file from an X4, an X5 or an X4 Air, with the frame rate `30000/1001`. `COUNT` is the `count` of the recording, and
`SEEK` is (`first` - 0.25) / fps, in seconds. When `first` is 0, remove `-ss SEEK`:

```sh
ffmpeg -v error -ss SEEK -i VID_20260101_100000_00_001.insv -filter_complex "
  [0:v:1]fps=30000/1001:start_time=0:eof_action=pass[lens0];
  [0:v:0]fps=30000/1001:start_time=0:eof_action=pass[lens1];
  [lens0][lens1]vstack=inputs=2,trim=end_frame=COUNT,format=yuvj420p[v]" \
  -map "[v]" -fps_mode passthrough -f rawvideo -pix_fmt yuvj420p pipe:1
```

With `-ss`, ffmpeg does not decode the frames before the range. The quarter of a frame makes sure that the first frame of the
range stays. The last frame of a file can be shorter than half a frame. Without `eof_action=pass`, ffmpeg drops it.

This command makes a video from the stitched frames, with the sound of the recording. `START` is `first` / fps and
`LENGTH` is `count` / fps, in seconds. Without the four colour options, a player shows the video with too much contrast:

```sh
ffmpeg -v error -f rawvideo -pix_fmt yuv420p -color_range pc -colorspace bt709 -color_primaries bt709 -color_trc bt709 \
  -s 7680x3840 -framerate 30000/1001 -i pipe:0 -ss START -t LENGTH -i VID_20260101_100000_00_001.insv \
  -map 0:v -map "1:a?" -c:v libx264 -crf 20 -c:a copy -copypriorss 0 -map_metadata 1 video.mp4
```

`-map_metadata 1` keeps the date of the recording. ffmpeg cannot read the GPS data. For the position in the video, add
`-metadata location=+47.1234+008.1234/` with the first point of the GPS track. Without `-copypriorss 0`, the file also has some sound from before `START`:
players do not play it, but other programs can.

For frames with 10 bits, use `yuv420p10le` and an encoder that has 10 bits, for example `libx265`. For HEVC, add
`-tag:v hvc1`: Apple players need it. Then add the 360-degree
metadata (`addSphericalMetadata`, `add_spherical_metadata` in Python, `write_spherical_mp4_file` in Rust).

The two commands need ffmpeg 5.1 or later. `lensStreams` (`lens_streams`) gives the size, the frame rate and the number of frames
of the lens streams. Other files:

- **More than one file.** The camera splits a long recording. Give all the files to one `Recording`, and decode them one
  after the other: `part_frames` (`partFrames` in Node.js and Kotlin) has the number of output frames of each file.
  Cut each file to that number with the filter `trim`: ffmpeg can give one frame more.
  A file can have fewer frames, because its last frames are missing: repeat its last frame. In ffmpeg, put
  `tpad=stop=-1:stop_mode=clone` before the filter `trim`.
  For the sound, write a list of the files (`parts.txt`). The duration of a file is its number in `part_frames` / fps:

  ```text
  ffconcat version 1.0
  file 'VID_20260101_100000_00_001.insv'
  duration 1801.8
  file 'VID_20260101_100000_00_002.insv'
  duration 612.5
  ```

  In the command for the video, put `-f concat -safe 0 -auto_convert 0` before `-ss START`, and `parts.txt` in place of the
  recording. The list does not give the date: add `-i VID_20260101_100000_00_001.insv` after it, and use `-map_metadata 2`.
- **One file for each lens** (X3, ONE X2, ONE X). Give the `_10_` file as the second lens. In ffmpeg, lens 0 is `0:v:0`
  of the `_00_` file and lens 1 is `0:v:0` of the `_10_` file.
- **A small copy (.lrv).** It has one stream with the two lenses side by side, lens 0 on the left: use the filter `crop`
  in place of the two streams, and set the option for a small copy. The ONE X writes its recordings with 50 frames/s in the
  same form, at the full size: use `crop` there too, but without the option for a small copy.
- **A source that is not in full range** (X6). Change the range to full in ffmpeg, before the last `format`:
  `scale=in_range=tv:out_range=pc,format=yuv420p12le`. Without the 12 bits, ffmpeg rounds the colours down.
- **Bullet Time.** The streams have half the height: `band_offset` (`bandOffset` in Node.js and Kotlin) gives the row for the filter
  `pad`, which makes them square. For the flat video of Insta360 Studio, use the option for the Bullet Time view, and this
  filter in the command for the video (16:9): `v360=e:sg:h_fov=143:v_fov=88.18:w=1920:h=1080`. Studio shows each frame
  at 30000/1001 frames/s, without sound.
- **A flat picture of one direction.** ffmpeg cuts it out of the stitched picture, for example 90 degrees wide and 30 degrees
  to the right: `v360=e:flat:h_fov=90:v_fov=58.72:yaw=30:pitch=0:w=1920:h=1080`.
- **The end of the recording.** When the recording goes to its end (`to_end`, or `toEnd` in Node.js and Kotlin), Studio and the CLI
  show the last frame one more time if the duration of the file is a whole number of frames. The stitcher does not.
- **A narrow output.** For an output that is narrower than two lens streams, scale the lens pictures to half the output width,
  and give this size (S) as the scaled lens size. In ffmpeg, before the last `format`:
  `scale=S:2*S:flags=area:in_h_chr_pos=0:out_h_chr_pos=0` (without the positions, the colours move to the side). The stitch is
  then faster. Without the smaller lens pictures, fine structures get false patterns.
- **Wrong frame times.** If `file_times` (`fileTimes` in Node.js and Kotlin) is false, do not use the filter `fps`: each frame of the
  files is one output frame.

The seam model is a neural network for the seam flow (see [Seam model](seam-model.md)): `builtin` is the network of this
library, another value is the path of an ONNX file. The seam mix mixes its flow with the DIS flow.

For the denoise and the purple fringes, push the stitched frames into a `Denoiser` and then a `Defringer`.

### The arguments of ffmpeg from the library

The library can write the arguments of the two commands above for you, for all the files in the list above. It does not start
ffmpeg. The iOS library does not have these functions: iOS has no ffmpeg.

| | Rust | Node.js, Kotlin, Java | Python |
|---|---|---|---|
| Decodes the frames for the stitcher | `Recording::decoder_args` | `recording.decoderArgs` | `recording.decoder_args` |
| Makes the MP4 file from the stitched frames | `Recording::encoder_args` | `recording.encoderArgs` | `recording.encoder_args` |
| Joins the sound of more than one file | `Recording::sound_list` | `recording.soundList` | `recording.sound_list` |

```python
import subprocess
from insta360_stitch import Recording, VideoStitcher, add_spherical_metadata

recording = Recording(["VID_20260101_100000_00_001.insv", "VID_20260101_100000_00_002.insv"])
size = recording.streams.size
video = VideoStitcher(recording, size, small_copy=recording.streams.small_copy)
with open("sound.txt", "w", encoding="utf-8") as sound:  # Only for a recording of more than one file
    sound.write(recording.sound_list())
command = ["ffmpeg", *recording.encoder_args("video.mp4", 2 * size, sound_list="sound.txt")]
encoder = subprocess.Popen(command, stdin=subprocess.PIPE)
for run in recording.decoder_args():  # One for each file
    with subprocess.Popen(["ffmpeg", *run.args], stdout=subprocess.PIPE) as decoder:
        while frame := decoder.stdout.read(video.input_frame_bytes):
            if stitched := video.push(frame):
                encoder.stdin.write(stitched)
while stitched := video.finish():
    encoder.stdin.write(stitched)
encoder.communicate()
add_spherical_metadata("video.mp4", "video-360.mp4")
```

Without other values, `decoderArgs` and `encoderArgs` are for all the frames of the range. For a part of it, give the first
frame and the number of frames to both, and call `seek` of the `VideoStitcher` with the first frame before the first `push`.
Without `seek`, each frame gets the stabilization of another frame, with no error. Give the scaled lens size and the 10 bits
to `decoderArgs` as to the `VideoStitcher`. Give the 10 bits also to `encoderArgs`: without them, the video is noise, and
ffmpeg gives no error. In Kotlin and Java, the values are in `DecoderOptions` and `EncoderOptions`. `soundList` reads the
files: use `await` in Node.js. In Kotlin, it is a `suspend` function. `encoderArgs` puts the first GPS position of the
recording into the video: each person who gets the file can see where it was made. The option `video`
has the options of the codec, for example `-c:v libx265 -crf 22`. Without it, the codec is libx264, or libx265 for 10 bits. For
a video without the position, give the options of the codec and also `-metadata location=`. `decoderArgs` also
changes a source to full range, pads the streams of Bullet Time and repeats the last frames that a file does not have. A
damaged file can give fewer frames than `frameCount` (`frame_count`): check the number, and check the exit code of ffmpeg.

### Live view

A player shows only a part of the sphere. `LiveView` gives the data to draw that part directly from the decoded lens
pictures, with the stabilization and the rolling shutter correction, and without a stitch of the full sphere. On a Pixel 7,
an app then plays the 8K file of an X5 with 30 frames/s. All packages have it, also the iOS library, for videos and photos:

| | Video | Photo |
|---|---|---|
| Rust | `LiveView::video(&stitcher, rotations, lens_size, small_copy)` | `LiveView::photo(&stitcher, lens_size)` |
| Node.js | `recording.liveView(lensSize, smallCopy)` | `file.liveView(lensSize)` |
| Browser | `recording.liveView()` | `file.liveView(lensSize)` |
| Python | `recording.live_view(lens_size, *, small_copy=False)` | `file.live_view(lens_size)` |
| Kotlin, Java | `recording.liveView(lensSize, smallCopy)` | `file.liveView(lensSize)` |

`lens_size` is the size of the lens streams in the file, or the height of the photo in the file. The textures can be smaller.

1. Decode the two lens pictures into two textures. For a video on Android, decode each stream with `MediaCodec` into a
   `SurfaceTexture` (`samplerExternalOES`): then no picture goes through the memory of the app. In a photo and in a small copy
   (`.lrv`), lens 0 is the left half. For the streams of a video, see [Video](#video).
2. Make a mesh over the screen, with a corner for each 24 pixels or each degree. `viewDirections` (`view_directions` in Rust and
   Python) gives the direction of each corner: x (right), y (up) and z (to the centre of the stitched picture). Its arguments
   are the yaw, the pitch and the field of view in degrees, the width of the screen divided by its height, and the numbers of
   columns and rows. For another projection, calculate the directions yourself.
3. For each frame, call `points(n, directions)`: n is the frame of the range (0 for a photo). Each direction gets 5 values:
   x and y in the picture of lens 0, x and y in that of lens 1 (0 to 1, from the top left corner), and the weight of lens 0.
   Python takes a `float32` array and gives bytes: `numpy.frombuffer(points, numpy.float32)`.
4. On Android, change each position with the matrix of its `SurfaceTexture`. The matrix starts at the bottom left corner, and
   it cuts the border that the decoder adds. Get it again after each `updateTexImage` with `getTransformMatrix`. In the
   vertex shader: `p0 = (matrix0 * vec4(x0, 1.0 - y0, 0.0, 1.0)).xy`. Without it, a lens picture can be upside down.
5. Draw the mesh with these values. The fragment shader mixes the two lenses:

```glsl
color = w >= 1.0 ? texture(lens0, p0) : w <= 0.0 ? texture(lens1, p1) : mix(texture(lens1, p1), texture(lens0, p0), w);
```

The streams of a Bullet Time clip show only the lower half of each lens. Use them as they are, without a pad: the
frames of `decoderArgs` have one. Where the position of the lens has y below 0, draw black.

The picture is the same as that of a stitch without the seam flow and the colour fusion. Thus an object near the camera can
be double at the seam. When the video stops, show the stitched frame from `VideoStitcher.frame`. The [viewer](viewer.md) of
this repository does the same.

### A stitched frame for each position

Without a GPU view of the app, stitch each frame. To follow a drag, a frame must be ready in some ms:

- Switch the seam flow off (`seam_flow` or `seamFlow`). It runs on the processor and needs most of the time: with the small copy
  on a desktop GPU, `frame` needs 14 ms without it and 120 to 140 ms with it.
- Use the small copy (`.lrv`) of the camera.
- Use an output width that is a multiple of 8. With another multiple of 4, the processor stitches the frames.

When the drag stops, show that frame again from a second stitcher with the full recording and the default options.

For the play, decode the next frame on a second thread while `push` stitches the current one. On a Pixel 7, the play of the
small copy of an X5 is then 30 frames/s. There, the colour match (`color_fusion` or `colorFusion`) needs half of the time of
`push`: switch it off on a slower phone.

## Bands and memory

To keep less of the output in memory, stitch a photo in bands of rows: `stitch_photo_band` or
`Stitcher::photo_bands` in Rust, `stitchPhotoBand` or `stitchPhotoBands` in Node.js, Kotlin and Java, and
`stitch_photo_band` or `stitch_photo_bands` in Python. Each band also lets you show progress. The CLI stitches 64 rows at a time on the processor (256 rows on the GPU) and
gives them directly to the JPEG encoder.

The colour fusion and the seam flow use the full photo, thus they are calculated one time for each
photo. In Rust, make a `PhotoSeam` one time and give it to `stitch_photo_band` for each band. In Node.js, Python and Kotlin, the file object
keeps the seam of the last photo that it stitched in bands, for the next band of the same photo. A call for the
full photo calculates its own seam and does not keep it.

`stitchPhotoBands` stitches the full photo and gives each band to a handler, from the top to the bottom:

```kotlin
file.stitchPhotoBands(rgb, width, height, 3, rowsPerBand = 64) { firstRow, band -> output.write(band) }
```

In Node.js, this is `await file.stitchPhotoBands(rgb, width, height, 3, 64, (firstRow, band) => { ... })`. The handler runs on the
main thread, and it must not be an async function. In Python, it is
`file.stitch_photo_bands(rgb, width, height, 64, lambda first_row, band: ...)`.

It is as fast as `stitchPhoto` on the processor, and it also uses the GPU (not on iOS). An exception of the handler
stops the stitch and goes to the caller. The handler must not close the file.

To get only some rows of a photo, use `stitchPhotoBand`. In Java, and in Kotlin on the JVM and Android, each call of
`stitchPhotoBand` copies the full input photo (approximately 200 MB for 72 MP). Do not make these calls in parallel:
each call holds its own copy.

The stitch uses all processor cores. To use fewer cores, set the `RAYON_NUM_THREADS` environment
variable before the process starts (the CLI has `--threads`).

## 360-degree photos for other programs

A stitched photo is only pixels. Other programs show a JPEG of it as a flat picture, until the file has an XMP packet that
tells that it is a panorama. `addPhotoMetadata` (`add_photo_metadata` in Rust and Python) adds this packet to the JPEG file. It
also copies the EXIF data (the capture time and the GPS position) of the photo of the camera. It does not encode the picture
again:

```js
const jpeg = await sharp(stitched, { raw: info }).jpeg({ quality: 95 }).toBuffer();
await writeFile('out.jpg', await addPhotoMetadata(jpeg, 'IMG_20260101_100000_00_002.insp'));
```

The arguments are the JPEG file in memory and the path of the photo of the camera. In Rust, the second one is the photo itself.
The CLI writes the same data.

## Photo stitch on the GPU

In Node.js, Python, Kotlin and Java (not iOS), a call for the full photo (`stitchPhoto`, `stitchPhotoBands`, Python
`stitch_photo`, the Android `Bitmap` form) stitches it on the GPU when there is one. The first full photo of the process starts the GPU,
which can take up to half a second; the next photos use the same GPU. If the start fails, the next full photo tries again. A band call (`stitchPhotoBand`) uses the
processor, except a band of all rows, which is a full photo. After a full photo, the property `photoGpu` (Python: `photo_gpu`) of the file gives the name of the GPU, or
null when the processor stitched the photo. Then `photoGpuReason` (Python: `photo_gpu_reason`) gives the reason. To
use the processor, open the file with the GPU option `off`, or set the environment variable `INSTA360_STITCH_NO_GPU`
before the first photo. In Rust, `Stitcher::photo_into` and `Stitcher::photo_bands` do the same, and
`Stitcher::photo_gpu` tells which one stitched the photo.

### The GPU option

The GPU option is the same as "Image Processing Acceleration" in Insta360 Studio. `auto` (the default) uses the GPU
when there is one, and the processor when the GPU cannot do the work. `off` always uses the processor. The option is
on the file (for the full photos), on the `Denoiser` and on the `VideoStitcher`:

| Language | File | Denoiser | VideoStitcher |
| --- | --- | --- | --- |
| Rust | `Stitcher::new(trailer).with_gpu(GpuMode::Off)` | `Denoiser::new(width, height, strength, settings, GpuMode::Off, ten_bits)` | `VideoStitcherOptions { gpu: GpuMode::Off, ..Default::default() }` |
| Node.js | `Insta360File.open(path, 'off')` | `new Denoiser(width, height, strength, settings, 'off')`, `Denoiser.create(...)` | `recording.videoStitcher(lensSize, { gpu: 'off' })` |
| Python | `Insta360File(path, gpu="off")`, `open_async(path, gpu="off")` | `Denoiser(width, height, gpu="off")` | `VideoStitcher(recording, lens_size, gpu="off")` |
| Kotlin | `Insta360File.open(path, GpuMode.OFF)` (also the `ParcelFileDescriptor` and async forms) | `Denoiser(width, height, gpu = GpuMode.OFF)`, `Denoiser.create(...)` | `VideoStitcherOptions(gpu = GpuMode.OFF)` |
| Java | `Insta360File.open(path, GpuMode.OFF)`, `Insta360File.openAsync(path, executor, GpuMode.OFF)` | `new Denoiser(width, height, 1f, null, GpuMode.OFF)` | `options.setGpu(GpuMode.OFF)` |

A value other than `auto` or `off` is an invalid argument (Python: `ValueError`). On iOS, the processor always does
the work.

With the feature `gpu`, `GpuStitcher` stitches a photo on the GPU. Make it one time with `GpuStitcher::new()`: it
can stitch many photos. For each photo, make the `PhotoSeam` on the processor, then call `upload` with the photo, the
model and the seam, and call `stitch_band` on the result for each band. After `upload`, the GPU does not read the
photo again, thus you can release it.

`GpuStitcher::new()` and `upload` give `Error::Unsupported` with the reason when the GPU cannot do it: no GPU, a
software adapter, `INSTA360_STITCH_NO_GPU`, a lens model without the seam blend, a photo that is not RGB or opaque RGBA (an RGBA photo with all alpha values 255), a photo with an odd height, or a lens larger than
the buffers of the GPU. Then use `stitch_photo_band`.

If the GPU stops (for example, its driver starts again), `stitch_band` gives `Error::Io`, and each later photo on the same
`GpuStitcher` fails too. After an error of the GPU, stitch the photo with `stitch_photo_band`. If `is_lost()` is
`true`, make a new `GpuStitcher` for the next photo.

The GPU calculates in 32-bit floating point numbers, thus a pixel can be different from the processor stitch by 1 or
2. A 72 MP photo takes approximately 30 ms on a desktop GPU (1.4 s on 24 processor threads) and 0.5 s on the GPU of an
Intel N355 (8 to 10 s on its processor). On a Pixel 7 (Mali-G710 GPU), `stitchPhoto` of an Android `Bitmap` takes approximately 3.3 s (12.5 s on its processor). The upload of the photo to the GPU takes 40 to 250 ms. The GPU keeps the
photo (212 MB for 72 MP) until you drop the `GpuPhoto`. A GPU that has no separate memory (a laptop, a mini PC or a
phone) takes this memory from the main memory.

## Video stitch on the GPU

`VideoStitcher` stitches on the GPU when it can, else on the processor: `gpu_reason` gives the reason. The GPU
needs an output width that is a multiple of 8. The seam flow and the colour fusion stay on the processor.

The GPU calculates in 32-bit floating point numbers. On two test clips, 99.96 % of the bytes were the same as the
processor stitch, and almost all other bytes were different by 1. An 8K frame takes approximately 3 to 6 ms on an RTX 4070
Ti and 120 ms on the GPU of an Intel N355 (approximately 0.45 s on its processor). The GPU keeps the lens planes of one
frame, the output frame and two read buffers (approximately 180 MB at 8K).

## Errors

Each API has three types of error, and an internal error:

- **Unsupported**: The library cannot stitch the file, because of the camera, the lens accessory
  or the trailer layout. A retry will not help. Show the preview from the camera instead.
- **I/O**: A read operation failed, or it gave fewer bytes than necessary. A retry can help. A video stitcher or a denoiser
  also gives this error when its GPU stops: then make a new one, because each later frame gives an "invalid argument"
  error.
- **Invalid argument**: The calling code gave a wrong value, for example a buffer of the wrong size
  or a band outside the photo. Correct the calling code.
- **Internal error**: A bug in the library. Report it as an issue. Node.js: the message starts with `internal error:`.
  Python: `RuntimeError`. Kotlin and Java: `IllegalStateException`.

In Java and Kotlin, a call gives `OutOfMemoryError` when the Java heap has no space for its result.

| | Unsupported | I/O | Invalid argument |
|---|---|---|---|
| Node.js (message starts with) | `unsupported:` | `i/o error:` | `invalid argument:` |
| Python | `UnsupportedError` | `OSError` | `ValueError` |
| Rust | `Error::Unsupported` | `Error::Io` | `Error::InvalidArgument` |
| Kotlin and Java | `Insta360UnsupportedException` | `eu.gryta.insta360stitch.IOException` (`java.io.IOException` on the JVM and Android) | `IllegalArgumentException` |

Kotlin and Java also throw `IllegalStateException` for a call after `close()`, and for a call to a `Denoiser`, a `Defringer`
or a `VideoStitcher` during another call.

A value of the wrong type is an error in the calling code too. In Node.js, the call then throws immediately and gives no
promise. If the photo or the frame is not a `Buffer` or a `Uint8Array`, the message starts with `invalid argument:`. For
the other arguments, `error.code` tells the type, for example `NumberExpected`. Python raises `TypeError`,
`BufferError` for an array that is not `uint8`, or `OverflowError` for a negative size or row.

In Python, `UnsupportedError` is also a `ValueError`. Thus, catch `UnsupportedError` before
`ValueError`.

Use only complete files. If a copy operation did not finish, the end of the file is not there.
Then the library gives "unsupported", because it cannot find the trailer.

## Platforms

| Platform | CLI | Node.js | Python | Kotlin and Java |
|---|---|---|---|---|
| Android 16 and later (arm64, x86_64) | - | - | - | Yes |
| Linux x64 and arm64 (glibc) | Yes | Yes | Yes (manylinux) | Yes (JVM) |
| Linux x64 and arm64 (musl) | - | - | Yes (musllinux) | - |
| macOS Intel and Apple silicon | Yes | Yes | Yes (universal2) | Yes (JVM) |
| Windows x64 and arm64 | Yes | Yes | Yes | Yes (JVM) |
| iOS (arm64 devices, Apple silicon simulator) | - | - | - | Yes (Kotlin/Native only) |

The browser package (`@cradgear/insta360-stitch-web`) is WebAssembly and runs on all systems.

Before each release, the release workflow tests the CLI, the Node.js package, the Python package and the
Kotlin and Java library on each desktop platform in the table. It tests the Android library in an Android 16 emulator
(x86_64) and the iOS library in the iOS simulator. It builds the libraries for arm64 Android and for iOS devices, but
does not run them. The Python wheels are `abi3` wheels for Python 3.11 and
later, and separate wheels for the free-threaded Python 3.14t. There is no source package on PyPI. The release builds of the CLI and of the packages for Linux use glibc 2.17. Thus, they also run on older
distributions, for example Debian. The [viewer](viewer.md) needs a later one. For a different platform, build the package from the source
code. You need a Rust toolchain for this.
