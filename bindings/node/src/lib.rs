//! The Node.js bindings. A trailer read reads only the records that it needs.
//! The stitch operations run on the libuv thread pool. Thus, they do not stop the event loop.

use std::io::BufReader;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use insta360_stitch as core;
use napi::bindgen_prelude::*;
use napi::{JsBuffer, NapiRaw, Ref};
use napi_derive::napi;

/// See `keep_library_loaded`.
#[cfg(windows)]
#[napi::module_init]
fn keep_loaded() {
    core::keep_library_loaded();
}

/// Runs `f`. If it panics, the panic becomes a JS error. Without this, a panic stops the Node.js process.
fn guarded<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(Error::from_reason("internal error: the stitcher panicked")))
}

/// Each error starts with "unsupported: ", "i/o error: " or "invalid argument: ".
/// "unsupported" means that the library cannot stitch the file. "i/o error" means that a retry can help.
fn to_js(error: core::Error) -> Error {
    Error::from_reason(error.to_string())
}

/// The bytes of a JS buffer, without a copy. The `Buffer` of napi-rs is not freed after the first environment (for
/// example, a Worker) that loaded the module has ended. `free` lets the garbage collector take the buffer.
struct Input {
    data: *const u8,
    len: usize,
    reference: Ref<()>,
}

// SAFETY: the reference keeps the bytes in memory, and only `free` uses it, on the JS thread.
unsafe impl Send for Input {}

impl Input {
    fn new(env: Env, buffer: JsBuffer) -> Result<Input> {
        // Before the read: Node.js 18 ends the process if the value is not a buffer.
        if !buffer.is_buffer()? {
            return Err(Error::from_reason(
                "invalid argument: the pixels must be a Buffer or a Uint8Array",
            ));
        }
        // SAFETY: the environment and the value are from the same call.
        let bytes = unsafe { BufferSlice::from_napi_value(env.raw(), buffer.raw())? };
        Ok(Input {
            data: bytes.as_ptr(),
            len: bytes.len(),
            reference: env.create_reference(buffer)?,
        })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: see `Send`. The docs tell the caller not to change or transfer the buffer.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }

    fn free(&mut self, env: Env) -> Result<()> {
        self.reference.unref(env).map(drop)
    }
}

/// Frees each input, also after an error of one of them.
fn free_all(inputs: &mut [Input], env: Env) -> Result<()> {
    let mut result = Ok(());
    for input in inputs {
        result = result.and(input.free(env));
    }
    result
}

/// A JS buffer that takes `bytes` without a copy. The `Buffer` of napi-rs never frees the bytes when the environment (a
/// Worker) ended during the call.
fn output_buffer(env: Env, bytes: Vec<u8>) -> Result<JsBuffer> {
    Ok(env.create_buffer_with_data(bytes)?.into_raw())
}

/// A width and a height in pixels.
#[napi(object)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// The setting of `Denoiser`: the knee and the limit, in levels.
#[napi(object)]
pub struct DenoiseSettings {
    pub knee: f64,
    pub limit: i32,
}

/// A point of the GPS track.
#[napi(object)]
pub struct GpsPoint {
    /// The UTC time in ms from 1970-01-01, as `Date.now()`.
    pub time_ms: f64,
    /// Degrees, + north.
    pub latitude: f64,
    /// Degrees, + east.
    pub longitude: f64,
    /// Metres.
    pub altitude: f64,
}

/// The preview that the camera stitched.
#[napi(object)]
pub struct PreviewImage {
    pub width: u32,
    pub height: u32,
    /// The image data as packed RGB.
    pub rgb: Buffer,
}

/// The remap planes for ffmpeg. The output is `width` x `height`.
#[napi(object)]
pub struct VideoMaps {
    pub width: u32,
    pub height: u32,
    /// Little-endian `u16` planes (`gray16le`). The value 65535 is outside that lens.
    pub x0: Buffer,
    pub y0: Buffer,
    pub x1: Buffer,
    pub y1: Buffer,
    /// The blend weight of lens 0 (`gray`).
    pub mask: Buffer,
}

