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
#[napi(custom_finalize)]
pub struct Insta360File {
    path: String,
    stitcher: Arc<core::Stitcher>,
    /// The memory of the motion data, for the garbage collector: 2.5 MB for a recording of 2 minutes or more. A program
    /// that looks at 1000 recordings else has 1.8 GB before the first collection.
    bytes: i64,
}

impl ObjectFinalize for Insta360File {
    fn finalize(self, mut env: Env) -> Result<()> {
        env.adjust_external_memory(-self.bytes).map(drop)
    }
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

    /// Makes a live view of a photo, with one frame (0). `lensSize` is the height of the photo in the file. For a video,
    /// use `Recording.liveView`.
    #[napi]
    pub fn live_view(&self, lens_size: u32) -> Result<LiveView> {
        guarded(|| {
            core::LiveView::photo(&self.stitcher, lens_size as usize)
                .map(LiveView)
                .map_err(to_js)
        })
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
        first_row: f64,
        rows: f64,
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

    fn resolve(&mut self, mut env: Env, stitcher: Self::Output) -> Result<Self::JsValue> {
        let imu = stitcher.trailer.imu.as_ref();
        let bytes = imu.map_or(0, |imu| {
            size_of_val(&imu.ts[..]) + size_of_val(&imu.raw[..])
        });
        let bytes = bytes as i64;
        env.adjust_external_memory(bytes)?;
        Ok(Insta360File {
            bytes,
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
    ten_bits: bool,
}

impl CreateDenoiser {
    fn new(
        width: u32,
        height: u32,
        strength: Option<f64>,
        settings: Option<DenoiseSettings>,
        gpu: Option<String>,
        ten_bits: Option<bool>,
    ) -> CreateDenoiser {
        CreateDenoiser {
            size: (width as usize, height as usize),
            strength: strength.unwrap_or(1.0) as f32,
            settings: settings.map(|s| core::DenoiseSettings {
                knee: s.knee as f32,
                limit: s.limit,
            }),
            gpu,
            ten_bits: ten_bits.unwrap_or(false),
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
            let make = match self.ten_bits {
                true => core::Denoiser::with_ten_bits,
                false => core::Denoiser::with_gpu,
            };
            make(width, height, self.strength, self.settings, gpu).map_err(to_js)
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
    band: Option<(f64, f64)>,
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
            let row = |n| whole_number(n, "row");
            let band = self
                .band
                .map(|(first, rows)| Ok((row(first)?, row(rows)?)))
                .transpose()
                .map_err(to_js)?;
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

/// Marks a filter as busy until the task is dropped (after `resolve` or an error).
struct Busy(Arc<AtomicBool>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The object of the library in a class that takes frames.
struct Native<T> {
    /// `None` after `close`.
    inner: Arc<Mutex<Option<T>>>,
    /// Is `true` while a call runs. The calls must be one after the other, because the frames have an order.
    busy: Arc<AtomicBool>,
    /// For the errors.
    name: &'static str,
}

impl<T: Send + 'static> Native<T> {
    fn new(env: Env, name: &'static str, inner: T) -> Result<Self> {
        // napi-rs never frees the object of a class when the environment (a Worker) ended during the call. This call
        // fails in that environment, thus the object is freed here.
        output_buffer(env, Vec::new())?;
        Ok(Native {
            inner: Arc::new(Mutex::new(Some(inner))),
            busy: Arc::new(AtomicBool::new(false)),
            name,
        })
    }

    fn acquire(&self) -> Result<Busy> {
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err(Error::from_reason(format!(
                "invalid argument: the previous call of the {} has not finished; await each call",
                self.name
            )));
        }
        Ok(Busy(self.busy.clone()))
    }

    /// Runs `work` with the bytes of `frame` on the libuv thread pool.
    fn step(
        &self,
        env: Env,
        frame: Option<JsBuffer>,
        mut work: impl FnMut(&mut T, &[u8]) -> core::Result<Option<Vec<u8>>> + Send + 'static,
    ) -> Result<AsyncTask<Step>> {
        // Before the input: an error must not leave a reference to the frame.
        let busy = self.acquire()?;
        let (inner, name) = (self.inner.clone(), self.name);
        Ok(AsyncTask::new(Step {
            frame: frame.map(|frame| Input::new(env, frame)).transpose()?,
            work: Box::new(move |frame| {
                let mut inner = inner.lock().map_err(|_| {
                    Error::from_reason(format!("internal error: the {name} stopped after a panic"))
                })?;
                let inner = inner.as_mut().ok_or_else(|| {
                    Error::from_reason(format!("invalid argument: the {name} is closed"))
                })?;
                work(inner, frame).map_err(to_js)
            }),
            _busy: busy,
        }))
    }

    fn close(&self, env: Env) -> Result<()> {
        let _busy = self.acquire()?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        if inner.is_some() {
            env.spawn(Free(inner))?;
        }
        Ok(())
    }
}

/// Frees an object on the libuv thread pool: the release of a GPU can take 100 ms. The end of the process waits for
/// this pool, but not for a thread of our own.
struct Free<T>(Option<T>);

impl<T: Send + 'static> Task for Free<T> {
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

type Work = Box<dyn FnMut(&[u8]) -> Result<Option<Vec<u8>>> + Send>;

/// One call of a class that takes frames. Without a frame, `work` gets no bytes.
pub struct Step {
    frame: Option<Input>,
    work: Work,
    _busy: Busy,
}

impl Task for Step {
    type Output = Option<Vec<u8>>;
    type JsValue = Option<JsBuffer>;

    fn compute(&mut self) -> Result<Self::Output> {
        let frame = self.frame.as_ref().map_or(&[][..], Input::bytes);
        guarded(|| (self.work)(frame))
    }

    fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
        output.map(|frame| output_buffer(env, frame)).transpose()
    }

    fn finally(&mut self, env: Env) -> Result<()> {
        self.frame.as_mut().map_or(Ok(()), |frame| frame.free(env))
    }
}

/// The block denoise of a stitched video. Push the frames in order and take the filtered frames in the same order.
/// A frame is planar YUV 4:2:0: `width x height` samples of Y, then U, then V.
/// The filtered frame n is ready when the frame n + 3 has been pushed, and the last 3 frames come out of `finish`.
#[napi]
pub struct Denoiser {
    native: Native<core::Denoiser>,
    frame_bytes: u32,
    gpu: Option<String>,
    gpu_reason: Option<String>,
}

#[napi]
impl Denoiser {
    /// A denoise for frames of `width` x `height` pixels (even, at least 64). `settings` (from
    /// `Insta360File.denoiseSettings`) is the setting of Studio; without it, a fixed setting near Studio for a normal
    /// 8K video. `strength` multiplies the knee and the limit; the default is 1. `gpu` is as in `Insta360File.open`.
    /// A sample has 8 bits, or with `tenBits` 10 bits in two bytes, the low byte first (`yuv420p10le`).
    #[napi(constructor)]
    pub fn new(
        env: Env,
        width: u32,
        height: u32,
        strength: Option<f64>,
        settings: Option<DenoiseSettings>,
        #[napi(ts_arg_type = "'auto' | 'off'")] gpu: Option<String>,
        ten_bits: Option<bool>,
    ) -> Result<Denoiser> {
        let denoiser =
            CreateDenoiser::new(width, height, strength, settings, gpu, ten_bits).compute()?;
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
        ten_bits: Option<bool>,
    ) -> AsyncTask<CreateDenoiser> {
        AsyncTask::new(CreateDenoiser::new(
            width, height, strength, settings, gpu, ten_bits,
        ))
    }

    fn of(env: Env, denoiser: core::Denoiser) -> Result<Denoiser> {
        Ok(Denoiser {
            frame_bytes: denoiser.frame_bytes() as u32,
            gpu: denoiser.gpu().map(str::to_string),
            gpu_reason: denoiser.gpu_reason().map(str::to_string),
            native: Native::new(env, "denoiser", denoiser)?,
        })
    }

    /// The number of bytes of a frame: `width * height * 3 / 2`, two times that for 10 bits.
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
    pub fn push(&self, env: Env, frame: JsBuffer) -> Result<AsyncTask<Step>> {
        self.native.step(env, Some(frame), |denoiser, frame| {
            denoiser.step(Some(frame))
        })
    }

    /// Gives the next filtered frame after the last frame has been pushed, or null when there is none.
    /// Call it until it gives null. Await each call before the next.
    #[napi(ts_return_type = "Promise<Buffer | null>")]
    pub fn finish(&self, env: Env) -> Result<AsyncTask<Step>> {
        self.native
            .step(env, None, |denoiser, _| denoiser.step(None))
    }

    /// Frees the frames and the GPU memory (hundreds of MB for an 8K video) without the garbage collector: it does not
    /// know the size of this memory. The work runs on the libuv thread pool: the memory is free a moment after the
    /// return. A later `push` or `finish` is an error. A second `close` does nothing.
    #[napi]
    pub fn close(&self, env: Env) -> Result<()> {
        self.native.close(env)
    }
}

/// The filter for the purple fringes of a stitched video. Give it the frames in order, after the denoise.
/// A frame is planar YUV 4:2:0: `width x height` samples of Y, then U, then V.
#[napi]
pub struct Defringer {
    native: Native<core::Defringer>,
    frame_bytes: u32,
}

#[napi]
impl Defringer {
    /// A filter for frames of `width` x `height` pixels (even). A sample has 8 bits, or with `tenBits` 10 bits in two
    /// bytes, the low byte first (`yuv420p10le`).
    #[napi(constructor)]
    pub fn new(env: Env, width: u32, height: u32, ten_bits: Option<bool>) -> Result<Defringer> {
        guarded(|| {
            let filter = core::Defringer::new(width as usize, height as usize).map_err(to_js)?;
            let filter = if ten_bits == Some(true) {
                filter.with_ten_bits()
            } else {
                filter
            };
            Ok(Defringer {
                frame_bytes: filter.frame_bytes() as u32,
                native: Native::new(env, "fringe filter", filter)?,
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
    pub fn apply(&self, env: Env, frame: JsBuffer) -> Result<AsyncTask<Step>> {
        self.native.step(env, Some(frame), |filter, frame| {
            let mut frame = frame.to_vec();
            filter.apply(&mut frame)?;
            Ok(Some(frame))
        })
    }

    /// Frees the memory of the filter without the garbage collector. A later `apply` is an error. A second `close` does
    /// nothing.
    #[napi]
    pub fn close(&self, env: Env) -> Result<()> {
        self.native.close(env)
    }
}

/// A file of a recording. The camera splits a long recording into more files.
#[napi(object)]
#[derive(Clone)]
pub struct RecordingPart {
    /// The .insv or .lrv file. When each lens has its own file (X3, ONE X2, ONE X): the `_00_` file.
    pub path: String,
    /// The number of frames of the video stream, for example `nb_frames` of ffprobe. For two streams, the smaller number.
    pub frame_count: u32,
    /// The `_10_` file with lens 1, when each lens has its own file.
    pub second_lens: Option<String>,
}

/// The options of `Recording.open`. The default is that of Insta360 Studio.
#[napi(object)]
#[derive(Default)]
pub struct RecordingOptions {
    /// `'lock'`: a level horizon and a fixed view direction. `'follow'`: a level horizon, and the view turns with the
    /// camera. `'off'`: the video turns and tilts with the camera. The default is `'follow'` for a TimeShift, else `'lock'`.
    #[napi(ts_type = "'lock' | 'follow' | 'off'")]
    pub stabilization: Option<String>,
    /// Corrects the rolling shutter (the default is `true`).
    pub rolling_shutter: Option<bool>,
    /// The time range in seconds. The first frame is at 0.
    pub start: Option<f64>,
    pub end: Option<f64>,
    /// Cuts an end without a time as Studio: the trim that the camera wrote, and the part of a Bullet Time clip where
    /// the camera turns (the default is `true`).
    pub camera_trim: Option<bool>,
    /// The rotations of the Bullet Time view: the centre of the picture looks along the stick. Only for a Bullet Time
    /// clip. Use it with `seamFlow: false`.
    pub bullet_time_view: Option<bool>,
}

/// The options of `Recording.videoStitcher`. The default is that of the CLI without denoise.
#[napi(object)]
#[derive(Default)]
pub struct VideoStitcherOptions {
    /// The width of the output, a multiple of 4. The default is two times the size of the lens streams.
    pub width: Option<u32>,
    /// The size of the lens pictures, when you scale them before the stitch.
    pub scaled_lens_size: Option<u32>,
    /// The file is a small copy of the camera (.lrv).
    pub small_copy: Option<bool>,
    /// A sample has 10 bits in two bytes, the low byte first (`yuv420p10le`).
    pub ten_bits: Option<bool>,
    /// Aligns the two lenses at the seam (the default is `true`).
    pub seam_flow: Option<bool>,
    /// Matches the colours of the two lenses at the seam (the default is `true`).
    pub color_fusion: Option<bool>,
    /// Makes the seam flow with a neural network: `'builtin'` is that of this library, another value is the path of an
    /// ONNX file. Without it, the seam flow is the DIS flow. It has no effect with `seamFlow: false`.
    pub seam_model: Option<String>,
    /// Mixes the flow of `seamModel` with the DIS flow.
    pub seam_mix: Option<bool>,
    /// As in `Insta360File.open`.
    #[napi(ts_type = "'auto' | 'off'")]
    pub gpu: Option<String>,
}

/// The camera data of a video recording of one or more files: the frames that Insta360 Studio keeps, and the rotation
/// of each one. Output frame n is at the time n / fps. A frame that the camera did not write repeats the frame before
/// it, as the filter `fps` of ffmpeg does.
#[napi(custom_finalize)]
pub struct Recording {
    stitcher: Arc<core::Stitcher>,
    rotations: Arc<[core::FrameRotation]>,
    /// The memory of the rotations, for the garbage collector.
    bytes: i64,
    /// The number of output frames of the whole recording.
    #[napi(readonly)]
    pub frame_count: u32,
    /// The number of output frames of each file. If a file has fewer frames, repeat its last frame.
    #[napi(readonly)]
    pub part_frames: Vec<u32>,
    /// Is `false` if the frame times in the files are not usable. Each frame of the files is then one output frame: do
    /// not use the filter `fps` of ffmpeg.
    #[napi(readonly)]
    pub file_times: bool,
    /// The first output frame of the range. Give the video stitcher the `count` frames from this frame.
    #[napi(readonly)]
    pub first: u32,
    /// The number of frames of the range.
    #[napi(readonly)]
    pub count: u32,
    /// Is `true` if the range goes to the end of the recording, and no option or cut asked for its end.
    #[napi(readonly)]
    pub to_end: bool,
    bullet_time_cut: Option<(u32, u32)>,
    /// What is not as usual with this recording, for the user.
    #[napi(readonly)]
    pub notes: Vec<String>,
}

impl ObjectFinalize for Recording {
    fn finalize(self, mut env: Env) -> Result<()> {
        env.adjust_external_memory(-self.bytes).map(drop)
    }
}

#[napi]
impl Recording {
    /// Reads the frame times and the motion data of the files, on the libuv thread pool. `fps` is the frame rate of the
    /// video streams.
    #[napi(ts_return_type = "Promise<Recording>")]
    pub fn open(
        parts: Vec<RecordingPart>,
        fps: f64,
        options: Option<RecordingOptions>,
    ) -> AsyncTask<OpenRecording> {
        AsyncTask::new(OpenRecording {
            parts,
            fps,
            options: options.unwrap_or_default(),
        })
    }

    /// The first and the last frame of the cut of a Bullet Time clip, or null.
    #[napi(getter)]
    pub fn bullet_time_cut(&self) -> Option<Vec<u32>> {
        self.bullet_time_cut.map(|(first, last)| vec![first, last])
    }

    /// The row at which a lens stream of `lensWidth` x `lensHeight` goes in a square of `lensWidth` x `lensWidth`, or
    /// null for a square stream. Bullet Time has streams with half the height: pad each one with the filter `pad` of
    /// ffmpeg before the stitch.
    #[napi]
    pub fn band_offset(&self, lens_width: u32, lens_height: u32) -> Result<Option<u32>> {
        let trailer = &self.stitcher.trailer;
        core::band_offset(trailer, lens_width as usize, lens_height as usize)
            .map(|row| row.map(|row| row as u32))
            .map_err(to_js)
    }

    /// Makes a live view of the frames of the range, for a player. `lensSize` is the size of the lens streams in the file.
    /// `smallCopy`: the file is a small copy of the camera (.lrv).
    #[napi]
    pub fn live_view(&self, lens_size: u32, small_copy: Option<bool>) -> Result<LiveView> {
        guarded(|| {
            let small_copy = small_copy.unwrap_or(false);
            let rotations = self.rotations.clone();
            core::LiveView::video(&self.stitcher, rotations, lens_size as usize, small_copy)
                .map(LiveView)
                .map_err(to_js)
        })
    }

    /// Makes a stitcher for the frames of the range. `lensSize` is the size of the lens streams in the file. The start
    /// of the GPU can take seconds; it runs on the libuv thread pool.
    #[napi(ts_return_type = "Promise<VideoStitcher>")]
    pub fn video_stitcher(
        &self,
        lens_size: u32,
        options: Option<VideoStitcherOptions>,
    ) -> AsyncTask<CreateVideoStitcher> {
        AsyncTask::new(CreateVideoStitcher {
            stitcher: self.stitcher.clone(),
            rotations: self.rotations.clone(),
            lens_size,
            options: options.unwrap_or_default(),
        })
    }
}

pub struct OpenRecording {
    parts: Vec<RecordingPart>,
    fps: f64,
    options: RecordingOptions,
}

impl Task for OpenRecording {
    type Output = Recording;
    type JsValue = Recording;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let given = &self.options;
            let mode = given.stabilization.as_deref().map(str::parse).transpose();
            let options = core::RecordingOptions {
                stabilization: mode.map_err(to_js)?,
                rolling_shutter: given.rolling_shutter.unwrap_or(true),
                start: given.start,
                end: given.end,
                camera_trim: given.camera_trim.unwrap_or(true),
                bullet_time_view: given.bullet_time_view.unwrap_or(false),
            };
            let open = |part: &RecordingPart| {
                let second_lens = part.second_lens.as_ref();
                core::RecordingPart::open(&part.path, second_lens, part.frame_count as usize)
            };
            let parts: core::Result<Vec<_>> = self.parts.iter().map(open).collect();
            let recording = core::Recording::open(&mut parts.map_err(to_js)?, self.fps, &options)
                .map_err(to_js)?;
            let bytes = |rotation: &core::FrameRotation| {
                let rows = rotation.rows.iter().map(|rows| size_of_val(&rows[..]));
                size_of_val(rotation) + rows.sum::<usize>()
            };
            let count = |frames: usize| frames as u32;
            Ok(Recording {
                frame_count: count(recording.frame_count),
                part_frames: recording.part_frames.into_iter().map(count).collect(),
                file_times: recording.file_times,
                first: count(recording.first),
                count: count(recording.rotations.len()),
                to_end: recording.to_end,
                bullet_time_cut: (recording.bullet_time_cut)
                    .map(|(first, last)| (count(first), count(last))),
                notes: recording.notes,
                stitcher: Arc::new(recording.stitcher),
                bytes: recording.rotations.iter().map(bytes).sum::<usize>() as i64,
                rotations: recording.rotations.into(),
            })
        })
    }

    fn resolve(&mut self, mut env: Env, recording: Self::Output) -> Result<Self::JsValue> {
        // It can collect garbage for 100 ms, thus it comes before the check.
        env.adjust_external_memory(recording.bytes)?;
        // An error in a Worker that ended, see `Native::new`: the rotations can have 90 MB for each hour. Nothing slow
        // comes after it: the Worker can end in that time.
        output_buffer(env, Vec::new())
            .inspect_err(|_| drop(env.adjust_external_memory(-recording.bytes)))?;
        Ok(recording)
    }
}

pub struct CreateVideoStitcher {
    stitcher: Arc<core::Stitcher>,
    rotations: Arc<[core::FrameRotation]>,
    lens_size: u32,
    options: VideoStitcherOptions,
}

impl Task for CreateVideoStitcher {
    type Output = core::VideoStitcher;
    type JsValue = VideoStitcher;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let given = &self.options;
            let options = core::VideoStitcherOptions {
                seam_flow: given.seam_flow.unwrap_or(true),
                color_fusion: given.color_fusion.unwrap_or(true),
                gpu: gpu_mode(given.gpu.as_deref())?,
            };
            let seam_model = given.seam_model.as_ref().map(core::SeamModel::named);
            let frames = core::FrameOptions {
                width: given.width.map(|width| width as usize),
                scaled_lens_size: given.scaled_lens_size.map(|size| size as usize),
                small_copy: given.small_copy.unwrap_or(false),
                ten_bits: given.ten_bits.unwrap_or(false),
                seam_model: seam_model.transpose().map_err(to_js)?,
                seam_mix: given.seam_mix.unwrap_or(false),
            };
            let frames = self
                .stitcher
                .frame_stitcher_with(self.lens_size as usize, &frames)
                .map_err(to_js)?;
            let rotations = self.rotations.clone();
            Ok(core::VideoStitcher::new(frames, rotations, &options))
        })
    }

    fn resolve(&mut self, env: Env, video: Self::Output) -> Result<Self::JsValue> {
        let frames = video.frames();
        Ok(VideoStitcher {
            width: frames.width() as u32,
            height: frames.height() as u32,
            input_frame_bytes: frames.input_frame_bytes() as u32,
            output_frame_bytes: frames.output_frame_bytes() as u32,
            gpu: video.gpu().map(str::to_string),
            gpu_reason: video.gpu_reason().map(str::to_string),
            native: Native::new(env, "video stitcher", video)?,
        })
    }
}

/// Gives where the two lens pictures show the directions of a view, to draw a video or a photo on a screen without a
/// stitch of the full sphere. From `Recording.liveView` or `Insta360File.liveView`. The app keeps the decoded lens
/// pictures on the GPU and draws a mesh over its screen: with `points`, each corner of the mesh gets its position in the
/// two pictures and the weight to mix them. The seam flow and the colour fusion are not in it: at the seam, a stitched
/// frame is better.
#[napi]
pub struct LiveView(core::LiveView);

#[napi]
impl LiveView {
    /// The lens positions of frame `n` of the range (0 for a photo) for the directions of a view.
    /// A direction has 3 values, of any length: x (right), y (up) and z (to the centre of the stitched picture). The
    /// result has 5 values for each one: x and y in the picture of lens 0, x and y in that of lens 1 (0 to 1, from the top
    /// left corner of the lens picture), and the weight of lens 0 (0 to 1). When a weight is 0, the position in that lens
    /// has no meaning.
    /// The streams of a Bullet Time clip show only the lower half of each lens. Above it, y is less than 0: draw black.
    /// Between two corners of a mesh, a linear interpolation is sufficient when they are not more than 1 degree apart.
    #[napi]
    pub fn points(&self, n: f64, directions: &[f32]) -> Result<Float32Array> {
        guarded(|| {
            let points = frame_number(n).and_then(|n| self.0.points(n, directions));
            points.map(Float32Array::new).map_err(to_js)
        })
    }
}

fn frame_number(n: f64) -> core::Result<usize> {
    whole_number(n, "frame")
}

/// The number of a frame or a row from JS. A conversion to `u32` makes 0 of NaN and of 2^32, and cuts a fraction.
fn whole_number(n: f64, what: &str) -> core::Result<usize> {
    if n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&n) {
        Ok(n as usize)
    } else {
        let reason = format!("{n} is not the number of a {what}");
        Err(core::Error::InvalidArgument(reason))
    }
}

/// Stitches the frames of a video, from `Recording.videoStitcher`. Push the decoded frames in order and take the
/// stitched frames in the same order. An input frame is planar YUV 4:2:0 in full range, with the two lens pictures
/// stacked (lens 0 on top): the samples of Y, then U, then V. An output frame has the same form.
#[napi]
pub struct VideoStitcher {
    native: Native<core::VideoStitcher>,
    /// The size of an output frame.
    #[napi(readonly)]
    pub width: u32,
    #[napi(readonly)]
    pub height: u32,
    /// The number of bytes of an input frame.
    #[napi(readonly)]
    pub input_frame_bytes: u32,
    /// The number of bytes of an output frame.
    #[napi(readonly)]
    pub output_frame_bytes: u32,
    gpu: Option<String>,
    gpu_reason: Option<String>,
}

#[napi]
impl VideoStitcher {
    /// The name of the GPU that stitches the frames, or null when the processor stitches them.
    #[napi(getter)]
    pub fn gpu(&self) -> Option<String> {
        self.gpu.clone()
    }

    /// Why the processor stitches the frames, or null when a GPU stitches them.
    #[napi(getter)]
    pub fn gpu_reason(&self) -> Option<String> {
        self.gpu_reason.clone()
    }

    /// Adds the next frame. The promise gives the next stitched frame when one is ready, else null: the first one comes
    /// with the fourth frame (without the seam flow, with the first), or one frame later on the GPU. Await each call before
    /// the next: a call during another call is an error. Do not change or transfer `frame` until the promise is done.
    #[napi(ts_return_type = "Promise<Buffer | null>")]
    pub fn push(&self, env: Env, frame: JsBuffer) -> Result<AsyncTask<Step>> {
        self.native
            .step(env, Some(frame), |video, frame| video.push(frame.to_vec()))
    }

    /// Gives the next stitched frame after the last frame has been pushed, or null when there is none.
    /// Call it until it gives null. Await each call before the next.
    #[napi(ts_return_type = "Promise<Buffer | null>")]
    pub fn finish(&self, env: Env) -> Result<AsyncTask<Step>> {
        self.native.step(env, None, |video, _| video.finish())
    }

    /// Stitches frame `n` of the range at once, for a jump. It does not change the sequence of `push`. The seam can be a
    /// little different, because the seam flow does not use the frames near it. To follow a drag, switch `seamFlow` off: it
    /// needs most of the time.
    /// Do not change or transfer `frame` until the promise is done.
    #[napi(ts_return_type = "Promise<Buffer>")]
    pub fn frame(&self, env: Env, n: f64, frame: JsBuffer) -> Result<AsyncTask<Step>> {
        self.native.step(env, Some(frame), move |video, frame| {
            video.frame(frame_number(n)?, frame).map(Some)
        })
    }

    /// Starts the sequence again: the next `push` is frame `n` of the range. The frames that did not come out are lost.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn seek(&self, env: Env, n: f64) -> Result<AsyncTask<Step>> {
        self.native.step(env, None, move |video, _| {
            video.seek(frame_number(n)?);
            Ok(None)
        })
    }

    /// Frees the frames and the GPU memory without the garbage collector, as `Denoiser.close`.
    #[napi]
    pub fn close(&self, env: Env) -> Result<()> {
        self.native.close(env)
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
/// The X3, the ONE X2 and the ONE X write one file for each lens. Give the `_00_` file as input 0 and the `_10_` file as
/// input 6, and replace `[0:v:0]` with `[6:v:0]` and then `[0:v:1]` with `[0:v:0]`.
#[napi]
pub const FFMPEG_FILTER: &str = core::FFMPEG_FILTER;

/// Gives the UTC offset of the camera in minutes, from the camera clock and the same time in UTC.
/// It gives null if the difference is not a real time zone. In that condition, the camera clock is wrong.
#[napi]
pub fn camera_utc_offset_minutes(local_time: String, utc_unix_seconds: i64) -> Option<i32> {
    core::camera_utc_offset_minutes(&local_time, utc_unix_seconds)
}
