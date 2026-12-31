//! The Node.js bindings. A trailer read reads only the records that it needs.
//! The stitch operations run on the libuv thread pool. Thus, they do not stop the event loop.

use std::cell::RefCell;
use std::ffi::{c_void, OsString};
use std::io::BufReader;
use std::ops::Range;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};

use insta360_stitch as core;
use napi::bindgen_prelude::*;
use napi::{sys, JsBuffer, NapiRaw, NapiValue, Ref};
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
                "invalid argument: the data must be a Buffer or a Uint8Array",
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

fn gps_points(track: Vec<core::GpsFix>) -> Vec<GpsPoint> {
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

    /// The name of the camera, for example `Insta360 X5`, or null.
    #[napi(getter)]
    pub fn camera(&self) -> Option<String> {
        self.stitcher.trailer.camera.clone()
    }

    /// The name of the recording mode, as Insta360 Studio has it: for example `VIDEO_NORMAL`, `VIDEO_TIMESHIFT`,
    /// `PHOTO_NORMAL` or `PHOTO_HDR`. Null if the file has no mode, or one that this library does not know.
    #[napi(getter)]
    pub fn recording_mode(&self) -> Option<&'static str> {
        self.stitcher.trailer.recording_mode()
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
        gps_points(self.stitcher.trailer.gps_track(smooth.unwrap_or(true)))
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
    pub fn live_view(&self, env: Env, lens_size: u32) -> Result<LiveView> {
        guarded(|| {
            let view = core::LiveView::photo(&self.stitcher, lens_size as usize);
            LiveView::of(env, view.map_err(to_js)?)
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

    /// Stitches the full photo in bands of `rowsPerBand` rows (at least 1) and gives each band to
    /// `handler(firstRow, band)`, from the top to the bottom. A program that writes the bands to a file then does not hold
    /// the full output. The GPU stitches the photo as in `stitchPhoto`. The other arguments are the same as for
    /// `stitchPhoto`.
    /// The handler runs on the event loop, and the stitch waits for it. An error in the handler stops the stitch, and the
    /// promise gives that error. The handler must not be `async`: the stitch does not wait for a promise.
    /// Do not change or transfer `raw` until the promise is done: the stitch reads it without a copy.
    #[napi(ts_return_type = "Promise<void>")]
    #[allow(clippy::too_many_arguments)]
    pub fn stitch_photo_bands(
        &self,
        env: Env,
        raw: JsBuffer,
        width: f64,
        height: f64,
        channels: f64,
        rows_per_band: f64,
        #[napi(ts_arg_type = "(firstRow: number, band: Buffer) => void")] handler: Unknown,
    ) -> Result<AsyncTask<StitchPhotoBands>> {
        let mut raw = Input::new(env, raw)?;
        let handler = BandHandler::new(env, handler);
        if handler.is_err() {
            raw.free(env)?;
        }
        Ok(AsyncTask::new(StitchPhotoBands {
            stitcher: self.stitcher.clone(),
            raw,
            size: [width, height, channels],
            rows_per_band,
            handler: handler?,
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
            let row = |n| whole_number(n, "the number of a row");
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

/// Gives the result of the handler to the stitch.
type Answer = Sender<Result<()>>;

/// A band for the JS handler. `answer` gets the result of the handler.
struct Band {
    first_row: usize,
    pixels: Vec<u8>,
    answer: Answer,
    thrown: Arc<Mutex<Option<Thrown>>>,
}

/// What a handler threw: an object with the member `value`, because a reference to a string or a symbol is not possible.
struct Thrown(Ref<()>);

// SAFETY: only the JS thread uses the reference.
unsafe impl Send for Thrown {}

/// Gives a band to the JS handler. Node.js calls it on the JS thread.
unsafe extern "C" fn give_band(
    env: sys::napi_env,
    handler: sys::napi_value,
    _context: *mut c_void,
    band: *mut c_void,
) {
    // SAFETY: `BandHandler::give` made the pointer for this one call.
    let band = unsafe { *Box::from_raw(band.cast::<Band>()) };
    let result = guarded(|| {
        // Both are null when the environment (a Worker) ended.
        if env.is_null() || handler.is_null() {
            return Err(process_ends());
        }
        // SAFETY: the two are from Node.js, for this call.
        let (js, handler) = unsafe {
            (
                Env::from_raw(env),
                JsFunction::from_raw_unchecked(env, handler),
            )
        };
        let first_row = js.create_uint32(band.first_row as u32)?.into_unknown();
        let pixels = output_buffer(js, band.pixels)?.into_unknown();
        let arguments = unsafe { [first_row.raw(), pixels.raw()] };
        let (mut result, mut value) = (null_mut(), null_mut());
        // SAFETY: the values are from this environment. `call` of napi-rs gives another error for a value that is not a
        // native `Error`, for example the `AbortError` of a signal.
        let status = unsafe {
            let this = js.get_undefined()?.raw();
            let args = arguments.as_ptr();
            sys::napi_call_function(env, this, handler.raw(), 2, args, &mut result)
        };
        if status == sys::Status::napi_pending_exception {
            // Node.js ends the process for an exception that stays.
            check_status!(unsafe { sys::napi_get_and_clear_last_exception(env, &mut value) })?;
            let mut holder = js.create_object()?;
            // SAFETY: as above.
            holder.set_named_property("value", unsafe { Unknown::from_raw(env, value)? })?;
            *band.thrown.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(Thrown(js.create_reference(holder)?));
            return Err(Error::from_reason("the handler threw an error"));
        }
        check_status!(status)?;
        // SAFETY: as above.
        let result = unsafe { Unknown::from_raw(env, result)? };
        if result.is_promise()? {
            // Else its error ends the process before the caller sees the error below.
            let promise: Object = unsafe { result.cast() };
            let nothing = js.create_function_from_closure("nothing", |_| Ok(()))?;
            let catch: JsFunction = promise.get_named_property("catch")?;
            catch.call(Some(&promise), &[nothing.into_unknown()])?;
            return Err(Error::from_reason(
                "invalid argument: the handler gave a promise; it must not be async",
            ));
        }
        Ok(())
    });
    // Always an answer: the stitch waits for it.
    let _ = band.answer.send(result);
}

fn process_ends() -> Error {
    Error::from_reason("the process or the Worker ends")
}

thread_local! {
    /// The stitches with a handler on this JS thread. `None`: the listener for the end of the process is not there yet.
    static STITCHES: RefCell<Option<Vec<Weak<Answer>>>> = const { RefCell::new(None) };
}

/// `process.exit` waits for the libuv threads. A stitch that waits for its handler then waits for all time. Thus, the end
/// of the process answers in place of the handler. One listener is sufficient for all the stitches of a JS thread.
fn answer_at_exit(env: Env, answer: &Arc<Answer>) -> Result<()> {
    if STITCHES.with_borrow(Option::is_none) {
        let listener = env.create_function_from_closure("stopStitches", |_| {
            STITCHES.with_borrow(|stitches| {
                for answer in stitches.iter().flatten().filter_map(Weak::upgrade) {
                    let _ = answer.send(Err(process_ends()));
                }
            });
            Ok(())
        })?;
        let process: Object = env.get_global()?.get_named_property("process")?;
        // Before the other listeners: after an error in one of them, the next ones do not run.
        let add: JsFunction = process.get_named_property("prependListener")?;
        let event = env.create_string("exit")?.into_unknown();
        add.call(Some(&process), &[event, listener.into_unknown()])?;
    }
    STITCHES.with_borrow_mut(|stitches| {
        let stitches = stitches.get_or_insert_default();
        stitches.retain(|answer| answer.strong_count() > 0);
        stitches.push(Arc::downgrade(answer));
    });
    Ok(())
}

/// The JS handler of a photo in bands, for the thread of the stitch. `ThreadsafeFunction` of napi-rs ends the process
/// when the handler throws, and gives no answer when the environment ended.
struct BandHandler {
    function: sys::napi_threadsafe_function,
    answer: Arc<Answer>,
    answers: Receiver<Result<()>>,
    thrown: Arc<Mutex<Option<Thrown>>>,
}

// SAFETY: each thread can call the function.
unsafe impl Send for BandHandler {}

impl BandHandler {
    fn new(env: Env, handler: Unknown) -> Result<BandHandler> {
        if handler.get_type()? != ValueType::Function {
            return Err(Error::from_reason(
                "invalid argument: the handler must be a function",
            ));
        }
        let (answer, answers) = channel();
        let answer = Arc::new(answer);
        // First: after an error here, there is no function to free.
        answer_at_exit(env, &answer)?;
        let name = env.create_string("insta360_stitch_bands")?;
        let mut function = null_mut();
        // SAFETY: the values are from this environment.
        check_status!(unsafe {
            sys::napi_create_threadsafe_function(
                env.raw(),
                handler.raw(),
                null_mut(),
                name.raw(),
                0,
                1,
                null_mut(),
                None,
                null_mut(),
                Some(give_band),
                &mut function,
            )
        })?;
        Ok(BandHandler {
            function,
            answer,
            answers,
            thrown: Default::default(),
        })
    }

    /// Gives a band to the handler and waits for its result.
    fn give(&self, first_row: usize, pixels: &[u8]) -> Result<()> {
        let band = Box::into_raw(Box::new(Band {
            first_row,
            pixels: pixels.to_vec(),
            answer: Sender::clone(&self.answer),
            thrown: self.thrown.clone(),
        }));
        // SAFETY: an environment that ends waits for its tasks before it ends its functions, and `free` comes after the task.
        let status = unsafe {
            sys::napi_call_threadsafe_function(
                self.function,
                band.cast(),
                sys::ThreadsafeFunctionCallMode::nonblocking,
            )
        };
        if status != sys::Status::napi_ok {
            // SAFETY: the function did not take the band.
            drop(unsafe { Box::from_raw(band) });
            return Err(process_ends());
        }
        self.answers.recv().unwrap_or_else(|_| Err(process_ends()))
    }

    fn free(&mut self, env: Env) -> Result<()> {
        // SAFETY: the task is done, thus no thread uses the function.
        unsafe {
            sys::napi_release_threadsafe_function(
                self.function,
                sys::ThreadsafeFunctionReleaseMode::release,
            )
        };
        match self.thrown() {
            Some(mut thrown) => thrown.0.unref(env).map(drop),
            None => Ok(()),
        }
    }

    fn thrown(&self) -> Option<Thrown> {
        self.thrown.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// A promise that is rejected with what the handler threw. `None`: it threw nothing.
    fn rejected(&self, env: Env) -> Result<Option<Unknown>> {
        let Some(mut thrown) = self.thrown() else {
            return Ok(None);
        };
        let holder = env.get_reference_value::<Object>(&thrown.0);
        thrown.0.unref(env)?;
        let value: Unknown = holder?.get_named_property("value")?;
        let (mut deferred, mut promise) = (null_mut(), null_mut());
        // SAFETY: the values are from this environment.
        unsafe {
            check_status!(sys::napi_create_promise(
                env.raw(),
                &mut deferred,
                &mut promise
            ))?;
            check_status!(sys::napi_reject_deferred(env.raw(), deferred, value.raw()))?;
            Unknown::from_raw(env.raw(), promise).map(Some)
        }
    }
}

/// An error of the library or of the handler.
struct BandError(Error);

impl From<core::Error> for BandError {
    fn from(error: core::Error) -> Self {
        BandError(to_js(error))
    }
}

pub struct StitchPhotoBands {
    stitcher: Arc<core::Stitcher>,
    raw: Input,
    /// The width, the height and the number of channels.
    size: [f64; 3],
    rows_per_band: f64,
    handler: BandHandler,
}

impl Task for StitchPhotoBands {
    type Output = ();
    type JsValue = Unknown;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let whole = |n, what| whole_number(n, what).map_err(to_js);
            let [width, height, channels] = self.size;
            let source = core::Image {
                width: whole(width, "a number of pixels")?,
                height: whole(height, "a number of pixels")?,
                channels: whole(channels, "a number of channels")?,
                data: self.raw.bytes(),
            };
            let rows = whole(self.rows_per_band, "a number of rows")?;
            if rows == 0 {
                return Err(Error::from_reason(
                    "invalid argument: a band must have at least one row",
                ));
            }
            let give =
                |first_row, band: &[u8]| self.handler.give(first_row, band).map_err(BandError);
            let stitched = self.stitcher.photo_bands(&source, rows, give);
            stitched.map_err(|error| error.0)
        })
    }

    fn resolve(&mut self, env: Env, _output: Self::Output) -> Result<Self::JsValue> {
        Ok(env.get_undefined()?.into_unknown())
    }

    fn reject(&mut self, env: Env, error: Error) -> Result<Self::JsValue> {
        // napi-rs rejects only with an `Error`. The promise of the task takes the state of this one.
        self.handler.rejected(env)?.ok_or(error)
    }

    fn finally(&mut self, env: Env) -> Result<()> {
        self.handler.free(env).and(self.raw.free(env))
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
pub struct RecordingPart {
    /// The .insv or .lrv file. When each lens has its own file (X3, ONE X2, ONE X): the `_00_` file.
    pub path: String,
    /// The number of frames of the video stream, for example `nb_frames` of ffprobe. For two streams, the smaller number.
    /// Without it, the number comes from the header of the file.
    pub frame_count: Option<f64>,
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

/// The lens streams of a video of the camera, from the header of its file.
#[napi(object)]
pub struct LensStreams {
    /// The width of the picture of one lens in the file.
    pub size: u32,
    /// The height of the picture of one lens: less than `size` for a Bullet Time clip (see `Recording.bandOffset`).
    pub height: u32,
    /// One stream has the two lenses side by side, lens 0 on the left: a small copy, or a recording of the ONE X with 50
    /// frames/s. Else each lens has its own stream.
    pub side_by_side: bool,
    /// The frame rate as a fraction, for example 30000 and 1001. A slow-motion clip has that of the camera.
    #[napi(ts_type = "[number, number]")]
    pub rate: Vec<u32>,
    /// The frame rate as a number.
    pub fps: f64,
    /// The number of frames that the two lenses have.
    pub frame_count: u32,
    /// The values go from 0 to 255. Else they go from 16 to 235: change them before the stitch.
    pub full_range: bool,
    /// The samples have 10 bits, not 8.
    pub ten_bits: bool,
    /// The time (s) of the first picture. It is 0 for a file of the camera, but a program that cut the file can leave a
    /// time with only sound before it.
    pub start_s: f64,
    /// The lens pictures are those of a small copy (.lrv).
    pub small_copy: bool,
}

impl From<&core::LensStreams> for LensStreams {
    fn from(streams: &core::LensStreams) -> Self {
        LensStreams {
            size: streams.size as u32,
            height: streams.height as u32,
            side_by_side: streams.side_by_side,
            rate: streams.rate.to_vec(),
            fps: streams.fps(),
            frame_count: streams.frame_count as u32,
            full_range: streams.full_range,
            ten_bits: streams.ten_bits,
            start_s: streams.start_s,
            small_copy: streams.is_small_copy(),
        }
    }
}

/// The options of `Recording.decoderArgs`.
#[napi(object)]
#[derive(Default)]
pub struct DecoderArgs {
    /// ffmpeg makes the lens pictures smaller: the same value as in `VideoStitcherOptions`.
    pub scaled_lens_size: Option<f64>,
    /// The frames have 10 bits, not 8.
    pub ten_bits: Option<bool>,
    /// The value of `-hwaccel`.
    pub hwaccel: Option<String>,
    /// The threads for each lens stream. Without it, ffmpeg decides.
    pub threads: Option<f64>,
    /// More input options.
    pub args: Option<Vec<String>>,
}

/// One run of ffmpeg, which writes frames for the stitcher to its standard output.
#[napi(object)]
pub struct DecoderRun {
    pub args: Vec<String>,
    /// The number of frames that it gives. A damaged file can give fewer.
    pub frame_count: u32,
}

/// The options of `Recording.encoderArgs`.
#[napi(object)]
#[derive(Default)]
pub struct EncoderArgs {
    /// The first frame, from the start of the range (the default is 0).
    pub first: Option<f64>,
    /// The number of frames. The default is all the frames from `first`.
    pub count: Option<f64>,
    /// The frames have 10 bits, not 8.
    pub ten_bits: Option<bool>,
    /// The options of the video codec, for example `['-c:v', 'libx264', '-crf', '20']`. More output options are possible
    /// here, for example `-an` for a video without sound. If there are none, the codec is libx264, or libx265 for 10 bits.
    /// Else give the codec also: without it, ffmpeg selects one. HEVC gets `-tag:v hvc1` before them.
    pub video: Option<Vec<String>>,
    /// The path of a file with the text of `Recording.soundList`, for a recording of more than one file.
    pub sound_list: Option<String>,
}

/// The arguments of ffmpeg as JS strings.
fn js_strings(args: Vec<OsString>) -> Result<Vec<String>> {
    args.into_iter().map(js_string).collect()
}

fn js_string(text: OsString) -> Result<String> {
    text.into_string().map_err(|text| {
        let text = text.to_string_lossy();
        Error::from_reason(format!("invalid argument: {text} is not Unicode"))
    })
}

/// The camera data of a video recording of one or more files: the frames that Insta360 Studio keeps, and the rotation
/// of each one. Output frame n is at the time n / fps. A frame that the camera did not write repeats the frame before
/// it, as the filter `fps` of ffmpeg does.
#[napi(custom_finalize)]
pub struct Recording {
    recording: Arc<core::Recording>,
    parts: Arc<[RecordingPart]>,
    /// The memory of the rotations, for the garbage collector.
    bytes: i64,
    /// The frame rate of the output.
    #[napi(readonly)]
    pub fps: f64,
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
    /// What is not as usual with this recording, for the user.
    #[napi(readonly)]
    pub notes: Vec<String>,
}

impl ObjectFinalize for Recording {
    fn finalize(self, mut env: Env) -> Result<()> {
        env.adjust_external_memory(-self.bytes).map(drop)
    }
}

/// The paths of the files, each with that of its second lens.
fn paths(parts: &[RecordingPart]) -> Vec<(&Path, Option<&Path>)> {
    parts
        .iter()
        .map(|part| {
            let second_lens = part.second_lens.as_ref().map(Path::new);
            (Path::new(&part.path), second_lens)
        })
        .collect()
}

#[napi]
impl Recording {
    /// Reads the frame times and the motion data of the files, on the libuv thread pool. A group of `groupFiles` can be the
    /// `parts`. `fps` is the frame rate of the video streams. Without it, the frame rate comes from the header of the first
    /// file.
    #[napi(ts_return_type = "Promise<Recording>")]
    pub fn open(
        parts: Vec<RecordingPart>,
        fps: Option<f64>,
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
        let cut = self.recording.bullet_time_cut;
        cut.map(|(first, last)| vec![first as u32, last as u32])
    }

    /// The lens streams of the first file. The other files have the same picture size and frame rate. Null if the header
    /// of the file does not have them.
    #[napi(getter)]
    pub fn streams(&self) -> Option<LensStreams> {
        self.recording.streams.as_ref().map(LensStreams::from)
    }

    /// The highlight marks of the user in all the files, in ms of the output from the start of the recording (output frame n
    /// is at n / fps, also when the range starts later). `Insta360File.highlightsMs` gives the time of the recording instead:
    /// a TimeShift or a timelapse is much shorter in the output.
    #[napi(getter)]
    pub fn highlights_ms(&self) -> Vec<f64> {
        self.recording.highlights_ms()
    }

    /// The GPS track of all the files, see `Insta360File.gpsTrack`.
    #[napi]
    pub fn gps_track(&self, smooth: Option<bool>) -> Vec<GpsPoint> {
        gps_points(self.recording.gps_track(smooth.unwrap_or(true)))
    }

    /// The GPS track of all the files as the text of a GPX file, see `Insta360File.gpx`.
    #[napi]
    pub fn gpx(&self, smooth: Option<bool>) -> Result<Option<String>> {
        self.recording.gpx(smooth.unwrap_or(true)).map_err(to_js)
    }

    /// `count` frames from frame `first` of the range. Without them, the full range.
    fn frames(&self, first: Option<f64>, count: Option<f64>) -> Result<Range<usize>> {
        let first = first.map_or(Ok(0), frame_number).map_err(to_js)?;
        let count = match count {
            Some(count) => whole_number(count, "a number of frames").map_err(to_js)?,
            None => self.recording.rotations.len().saturating_sub(first),
        };
        Ok(first..first.saturating_add(count))
    }

    /// The arguments of ffmpeg (5.1 or later) that give `count` frames from frame `first` of the range to the stitcher.
    /// Without `first` and `count`, they give the full range. A recording of more than one file needs one run after the
    /// other. For a `first` that is not 0, call `await video.seek(first)` before the first `push`: else each frame gets the
    /// rotation of another frame. The library does not start ffmpeg.
    #[napi]
    pub fn decoder_args(
        &self,
        first: Option<f64>,
        count: Option<f64>,
        options: Option<DecoderArgs>,
    ) -> Result<Vec<DecoderRun>> {
        guarded(|| {
            let given = options.unwrap_or_default();
            let size = |size| whole_number(size, "a size in pixels");
            let threads = |threads| {
                let whole = whole_number(threads, "a number of threads")?;
                u16::try_from(whole).map_err(|_| {
                    core::Error::InvalidArgument(format!("{whole} threads are not possible"))
                })
            };
            let options = core::ffmpeg::DecoderArgs {
                scaled_lens_size: given
                    .scaled_lens_size
                    .map(size)
                    .transpose()
                    .map_err(to_js)?,
                ten_bits: given.ten_bits.unwrap_or(false),
                hwaccel: given.hwaccel,
                threads: given.threads.map(threads).transpose().map_err(to_js)?,
                args: given.args.unwrap_or_default(),
            };
            let frames = self.frames(first, count)?;
            let runs = self
                .recording
                .decoder_args(&paths(&self.parts), frames, &options)
                .map_err(to_js)?;
            runs.into_iter()
                .map(|run| {
                    Ok(DecoderRun {
                        args: js_strings(run.args)?,
                        frame_count: run.frame_count as u32,
                    })
                })
                .collect()
        })
    }

    /// The arguments of ffmpeg (5.1 or later) that make the MP4 file `output` from the stitched frames of the range on its
    /// standard input. `width` is the width of the stitched frames. The video gets the sound, the date and the colour tags
    /// of the recording. For frames with 10 bits, give `tenBits`: else the video is noise, with no error. For the 360
    /// degree metadata, call `addSphericalMetadata` after it.
    #[napi]
    pub fn encoder_args(
        &self,
        output: String,
        width: f64,
        options: Option<EncoderArgs>,
    ) -> Result<Vec<String>> {
        guarded(|| {
            let given = options.unwrap_or_default();
            let options = core::ffmpeg::EncoderArgs {
                width: whole_number(width, "a width in pixels").map_err(to_js)?,
                ten_bits: given.ten_bits.unwrap_or(false),
                video: given.video.unwrap_or_default(),
                sound_list: given.sound_list.as_ref().map(Path::new),
                output: Path::new(&output),
            };
            let frames = self.frames(given.first, given.count)?;
            self.recording
                .encoder_args(&paths(&self.parts), frames, &options)
                .map_err(to_js)
                .and_then(js_strings)
        })
    }

    /// The text of the file for `soundList` of `encoderArgs`: it joins the sound of the files. It has the full paths of
    /// the files. It reads the header of each file on the libuv thread pool.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn sound_list(&self) -> AsyncTask<ReadSoundList> {
        AsyncTask::new(ReadSoundList {
            recording: self.recording.clone(),
            parts: self.parts.clone(),
        })
    }

    /// The row at which a lens stream of `lensWidth` x `lensHeight` goes in a square of `lensWidth` x `lensWidth`, or
    /// null for a square stream. Bullet Time has streams with half the height: pad each one with the filter `pad` of
    /// ffmpeg before the stitch.
    #[napi]
    pub fn band_offset(&self, lens_width: u32, lens_height: u32) -> Result<Option<u32>> {
        let trailer = &self.recording.stitcher.trailer;
        core::band_offset(trailer, lens_width as usize, lens_height as usize)
            .map(|row| row.map(|row| row as u32))
            .map_err(to_js)
    }

    /// Makes a live view of the frames of the range, for a player. `lensSize` is the size of the lens streams in the file.
    /// `smallCopy`: the file is a small copy of the camera (.lrv).
    #[napi]
    pub fn live_view(
        &self,
        env: Env,
        lens_size: u32,
        small_copy: Option<bool>,
    ) -> Result<LiveView> {
        guarded(|| {
            let small_copy = small_copy.unwrap_or(false);
            let rotations = self.recording.rotations.clone();
            let stitcher = &self.recording.stitcher;
            let view = core::LiveView::video(stitcher, rotations, lens_size as usize, small_copy);
            LiveView::of(env, view.map_err(to_js)?)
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
            recording: self.recording.clone(),
            lens_size,
            options: options.unwrap_or_default(),
        })
    }
}

pub struct OpenRecording {
    parts: Vec<RecordingPart>,
    fps: Option<f64>,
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
                let count = |count| whole_number(count, "a number of frames");
                let frame_count = part.frame_count.map(count).transpose()?;
                core::RecordingPart::open(&part.path, second_lens, frame_count)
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
                fps: recording.fps,
                frame_count: count(recording.frame_count),
                part_frames: recording.part_frames.iter().copied().map(count).collect(),
                file_times: recording.file_times,
                first: count(recording.first),
                count: count(recording.rotations.len()),
                to_end: recording.to_end,
                notes: recording.notes.clone(),
                bytes: recording.rotations.iter().map(bytes).sum::<usize>() as i64,
                recording: Arc::new(recording),
                parts: std::mem::take(&mut self.parts).into(),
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

pub struct ReadSoundList {
    recording: Arc<core::Recording>,
    parts: Arc<[RecordingPart]>,
}

impl Task for ReadSoundList {
    type Output = String;
    type JsValue = String;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            self.recording
                .sound_list(&paths(&self.parts))
                .map_err(to_js)
        })
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

pub struct CreateVideoStitcher {
    recording: Arc<core::Recording>,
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
                .recording
                .stitcher
                .frame_stitcher_with(self.lens_size as usize, &frames)
                .map_err(to_js)?;
            let rotations = self.recording.rotations.clone();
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
#[napi(custom_finalize)]
pub struct LiveView(core::LiveView);

impl LiveView {
    /// The memory of the lens masks (measured), for the garbage collector. The rotations are those of the recording.
    const BYTES: i64 = 5 << 20;

    fn of(mut env: Env, view: core::LiveView) -> Result<LiveView> {
        env.adjust_external_memory(Self::BYTES)?;
        Ok(LiveView(view))
    }
}

impl ObjectFinalize for LiveView {
    fn finalize(self, mut env: Env) -> Result<()> {
        env.adjust_external_memory(-Self::BYTES).map(drop)
    }
}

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
    whole_number(n, "the number of a frame")
}

/// A whole number from JS. A conversion to `u32` makes 0 of NaN and of 2^32, and cuts a fraction.
fn whole_number(n: f64, what: &str) -> core::Result<usize> {
    if n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&n) {
        Ok(n as usize)
    } else {
        let reason = format!("{n} is not {what}");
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
    /// little different, because the seam flow does not use the frames near it and the colour fusion does not use the
    /// frames before it. To follow a drag, switch `seamFlow` off: it needs most of the time.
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

pub struct AddPhotoMetadata {
    jpeg: Input,
    source: String,
}

impl Task for AddPhotoMetadata {
    type Output = Vec<u8>;
    type JsValue = JsBuffer;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let source = core::open_file(&self.source).map_err(to_js)?;
            core::add_photo_metadata(self.jpeg.bytes(), BufReader::new(source)).map_err(to_js)
        })
    }

    fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
        output_buffer(env, output)
    }

    fn finally(&mut self, env: Env) -> Result<()> {
        self.jpeg.free(env)
    }
}

/// Adds the metadata to the JPEG file `jpeg` of a stitched photo, without a new encode: the packet that makes other
/// programs show it in 360 degrees, and the EXIF data (the time and the GPS position) of the photo of the camera at
/// `sourcePath`. It replaces an XMP packet and EXIF data that the file has. The photo must be two times as wide as high.
/// Do not change or transfer `jpeg` until the promise is done.
#[napi(ts_return_type = "Promise<Buffer>")]
pub fn add_photo_metadata(
    env: Env,
    jpeg: JsBuffer,
    source_path: String,
) -> Result<AsyncTask<AddPhotoMetadata>> {
    Ok(AsyncTask::new(AddPhotoMetadata {
        jpeg: Input::new(env, jpeg)?,
        source: source_path,
    }))
}

/// A file of a recording or a shot, from `groupFiles`.
#[napi(object)]
pub struct CameraFile {
    /// The file with the camera data. Open this one.
    pub path: String,
    /// The file with lens 1, when each lens has its own file (X3, ONE X2, ONE X).
    pub second_lens: Option<String>,
    /// The small copy that the camera writes next to a video.
    pub small_copy: Option<String>,
}

/// Groups the files of camera folders by their names, without a look into the files. Each group is one recording or one
/// shot. A long video has more than one file, in the order of the recording. The photos of an HDR bracket or a burst have
/// one group too: `Insta360File.recordingMode` tells which it is. Files with another extension than .insv, .insp and
/// .lrv are not in the result. A file that does not belong to another one is a group of one file, also a file with a name
/// that is not from the camera. The groups are in the order of their names.
#[napi]
pub fn group_files(paths: Vec<String>) -> Result<Vec<Vec<CameraFile>>> {
    guarded(|| {
        let file = |file: core::CameraFile| {
            let other = |path: Option<std::path::PathBuf>| path.map(|p| js_string(p.into()));
            Ok(CameraFile {
                path: js_string(file.path.into())?,
                second_lens: other(file.second_lens).transpose()?,
                small_copy: other(file.small_copy).transpose()?,
            })
        };
        let groups = core::group_files(&paths).into_iter();
        groups
            .map(|group| group.into_iter().map(file).collect())
            .collect()
    })
}

/// The directions of a view for `LiveView.points`: a mesh of `columns` x `rows` corners over the screen, row by row from
/// the top left corner. The corners at the edges are on the edges of the screen. All angles are in degrees.
///
/// `yaw` turns the view to the right and `pitch` turns it up. With 0 and 0, it looks to the centre of the stitched picture.
/// `fov` is the field of view of the longer side of the screen (more than 0 and less than 180), and `aspect` is its width
/// divided by its height.
#[napi]
pub fn view_directions(
    yaw: f64,
    pitch: f64,
    fov: f64,
    aspect: f64,
    columns: f64,
    rows: f64,
) -> Result<Float32Array> {
    guarded(|| {
        let corners = |n| whole_number(n, "a number of corners").map_err(to_js);
        let (columns, rows) = (corners(columns)?, corners(rows)?);
        core::view_directions(yaw, pitch, fov, aspect, columns, rows)
            .map(Float32Array::new)
            .map_err(to_js)
    })
}

pub struct ReadLensStreams {
    path: String,
    second_lens: Option<String>,
}

impl Task for ReadLensStreams {
    type Output = LensStreams;
    type JsValue = LensStreams;

    fn compute(&mut self) -> Result<Self::Output> {
        guarded(|| {
            let open = |path: &String| core::open_file(path).map(BufReader::new).map_err(to_js);
            let mut file = open(&self.path)?;
            let mut second_lens = self.second_lens.as_ref().map(open).transpose()?;
            core::lens_streams(&mut file, second_lens.as_mut())
                .map(|streams| LensStreams::from(&streams))
                .map_err(to_js)
        })
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

/// Reads the size, the frame rate and the number of frames of the lens streams from the header of the video file `path`.
/// `secondLens`: the file with lens 1, when each lens has its own file.
#[napi(ts_return_type = "Promise<LensStreams>")]
pub fn lens_streams(path: String, second_lens: Option<String>) -> AsyncTask<ReadLensStreams> {
    AsyncTask::new(ReadLensStreams { path, second_lens })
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