/// An Insta360 .insp or .insv file. The open operation reads its trailer and calculates the level rotation one time.
/// The async tasks share the stitcher, thus a task does not copy the IMU data or calculate the rotation again.
#[napi]
pub struct Insta360File {
    path: String,
    stitcher: Arc<core::Stitcher>,
}

#[napi]
impl Insta360File {
    /// Reads the trailer. It reads only the records that the stitcher needs, and not the image or video data.
    /// The read and the level rotation run on the libuv thread pool. Thus, they do not stop the event loop.
    /// `gpu` is the use of the GPU for a full photo, as "Image Processing Acceleration" in Insta360 Studio: `'auto'`
    /// (the default) uses the GPU when there is one and the processor when the GPU cannot do the work, `'off'` always
    /// uses the processor.
    #[napi(ts_return_type = "Promise<Insta360File>")]
    pub fn open(
        path: String,
        #[napi(ts_arg_type = "'auto' | 'off'")] gpu: Option<String>,
    ) -> AsyncTask<OpenFile> {
        AsyncTask::new(OpenFile { path, gpu })
    }

    /// Is `true` if the library supports the calibration, the lens guard and the IMU data.
    #[napi(getter)]
    pub fn stitchable(&self) -> bool {
        self.stitcher.unsupported_reason().is_none()
    }

    /// The reason why the library cannot stitch the file, or null.
    #[napi(getter)]
    pub fn unsupported_reason(&self) -> Option<String> {
        self.stitcher.unsupported_reason().map(String::from)
    }

    /// The time on the camera clock when the camera made the file, as `YYYYMMDDhhmmss`.
    #[napi(getter)]
    pub fn local_time(&self) -> Option<String> {
        self.stitcher.trailer.local_time.clone()
    }

    /// The state of the lens guard or accessory: 0 = none, 4 = standard guard, 5 = premium guard.
    #[napi(getter)]
    pub fn offset_state(&self) -> u32 {
        u64::from(self.stitcher.trailer.offset_state) as u32
    }

    /// Is `true` for a `PUREVIDEO` (night) recording: the camera already filters its noise in time.
    #[napi(getter)]
    pub fn is_pure_video(&self) -> bool {
        self.stitcher.trailer.is_pure_video()
    }

    /// Is `true` when Insta360 Studio denoises this video. Studio does not denoise a video that the camera chip already filtered in time (`mctf_process_type` 2).
    #[napi(getter)]
    pub fn studio_denoises(&self) -> bool {
        self.stitcher.trailer.studio_denoises()
    }

    /// Is `true` when Insta360 Studio removes the purple fringes of this video: the camera asks for it. See `Defringer`.
    #[napi(getter)]
    pub fn studio_defringes(&self) -> bool {
        self.stitcher.trailer.studio_defringes()
    }

    /// Is `true` for a TimeShift (hyperlapse) recording.
    #[napi(getter)]
    pub fn is_time_shift(&self) -> bool {
        self.stitcher.trailer.is_time_shift()
    }

    /// Is `true` for a Bullet Time recording.
    #[napi(getter)]
    pub fn is_bullet_time(&self) -> bool {
        self.stitcher.trailer.is_bullet_time()
    }

    /// The highlight marks that the user set during the recording, in ms from the first frame.
    #[napi(getter)]
    pub fn highlights_ms(&self) -> Vec<f64> {
        self.stitcher.trailer.highlights_ms()
    }

    /// The GPS track of the recording, one point for each second. Empty if the file has no GPS data. `smooth` (the
    /// default) smooths the positions as Insta360 Studio.
    #[napi]
    pub fn gps_track(&self, smooth: Option<bool>) -> Vec<GpsPoint> {
        let track = self.stitcher.trailer.gps_track(smooth.unwrap_or(true));
        track
            .iter()
            .map(|fix| GpsPoint {
                time_ms: fix.time_ms() as f64,
                latitude: fix.latitude,
                longitude: fix.longitude,
                altitude: fix.altitude_m,
            })
            .collect()
    }

    /// The GPS track as the text of a GPX file, as "Export GPX file" of Insta360 Studio, or null if the file has no GPS
    /// data. `smooth` is as in `gpsTrack`.
    #[napi]
    pub fn gpx(&self, smooth: Option<bool>) -> Result<Option<String>> {
        self.stitcher
            .trailer
            .gpx(smooth.unwrap_or(true))
            .map_err(to_js)
    }

    /// The ISO that was set by hand on the camera, or null for auto exposure (the camera does not write the ISO then).
    #[napi(getter)]
    pub fn iso(&self) -> Option<u32> {
        self.stitcher.trailer.iso
    }

    /// The denoise setting of Insta360 Studio for this video, for `new Denoiser(width, height, strength, settings)`.
    /// `lensSize` is the width of a lens stream of the file, `fps` its frame rate.
    #[napi]
    pub fn denoise_settings(&self, lens_size: u32, fps: f64) -> DenoiseSettings {
        let s = self
            .stitcher
            .trailer
            .denoise_settings(lens_size as usize, fps);
        DenoiseSettings {
            knee: f64::from(s.knee),
            limit: s.limit,
        }
    }

    /// The name of the GPU that stitched the last full photo, or null when the processor stitched it or before the
    /// first full photo. A band (`stitchPhotoBand`) is stitched on the processor, except a band of all rows (a full photo).
    #[napi(getter)]
    pub fn photo_gpu(&self) -> Option<String> {
        self.stitcher.photo_gpu()?.ok()
    }

    /// Why the processor stitched the last full photo (no GPU, a photo that the GPU cannot stitch, the GPU
    /// option `off`, or `INSTA360_STITCH_NO_GPU`), or null when a GPU stitched it or before the first full photo.
    #[napi(getter)]
    pub fn photo_gpu_reason(&self) -> Option<String> {
        self.stitcher.photo_gpu()?.err()
    }

    /// The width and height of the preview, or null if the trailer has no preview.
    #[napi(getter)]
    pub fn preview_size(&self) -> Option<Size> {
        self.stitcher
            .trailer
            .preview_size()
            .map(|(width, height)| Size { width, height })
    }

    /// Gives the small equirectangular preview that the camera stitched.
    #[napi(ts_return_type = "Promise<PreviewImage>")]
    pub fn preview(&self) -> AsyncTask<ReadPreview> {
        AsyncTask::new(ReadPreview {
            path: self.path.clone(),
            stitcher: self.stitcher.clone(),
        })
    }

    /// Stitches the decoded raw pixels of the photo into an equirectangular image.
    /// The two lenses are side by side (`width = 2 * height`). The output has the same size and channels.
    /// Do not change or transfer `raw` until the promise is done: the stitch reads it without a copy.
    #[napi(ts_return_type = "Promise<Buffer>")]
    pub fn stitch_photo(
        &self,
        env: Env,
        raw: JsBuffer,
        width: u32,
        height: u32,
        channels: u32,
    ) -> Result<AsyncTask<StitchPhoto>> {
        Ok(AsyncTask::new(StitchPhoto {
            stitcher: self.stitcher.clone(),
            raw: Input::new(env, raw)?,
            width,
            height,
            channels,
            band: None,
        }))
    }

    /// Stitches only the output rows `firstRow` to `firstRow + rows - 1` of the photo.
    /// Use it to stitch a photo in parts, for example to show progress or to limit memory.
    /// The arguments `raw`, `width`, `height` and `channels` are the same as for `stitchPhoto`.
    /// Do not change or transfer `raw` until the promise is done: the stitch reads it without a copy.
    #[napi(ts_return_type = "Promise<Buffer>")]
    #[allow(clippy::too_many_arguments)]
    pub fn stitch_photo_band(
        &self,
        env: Env,
        raw: JsBuffer,
        width: u32,
        height: u32,
        channels: u32,
        first_row: u32,
        rows: u32,
    ) -> Result<AsyncTask<StitchPhoto>> {
        Ok(AsyncTask::new(StitchPhoto {
            stitcher: self.stitcher.clone(),
            raw: Input::new(env, raw)?,
            width,
            height,
            channels,
            band: Some((first_row, rows)),
        }))
    }

    /// Merges the photos of an HDR bracket (3 or more exposures) and stitches the result, as Insta360 Studio. Use the
    /// file of the first photo of the bracket: the output has the level of that photo. `raws` has the decoded RGB
    /// pixels (3 channels) of each photo, in any order. The output has the size of one photo.
    /// Do not change or transfer the buffers until the promise is done: the merge reads them without a copy.
    #[napi(ts_return_type = "Promise<Buffer>")]
    pub fn stitch_bracket(
        &self,
        env: Env,
        raws: Vec<JsBuffer>,
        width: u32,
        height: u32,
    ) -> Result<AsyncTask<StitchBracket>> {
        let mut inputs = Vec::with_capacity(raws.len());
        for raw in raws {
            match Input::new(env, raw) {
                Ok(input) => inputs.push(input),
                Err(error) => {
                    free_all(&mut inputs, env)?;
                    return Err(error);
                }
            }
        }
        Ok(AsyncTask::new(StitchBracket {
            stitcher: self.stitcher.clone(),
            raws: inputs,
            size: (width as usize, height as usize),
        }))
    }

    /// Makes the remap planes for a .insv file with lens streams of `lensWidth` x `lensHeight`.
    /// The output is `width` x `width / 2`. The default width is `2 * lensWidth`, which keeps the resolution of the lenses.
    /// `width` must be a multiple of 4 and at most 16384.
    /// Give the planes to ffmpeg with `FFMPEG_FILTER`. At a width of 7680, the planes use approximately 265 MB.
    #[napi(ts_return_type = "Promise<VideoMaps>")]
    pub fn video_maps(
        &self,
        lens_width: u32,
        lens_height: u32,
        width: Option<u32>,
    ) -> AsyncTask<BuildVideoMaps> {
        AsyncTask::new(BuildVideoMaps {
            stitcher: self.stitcher.clone(),
            width,
            lens_width,
            lens_height,
        })
    }
}

pub struct OpenFile {
    path: String,
    gpu: Option<String>,
}

/// The `gpu` argument: `'auto'` (also when it is not given) or `'off'`.
fn gpu_mode(gpu: Option<&str>) -> Result<core::GpuMode> {
    gpu.unwrap_or("auto").parse().map_err(to_js)
}

impl Task for OpenFile {
    type Output = core::Stitcher;
    type JsValue = Insta360File;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let gpu = gpu_mode(self.gpu.as_deref())?;
            let file = core::open_file(&self.path).map_err(to_js)?;
            let trailer = core::read_trailer(&mut BufReader::new(file)).map_err(to_js)?;
            Ok(core::Stitcher::new(trailer).with_gpu(gpu))
        })
    }

    fn resolve(&mut self, _env: Env, stitcher: Self::Output) -> Result<Self::JsValue> {
        Ok(Insta360File {
            path: std::mem::take(&mut self.path),
            stitcher: Arc::new(stitcher),
        })
    }
}

pub struct CreateDenoiser {
    size: (usize, usize),
    strength: f32,
    settings: Option<core::DenoiseSettings>,
    gpu: Option<String>,
}

impl CreateDenoiser {
    fn new(
        width: u32,
        height: u32,
        strength: Option<f64>,
        settings: Option<DenoiseSettings>,
        gpu: Option<String>,
    ) -> CreateDenoiser {
        CreateDenoiser {
            size: (width as usize, height as usize),
            strength: strength.unwrap_or(1.0) as f32,
            settings: settings.map(|s| core::DenoiseSettings {
                knee: s.knee as f32,
                limit: s.limit,
            }),
            gpu,
        }
    }
}

impl Task for CreateDenoiser {
    type Output = core::Denoiser;
    type JsValue = Denoiser;

    fn compute(&mut self) -> Result<Self::Output> {
        let (width, height) = self.size;
        guarded(|| {
            let gpu = gpu_mode(self.gpu.as_deref())?;
            core::Denoiser::with_gpu(width, height, self.strength, self.settings, gpu)
                .map_err(to_js)
        })
    }

    fn resolve(&mut self, env: Env, denoiser: Self::Output) -> Result<Self::JsValue> {
        Denoiser::of(env, denoiser)
    }
}

pub struct ReadPreview {
    path: String,
    stitcher: Arc<core::Stitcher>,
}

impl Task for ReadPreview {
    /// The width, the height and the RGB data.
    type Output = (u32, u32, Vec<u8>);
    type JsValue = PreviewImage;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let file = core::open_file(&self.path).map_err(to_js)?;
            let preview = core::read_preview(&mut BufReader::new(file), &self.stitcher.trailer)
                .map_err(to_js)?;
            Ok((preview.width, preview.height, core::preview_rgb(&preview)))
        })
    }

    fn resolve(&mut self, _env: Env, (width, height, rgb): Self::Output) -> Result<Self::JsValue> {
        Ok(PreviewImage {
            width,
            height,
            rgb: rgb.into(),
        })
    }
}

pub struct StitchPhoto {
    stitcher: Arc<core::Stitcher>,
    raw: Input,
    width: u32,
    height: u32,
    channels: u32,
    /// The first row and the number of rows, or `None` for the full photo.
    band: Option<(u32, u32)>,
}

impl Task for StitchPhoto {
    type Output = Vec<u8>;
    type JsValue = JsBuffer;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let (width, height, channels) = (
                self.width as usize,
                self.height as usize,
                self.channels as usize,
            );
            let source = core::Image {
                width,
                height,
                channels,
                data: self.raw.bytes(),
            };
            let band = self
                .band
                .map(|(first_row, rows)| (first_row as usize, rows as usize));
            self.stitcher.photo(&source, band).map_err(to_js)
        })
    }

    fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
        output_buffer(env, output)
    }

    fn finally(&mut self, env: Env) -> Result<()> {
        self.raw.free(env)
    }
}

pub struct StitchBracket {
    stitcher: Arc<core::Stitcher>,
    raws: Vec<Input>,
    size: (usize, usize),
}

impl Task for StitchBracket {
    type Output = Vec<u8>;
    type JsValue = JsBuffer;

    fn compute(&mut self) -> Result<Self::Output> {
        let (width, height) = self.size;
        guarded(|| {
            let raws = self.raws.iter().map(|raw| raw.bytes().into()).collect();
            self.stitcher
                .photo_of_bracket(raws, width, height)
                .map_err(to_js)
        })
    }

    fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
        output_buffer(env, output)
    }

    fn finally(&mut self, env: Env) -> Result<()> {
        free_all(&mut self.raws, env)
    }
}

pub struct BuildVideoMaps {
    stitcher: Arc<core::Stitcher>,
    width: Option<u32>,
    lens_width: u32,
    lens_height: u32,
}

impl Task for BuildVideoMaps {
    /// The width, the height, the x0, y0, x1 and y1 planes as bytes, and the mask.
    /// `compute` converts the planes, thus `resolve` on the event loop does not copy data.
    type Output = (usize, usize, [Vec<u8>; 4], Vec<u8>);
    type JsValue = VideoMaps;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let maps = self
                .stitcher
                .video_maps(
                    self.lens_width as usize,
                    self.lens_height as usize,
                    self.width.map(|width| width as usize),
                )
                .map_err(to_js)?;
            let (width, height) = (maps.width, maps.height);
            let (planes, mask) = maps.into_le_bytes();
            Ok((width, height, planes, mask))
        })
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        let (width, height, planes, mask) = output;
        let [x0, y0, x1, y1] = planes.map(Buffer::from);
        Ok(VideoMaps {
            width: width as u32,
            height: height as u32,
            x0,
            y0,
            x1,
            y1,
            mask: mask.into(),
        })
    }
}

/// The block denoise of a stitched video. Push the frames in order and take the filtered frames in the same order.
/// A frame is planar YUV 4:2:0 with 8 bit samples: `width x height` bytes of Y, then U, then V.
/// The filtered frame n is ready when the frame n + 3 has been pushed, and the last 3 frames come out of `finish`.
#[napi]
pub struct Denoiser {
    /// `None` after `close`.
    inner: Arc<Mutex<Option<core::Denoiser>>>,
    /// Is `true` while a call runs. The calls must be one after the other, because the frames have an order.
    busy: Arc<AtomicBool>,
    frame_bytes: u32,
    gpu: Option<String>,
    gpu_reason: Option<String>,
}

/// Marks a filter as busy until the task is dropped (after `resolve` or an error).
struct Busy(Arc<AtomicBool>);

impl Busy {
    fn acquire(flag: &Arc<AtomicBool>, filter: &str) -> Result<Busy> {
        if flag.swap(true, Ordering::AcqRel) {
            return Err(Error::from_reason(format!(
                "invalid argument: the previous call of the {filter} has not finished; await each call"
            )));
        }
        Ok(Busy(flag.clone()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[napi]
impl Denoiser {
    /// A denoise for frames of `width` x `height` pixels (even, at least 64). `settings` (from
    /// `Insta360File.denoiseSettings`) is the setting of Studio; without it, a fixed setting near Studio for a normal
    /// 8K video. `strength` multiplies the knee and the limit; the default is 1. `gpu` is as in `Insta360File.open`.
    #[napi(constructor)]
    pub fn new(
        env: Env,
        width: u32,
        height: u32,
        strength: Option<f64>,
        settings: Option<DenoiseSettings>,
        #[napi(ts_arg_type = "'auto' | 'off'")] gpu: Option<String>,
    ) -> Result<Denoiser> {
        let denoiser = CreateDenoiser::new(width, height, strength, settings, gpu).compute()?;
        Denoiser::of(env, denoiser)
    }

    /// The async form of the constructor. The start of the GPU can take seconds; it runs on the libuv thread pool,
    /// thus it does not stop the event loop.
    #[napi(ts_return_type = "Promise<Denoiser>")]
    pub fn create(
        width: u32,
        height: u32,
        strength: Option<f64>,
        settings: Option<DenoiseSettings>,
        #[napi(ts_arg_type = "'auto' | 'off'")] gpu: Option<String>,
    ) -> AsyncTask<CreateDenoiser> {
        AsyncTask::new(CreateDenoiser::new(width, height, strength, settings, gpu))
    }

    fn of(env: Env, denoiser: core::Denoiser) -> Result<Denoiser> {
        // napi-rs never frees the object of a class when the environment (a Worker) ended during the call. This call
        // fails in that environment, thus the denoiser is freed here.
        output_buffer(env, Vec::new())?;
        Ok(Denoiser {
            frame_bytes: denoiser.frame_bytes() as u32,
            gpu: denoiser.gpu().map(str::to_string),
            gpu_reason: denoiser.gpu_reason().map(str::to_string),
            inner: Arc::new(Mutex::new(Some(denoiser))),
            busy: Arc::new(AtomicBool::new(false)),
        })
    }

    /// The number of bytes of a frame: `width * height * 3 / 2`.
    #[napi(getter)]
    pub fn frame_bytes(&self) -> u32 {
        self.frame_bytes
    }

    /// The name of the GPU that filters the frames, or null when the processor filters them.
    #[napi(getter)]
    pub fn gpu(&self) -> Option<String> {
        self.gpu.clone()
    }

    /// Why the processor filters the frames (no GPU, a GPU that cannot do it, the GPU option `off`, or
    /// `INSTA360_STITCH_NO_GPU`), or null
    /// when a GPU filters them.
    #[napi(getter)]
    pub fn gpu_reason(&self) -> Option<String> {
        self.gpu_reason.clone()
    }

    /// Adds the next frame. The promise gives the filtered frame when one is ready, else null.
    /// Await each call before the next: a call during another call is an error.
    /// Do not change or transfer `frame` until the promise is done: the denoiser reads it without a copy.
    #[napi(ts_return_type = "Promise<Buffer | null>")]
    pub fn push(&self, env: Env, frame: JsBuffer) -> Result<AsyncTask<DenoiseStep>> {
        // Before the input: an error must not leave a reference to the frame.
        let busy = Busy::acquire(&self.busy, "denoiser")?;
        Ok(AsyncTask::new(DenoiseStep {
            denoiser: self.inner.clone(),
            frame: Some(Input::new(env, frame)?),
            _busy: busy,
        }))
    }

    /// Gives the next filtered frame after the last frame has been pushed, or null when there is none.
    /// Call it until it gives null. Await each call before the next.
    #[napi(ts_return_type = "Promise<Buffer | null>")]
    pub fn finish(&self) -> Result<AsyncTask<DenoiseStep>> {
        Ok(AsyncTask::new(DenoiseStep {
            denoiser: self.inner.clone(),
            frame: None,
            _busy: Busy::acquire(&self.busy, "denoiser")?,
        }))
    }

    /// Frees the frames and the GPU memory (hundreds of MB for an 8K video) without the garbage collector: it does not
    /// know the size of this memory. The work runs on the libuv thread pool: the memory is free a moment after the
    /// return. A later `push` or `finish` is an error. A second `close` does nothing.
    #[napi]
    pub fn close(&self, env: Env) -> Result<()> {
        let _busy = Busy::acquire(&self.busy, "denoiser")?;
        let denoiser = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        if denoiser.is_some() {
            env.spawn(FreeDenoiser(denoiser))?;
        }
        Ok(())
    }
}

/// Frees a denoiser on the libuv thread pool: the release of a GPU can take 100 ms. The end of the process waits for
/// this pool, but not for a thread of our own.
struct FreeDenoiser(Option<core::Denoiser>);

impl Task for FreeDenoiser {
    type Output = ();
    type JsValue = ();

    fn compute(&mut self) -> Result<Self::Output> {
        self.0 = None;
        Ok(())
    }

    fn resolve(&mut self, _env: Env, _output: Self::Output) -> Result<Self::JsValue> {
        Ok(())
    }
}

pub struct DenoiseStep {
    denoiser: Arc<Mutex<Option<core::Denoiser>>>,
    /// The frame to push, or `None` for `finish`.
    frame: Option<Input>,
    _busy: Busy,
}

impl Task for DenoiseStep {
    type Output = Option<Vec<u8>>;
    type JsValue = Option<JsBuffer>;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let mut denoiser = self.denoiser.lock().map_err(|_| {
                Error::from_reason("internal error: the denoiser stopped after a panic")
            })?;
            denoiser
                .as_mut()
                .ok_or_else(|| Error::from_reason("invalid argument: the denoiser is closed"))?
                .step(self.frame.as_ref().map(Input::bytes))
                .map_err(to_js)
        })
    }

    fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
        output.map(|frame| output_buffer(env, frame)).transpose()
    }

    fn finally(&mut self, env: Env) -> Result<()> {
        self.frame.as_mut().map_or(Ok(()), |frame| frame.free(env))
    }
}

/// The filter for the purple fringes of a stitched video. Give it the frames in order, after the denoise.
/// A frame is planar YUV 4:2:0: `width x height` samples of Y, then U, then V.
#[napi]
pub struct Defringer {
    /// `None` after `close`.
    inner: Arc<Mutex<Option<core::Defringer>>>,
    /// See `Denoiser`.
    busy: Arc<AtomicBool>,
    frame_bytes: u32,
}

#[napi]
impl Defringer {
    /// A filter for frames of `width` x `height` pixels (even). A sample has 8 bits, or with `tenBits` 10 bits in two
    /// bytes, the low byte first (`yuv420p10le`).
    #[napi(constructor)]
    pub fn new(width: u32, height: u32, ten_bits: Option<bool>) -> Result<Defringer> {
        guarded(|| {
            let filter = core::Defringer::new(width as usize, height as usize).map_err(to_js)?;
            let filter = if ten_bits == Some(true) {
                filter.with_ten_bits()
            } else {
                filter
            };
            Ok(Defringer {
                frame_bytes: filter.frame_bytes() as u32,
                inner: Arc::new(Mutex::new(Some(filter))),
                busy: Arc::new(AtomicBool::new(false)),
            })
        })
    }

    /// The number of bytes of a frame.
    #[napi(getter)]
    pub fn frame_bytes(&self) -> u32 {
        self.frame_bytes
    }

    /// Gives the next frame without its purple fringes. Only the colour (U and V) changes.
    /// Await each call before the next: a call during another call is an error.
    /// Do not change or transfer `frame` until the promise is done.
    #[napi(ts_return_type = "Promise<Buffer>")]
    pub fn apply(&self, env: Env, frame: JsBuffer) -> Result<AsyncTask<DefringeStep>> {
        // Before the input: an error must not leave a reference to the frame.
        let busy = Busy::acquire(&self.busy, "fringe filter")?;
        Ok(AsyncTask::new(DefringeStep {
            filter: self.inner.clone(),
            frame: Input::new(env, frame)?,
            _busy: busy,
        }))
    }

    /// Frees the memory of the filter without the garbage collector. A later `apply` is an error. A second `close` does
    /// nothing.
    #[napi]
    pub fn close(&self) -> Result<()> {
        let _busy = Busy::acquire(&self.busy, "fringe filter")?;
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        Ok(())
    }
}

pub struct DefringeStep {
    filter: Arc<Mutex<Option<core::Defringer>>>,
    frame: Input,
    _busy: Busy,
}

impl Task for DefringeStep {
    type Output = Vec<u8>;
    type JsValue = JsBuffer;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let mut filter = self.filter.lock().map_err(|_| {
                Error::from_reason("internal error: the fringe filter stopped after a panic")
            })?;
            let filter = filter.as_mut().ok_or_else(|| {
                Error::from_reason("invalid argument: the fringe filter is closed")
            })?;
            let mut frame = self.frame.bytes().to_vec();
            filter.apply(&mut frame).map_err(to_js)?;
            Ok(frame)
        })
    }

    fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
        output_buffer(env, output)
    }

    fn finally(&mut self, env: Env) -> Result<()> {
        self.frame.free(env)
    }
}

pub struct SphericalMp4 {
    input: String,
    output: String,
}

impl Task for SphericalMp4 {
    type Output = ();
    type JsValue = ();

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            core::write_spherical_mp4_file(self.input.as_ref(), self.output.as_ref()).map_err(to_js)
        })
    }

    fn resolve(&mut self, _env: Env, _output: Self::Output) -> Result<Self::JsValue> {
        Ok(())
    }
}

/// Copies the MP4 file at `input` to `output` and adds the 360 video metadata (Spherical Video V1 and V2).
/// It also moves the `moov` box to the start, the same as ffmpeg `-movflags +faststart`.
/// Give ffmpeg an output without `+faststart`, then use this function. `output` must be a different file.
/// The function writes a temporary file next to `output` and renames it. Thus, after an error, `output` did not change.
/// It refuses a fragmented MP4 file. It also refuses a file a little smaller than 4 GB with 32-bit data offsets.
#[napi(ts_return_type = "Promise<void>")]
pub fn add_spherical_metadata(input: String, output: String) -> AsyncTask<SphericalMp4> {
    AsyncTask::new(SphericalMp4 { input, output })
}

/// The ffmpeg `-filter_complex` for `videoMaps`. Input 0 is the .insv file.
/// Inputs 1 to 4 are x0, y0, x1 and y1 (`gray16le`). Input 5 is the mask (`gray`).
#[napi]
pub const FFMPEG_FILTER: &str = core::FFMPEG_FILTER;

/// Gives the UTC offset of the camera in minutes, from the camera clock and the same time in UTC.
/// It gives null if the difference is not a real time zone. In that condition, the camera clock is wrong.
#[napi]
pub fn camera_utc_offset_minutes(local_time: String, utc_unix_seconds: i64) -> Option<i32> {
    core::camera_utc_offset_minutes(&local_time, utc_unix_seconds)
}
