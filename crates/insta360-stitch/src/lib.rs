//! This crate stitches Insta360 dual-fisheye photos (`.insp`) and videos (`.insv`) into equirectangular panoramas.
//! It uses the calibration and motion data in the trailer of each file.
//!
//! The crate does not decode or encode images, and it does not run ffmpeg.
//! It reads the trailer from a seekable source and stitches decoded pixels.
//! For videos, [`FrameStitcher`] stitches decoded frames with a stabilization rotation for each frame
//! ([`frame_orientations`]), [`VideoStitcher`] stitches a sequence of frames, and [`video_maps`] makes remap planes for
//! an ffmpeg-only pipeline.
//!
//! ```no_run
//! use insta360_stitch::{read_trailer, orientation, LensModel, stitch_photo, Image};
//!
//! let mut file = std::fs::File::open("IMG_20260101_100000_00_002.insp")?;
//! let trailer = read_trailer(&mut file)?;
//! let (width, height, pixels) = (11904, 5952, vec![0u8; 11904 * 5952 * 3]); // The decoded JPEG
//! let model = LensModel::new(&trailer, height, orientation(&trailer)?)?;
//! let stitched = stitch_photo(&Image { width, height, channels: 3, data: &pixels }, &model)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod align;
mod blend;
mod bullet_time;
mod clock;
mod defringe;
mod denoise;
mod dis;
mod error;
pub mod ffmpeg;
mod files;
mod fusion;
mod gps;
#[cfg(feature = "gpu")]
mod gpu;
mod hdr;
mod jpeg;
mod lens;
pub mod math;
mod metadata;
mod mp4;
mod orientation;
#[cfg(feature = "gpu")]
mod photo_gpu;
mod preview;
mod recording;
mod samples;
#[cfg(feature = "seam-model")]
mod seam_model;
mod seamflow;
mod sps;
mod stitch;
mod trailer;
mod varref;
mod video;
#[cfg(feature = "wind-filter")]
pub mod wind_filter;

pub use clock::{camera_utc_offset_minutes, wall_clock_seconds};
pub use defringe::Defringer;
pub use denoise::{
    DenoiseSettings, Denoiser, KNEE as DENOISE_KNEE, LIMIT as DENOISE_LIMIT,
    RADIUS as DENOISE_RADIUS,
};
#[doc(hidden)]
pub use error::open_file;
pub use error::{Error, Result};
pub use files::{
    first_lens_of, group_files, next_part_of, second_lens_of, small_copies_of, CameraFile,
};
pub use fusion::FusionHistory;
pub use gps::{gps_track, gpx};
pub use hdr::{merge_bracket, merge_bracket_owned, Merged};
pub use jpeg::{add_photo_metadata, exif_segment, panorama_xmp};
pub use lens::{band_offset, blend_weight, Lens, LensModel, Mei, RaySample, RowMaps};
pub use metadata::{HdrMode, HdrProcessType, MctfProcessType, OffsetState, SubMediaType};
pub use mp4::{
    check_different_files, lens_streams, video_key_samples, video_sample_times,
    write_spherical_mp4, write_spherical_mp4_file, LensStreams,
};
pub use orientation::{
    box_gravity_quats, butter2_lowpass, filtfilt2, frame_orientations, orientation,
    rolling_rotations, Biquad, GravityQuats, Stabilization,
};
#[cfg(feature = "gpu")]
pub use photo_gpu::{GpuPhoto, GpuStitcher};
pub use preview::preview_rgb;
pub use recording::{frame_range, Recording, RecordingOptions, RecordingPart};
#[cfg(feature = "seam-model")]
pub use seam_model::SeamModel;
pub use stitch::{
    check_photo_layout, stitch_photo, stitch_photo_band, stitch_photo_band_with, video_maps, Image,
    PhotoSeam, VideoMaps, FFMPEG_FILTER, MAX_VIDEO_WIDTH,
};
pub use trailer::{
    frame_times_us, lens_frame_times_us, parse_trailer, read_imu, read_imu_of_parts, read_preview,
    read_trailer, trailer_length, uses_exposure_table, uses_recorded_frame_times, Attitude,
    Exposure, GpsFix, Imu, Preview, Trailer, TAIL_LENGTH,
};
#[cfg(feature = "gpu")]
pub use video::GpuVideo;
pub use video::{
    view_directions, FrameFlow, FrameFusion, FrameOptions, FrameRotation, FrameStitcher, LiveView,
    VideoStitcher, VideoStitcherOptions,
};
#[cfg(feature = "seam-dump")]
#[doc(hidden)]
pub use video::{SeamDump, SeamDumpMasks};

/// The use of the GPU, as the "Image Processing Acceleration" setting of Insta360 Studio. `Auto` (the default) uses
/// the GPU when there is one, and the processor when there is no GPU or the GPU cannot do the work. `Off` always uses
/// the processor. The environment variable `INSTA360_STITCH_NO_GPU` also gives the processor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuMode {
    #[default]
    Auto,
    Off,
}

impl std::str::FromStr for GpuMode {
    type Err = Error;

    /// `auto` or `off`.
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(GpuMode::Auto),
            "off" => Ok(GpuMode::Off),
            other => error::invalid(format!("gpu must be \"auto\" or \"off\", not {other:?}")),
        }
    }
}

/// The reason for the processor when the GPU is off.
const GPU_OFF: &str = "the GPU is off (gpu option)";

/// The row rotations of a frame for the rolling shutter correction: the first, the last and three rows between.
/// The rotation changes by less than a degree in one frame, thus 5 rotations are sufficient.
const ROLLING_SAMPLES: usize = 5;

/// A trailer and its level rotation. The constructor calculates the rotation one time.
/// Use one `Stitcher` for all the stitch operations on one file.
pub struct Stitcher {
    pub trailer: Trailer,
    level: std::result::Result<math::Mat3, String>,
    unsupported: Option<String>,
    /// The lens model and the seam of the last photo, for the next band of the same photo.
    photo: std::sync::Mutex<Option<(PhotoKey, PhotoPlan)>>,
    /// For the last full photo: the name of the GPU that stitched it, or why the processor stitched it.
    photo_gpu: std::sync::Mutex<Option<std::result::Result<String, String>>>,
    gpu: GpuMode,
}

type PhotoPlan = std::sync::Arc<(LensModel, PhotoSeam)>;

/// The size, the channels and a fingerprint of the pixels of a photo.
/// shortcut: the fingerprint reads 65536 bytes spread over the photo; two photos that differ only in other bytes
/// share a seam. Upgrade: let the caller keep the seam (`stitch_photo_band_with`).
#[derive(PartialEq, Eq, Clone, Copy)]
struct PhotoKey(usize, usize, usize, u64);

impl PhotoKey {
    fn of(source: &Image) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let step = (source.data.len() / 65536).max(1);
        for b in source.data.iter().step_by(step) {
            b.hash(&mut hasher);
        }
        PhotoKey(
            source.width,
            source.height,
            source.channels,
            hasher.finish(),
        )
    }
}

/// Keeps the library that contains this function in memory until the process ends. For the bindings: the JVM releases a
/// library with its class loader (a hot reload in a server), and Node.js releases it when the last Worker that loaded
/// it ends. But the worker threads of the stitch run until the process ends: Windows then removes the code that they
/// run, and the process crashes.
#[cfg(windows)]
#[doc(hidden)]
pub fn keep_library_loaded() {
    use std::ffi::c_void;
    const PIN: u32 = 1;
    const FROM_ADDRESS: u32 = 4;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
    }
    let address = keep_library_loaded as *const c_void;
    let mut module = std::ptr::null_mut();
    // SAFETY: the address is in this library, and `module` is a valid output.
    unsafe { GetModuleHandleExW(PIN | FROM_ADDRESS, address, &mut module) };
}

/// The reason of an error without the "unsupported: " prefix.
fn reason(error: Error) -> String {
    match error {
        Error::Unsupported(reason) => reason,
        other => other.to_string(),
    }
}

/// A full photo: its lens model, its seam, and the photo on the GPU of the process when the GPU stitches it.
struct FullPhoto {
    model: LensModel,
    seam: PhotoSeam,
    /// The name of the GPU and the photo on it, or the reason why the processor stitches the photo.
    gpu: std::result::Result<OnGpu, String>,
}

#[cfg(feature = "gpu")]
type OnGpu = (&'static str, GpuPhoto<'static>);
#[cfg(not(feature = "gpu"))]
type OnGpu = std::convert::Infallible;

impl FullPhoto {
    fn new(source: &Image, model: LensModel, mode: GpuMode) -> Result<Self> {
        let seam = PhotoSeam::new(source, &model)?;
        let gpu = match mode {
            GpuMode::Auto => on_gpu(source, &model, &seam),
            GpuMode::Off => Err(GPU_OFF.to_string()),
        };
        Ok(FullPhoto { model, seam, gpu })
    }

    /// Stitches the rows from `first_row` into `out`. After an error of the GPU, the processor stitches the rest.
    fn band(&mut self, source: &Image, first_row: usize, out: &mut [u8]) -> Result<()> {
        #[cfg(feature = "gpu")]
        if let Ok((_, photo)) = &mut self.gpu {
            match photo.stitch_band(first_row, out) {
                Ok(()) => return Ok(()),
                Err(error) => self.gpu = Err(reason(error)),
            }
        }
        stitch_photo_band_with(source, &self.model, &self.seam, first_row, out)
    }

    /// The name of the GPU, or the reason why the processor stitched (a part of) the photo.
    fn device(&self) -> std::result::Result<String, String> {
        match &self.gpu {
            #[cfg(feature = "gpu")]
            Ok((name, _)) => Ok(name.to_string()),
            #[cfg(not(feature = "gpu"))]
            Ok(never) => match *never {},
            Err(reason) => Err(reason.clone()),
        }
    }
}

/// Puts the photo on the GPU of the process, or gives the reason why the GPU does not stitch it.
#[cfg(feature = "gpu")]
fn on_gpu(
    source: &Image,
    model: &LensModel,
    seam: &PhotoSeam,
) -> std::result::Result<OnGpu, String> {
    // The setup of the GPU takes up to half a second: the process does it at the first photo, and again only after
    // a start that failed or when the device is lost (a lost device stays lost, thus a long-running server would else
    // stay on the processor).
    // shortcut: each lost device stays in memory (leaked for the 'static photos), one per GPU reset.
    static GPU: std::sync::Mutex<Option<std::result::Result<&'static GpuStitcher, String>>> =
        std::sync::Mutex::new(None);
    let gpu = usable_gpu(
        &mut GPU.lock().unwrap_or_else(|e| e.into_inner()),
        |gpu| gpu.is_lost(),
        || GpuStitcher::start().map(|gpu| &*Box::leak(Box::new(gpu))),
    )?;
    let photo = gpu.upload(source, model, seam).map_err(reason)?;
    Ok((gpu.name(), photo))
}

/// The GPU in `slot`, or a new one from `start` for an empty slot or a lost GPU. The slot keeps "there is no GPU" of the
/// first start. It does not keep a start that failed (for example, the GPU memory was full), and a lost GPU stays in it
/// until a start is good (a driver that restarts can refuse the first photos): the next photo then tries again.
/// shortcut: a GPU that always fails costs its setup (up to half a second) for each photo; add a limit if there is one.
#[cfg(feature = "gpu")]
fn usable_gpu<G: Copy>(
    slot: &mut Option<std::result::Result<G, String>>,
    lost: impl Fn(G) -> bool,
    start: impl FnOnce() -> std::result::Result<G, gpu::Fail>,
) -> std::result::Result<G, String> {
    match slot {
        Some(Ok(gpu)) if lost(*gpu) => {}
        Some(kept) => return kept.clone(),
        None => {}
    }
    match start() {
        Ok(gpu) => slot.insert(Ok(gpu)).clone(),
        Err(gpu::Fail::Unavailable(reason)) if slot.is_none() => slot.insert(Err(reason)).clone(),
        Err(fail) => Err(fail.to_string()),
    }
}

#[cfg(not(feature = "gpu"))]
fn on_gpu(_: &Image, _: &LensModel, _: &PhotoSeam) -> std::result::Result<OnGpu, String> {
    Err("the library is built without the feature gpu".to_string())
}

/// Runs `work`, which uses rayon, while the caller holds a lock. A rayon worker that waits for rayon work takes other
/// jobs of its pool, and such a job can wait for the same lock: a hang. Thus `work` gets its own pool, and a plain
/// thread waits for that pool (a worker that calls `install` of a different pool also takes other jobs).
#[cfg(feature = "parallel")]
fn on_own_threads<T: Send>(work: impl FnOnce() -> T + Send) -> Result<T> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(rayon::current_num_threads())
        .build()
        .map_err(std::io::Error::other)?;
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().spawn_scoped(scope, || pool.install(work))?;
        Ok(thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

#[cfg(not(feature = "parallel"))]
fn on_own_threads<T>(work: impl FnOnce() -> T) -> Result<T> {
    Ok(work())
}

/// A place for one photo in rayon. A rayon thread that waits for a part of its photo takes other work of the pool. That
/// work can be the start of a different photo, on the same stack: some hundred photos at one time overflow it. The
/// pool cannot do more photos at one time than it has threads, thus the limit does not make the work slower.
struct PhotoSlot(#[cfg(feature = "parallel")] bool);

/// The number of places that are in use.
#[cfg(feature = "parallel")]
static PHOTO_SLOTS: (std::sync::Mutex<usize>, std::sync::Condvar) =
    (std::sync::Mutex::new(0), std::sync::Condvar::new());

impl PhotoSlot {
    /// 150 photos on one stack were good in our test, and 200 were not.
    #[cfg(feature = "parallel")]
    fn limit() -> usize {
        rayon::current_num_threads().clamp(1, 32)
    }

    #[cfg(feature = "parallel")]
    fn take() -> PhotoSlot {
        // A rayon thread does not wait: the photos that have the places can need this thread.
        if rayon::current_thread_index().is_some() {
            return PhotoSlot(false);
        }
        let mut used = PHOTO_SLOTS.0.lock().unwrap_or_else(|e| e.into_inner());
        while *used >= Self::limit() {
            used = PHOTO_SLOTS.1.wait(used).unwrap_or_else(|e| e.into_inner());
        }
        *used += 1;
        PhotoSlot(true)
    }

    #[cfg(not(feature = "parallel"))]
    fn take() -> PhotoSlot {
        PhotoSlot()
    }
}

#[cfg(feature = "parallel")]
impl Drop for PhotoSlot {
    fn drop(&mut self) {
        if self.0 {
            *PHOTO_SLOTS.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
            PHOTO_SLOTS.1.notify_one();
        }
    }
}

/// The number of bytes of the stitched photo, or of the band `(first_row, rows)`. It checks the arguments.
pub fn photo_len(source: &Image, band: Option<(usize, usize)>) -> Result<usize> {
    stitch::check_source(source)?;
    let (first_row, rows) = band.unwrap_or((0, source.height));
    if first_row
        .checked_add(rows)
        .is_none_or(|end| end > source.height)
    {
        return Err(Error::InvalidArgument(format!(
            "rows {first_row}..{first_row}+{rows} are outside the photo"
        )));
    }
    // check_source made sure that width * height * channels does not overflow, and rows <= height.
    Ok(rows * source.width * source.channels)
}

impl Stitcher {
    pub fn new(trailer: Trailer) -> Self {
        let level = orientation(&trailer).map_err(reason);
        let lens = LensModel::check(&trailer).err().map(reason);
        Self::with_level(trailer, level, lens)
    }

    /// Takes the level rotation (which way is down) from the IMU data of `reference`, the trailer of a different
    /// photo, and not from the own IMU data. For an HDR bracket, Insta360 Studio stitched all exposures with the level
    /// of the first photo in our test, thus the exposures line up. The calibration and the lens guard stay the own.
    pub fn with_level_of(self, reference: &Trailer) -> Self {
        let level = orientation(reference).map_err(reason);
        let lens = LensModel::check(&self.trailer).err().map(reason);
        let gpu = self.gpu;
        Self::with_level(self.trailer, level, lens).with_gpu(gpu)
    }

    /// The level reason comes before the lens reason `lens`.
    fn with_level(
        trailer: Trailer,
        level: std::result::Result<math::Mat3, String>,
        lens: Option<String>,
    ) -> Self {
        let unsupported = level.as_ref().err().cloned().or(lens);
        Stitcher {
            trailer,
            level,
            unsupported,
            photo: std::sync::Mutex::new(None),
            photo_gpu: std::sync::Mutex::new(None),
            gpu: GpuMode::Auto,
        }
    }

    /// Sets the use of the GPU for the full photos (see [`GpuMode`]). The default is [`GpuMode::Auto`].
    pub fn with_gpu(mut self, gpu: GpuMode) -> Self {
        self.gpu = gpu;
        self
    }

    /// The reason why the library cannot stitch the file, or `None`.
    /// The calibration, the lens guard and the IMU data must be supported.
    pub fn unsupported_reason(&self) -> Option<&str> {
        self.unsupported.as_deref()
    }

    /// Makes the lens model for a lens crop or lens stream of `lens_size` pixels.
    pub fn model(&self, lens_size: usize) -> Result<LensModel> {
        match &self.level {
            Ok(level) => LensModel::new(&self.trailer, lens_size, *level),
            Err(why) => Err(Error::Unsupported(why.clone())),
        }
    }

    /// Stitches the full photo, or only the band `(first_row, rows)`, into a new buffer.
    /// It checks all the arguments before the allocation.
    pub fn photo(&self, source: &Image, band: Option<(usize, usize)>) -> Result<Vec<u8>> {
        let mut out = vec![0; photo_len(source, band)?];
        self.photo_into(source, band.map_or(0, |b| b.0), &mut out)?;
        Ok(out)
    }

    /// As [`Stitcher::photo`], into `out`: the rows from `first_row`, as many as `out` holds (full rows). A caller
    /// that owns the output buffer (a Python `bytes`, a bitmap) then needs no second copy.
    pub fn photo_into(&self, source: &Image, first_row: usize, out: &mut [u8]) -> Result<()> {
        stitch::check_band(source, first_row, out)?;
        let _slot = PhotoSlot::take();
        // A full photo has no next band: it does not need the cache, and the fingerprint of the cache cannot then
        // give it the seam of a different photo.
        if out.len() == source.data.len() {
            let mut photo = FullPhoto::new(source, self.model(source.height)?, self.gpu)?;
            photo.band(source, 0, out)?;
            self.set_photo_gpu(photo.device());
            return Ok(());
        }
        let key = PhotoKey::of(source);
        // The lock stays while the seam is calculated: parallel band calls of one photo then calculate it one
        // time. The `Stitcher` is for one file, thus only calls for that file wait.
        let plan = {
            let mut cache = self.photo.lock().unwrap_or_else(|e| e.into_inner());
            match cache.as_ref().filter(|(k, _)| *k == key) {
                Some((_, plan)) => plan.clone(),
                None => {
                    let model = self.model(source.height)?;
                    let seam = on_own_threads(|| PhotoSeam::new(source, &model))??;
                    let plan = std::sync::Arc::new((model, seam));
                    *cache = Some((key, plan.clone()));
                    plan
                }
            }
        };
        stitch_photo_band_with(source, &plan.0, &plan.1, first_row, out)
    }

    /// Stitches the full photo in bands of `band_rows` rows (at least 1) and gives each band to
    /// `each(first_row, band)`. A caller that copies the bands into its own output (a Java array) then holds one band
    /// and not a second copy of the photo. The GPU stitches the photo as in [`Stitcher::photo_into`].
    pub fn photo_bands<E: From<Error>>(
        &self,
        source: &Image,
        band_rows: usize,
        mut each: impl FnMut(usize, &[u8]) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        stitch::check_source(source)?;
        // `each` can start a stitch, thus it runs without a place.
        let mut photo = {
            let _slot = PhotoSlot::take();
            FullPhoto::new(source, self.model(source.height)?, self.gpu)?
        };
        let (height, row_len) = (source.height, source.width * source.channels);
        let band_rows = band_rows.clamp(1, height);
        let mut buffer = vec![0; band_rows * row_len];
        for first in (0..height).step_by(band_rows) {
            let band = &mut buffer[..band_rows.min(height - first) * row_len];
            {
                let _slot = PhotoSlot::take();
                photo.band(source, first, band)?;
            }
            each(first, band)?;
        }
        self.set_photo_gpu(photo.device());
        Ok(())
    }

    fn set_photo_gpu(&self, device: std::result::Result<String, String>) {
        *self.photo_gpu.lock().unwrap_or_else(|e| e.into_inner()) = Some(device);
    }

    /// For the last full photo of [`Stitcher::photo_into`] or [`Stitcher::photo_bands`]: `Ok` with the name of the GPU that stitched it, or `Err`
    /// with the reason why the processor stitched it. `None` before the first full photo. A band is stitched on
    /// the processor, except a band of all rows (a full photo).
    pub fn photo_gpu(&self) -> Option<std::result::Result<String, String>> {
        self.photo_gpu
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Makes the per-frame stitcher for lens streams of `lens_size` x `lens_size` and an output of `width` pixels.
    /// The default width is `2 * lens_size`. `lens_size` is the size of the streams in the file: if you scale them
    /// before the stitch, also call [`FrameStitcher::with_scaled_lenses`]. See [`FrameStitcher`].
    pub fn frame_stitcher(&self, lens_size: usize, width: Option<usize>) -> Result<FrameStitcher> {
        if let Some(why) = &self.unsupported {
            return Err(Error::Unsupported(why.clone()));
        }
        let model = LensModel::new(&self.trailer, lens_size, math::IDENTITY)?;
        FrameStitcher::new(
            &model,
            lens_size,
            width.unwrap_or(lens_size.saturating_mul(2)),
        )
    }

    /// Makes the per-frame stitcher of [`Stitcher::frame_stitcher`] with `options`.
    pub fn frame_stitcher_with(
        &self,
        lens_size: usize,
        options: &FrameOptions,
    ) -> Result<FrameStitcher> {
        let mut frames = self.frame_stitcher(lens_size, options.width)?;
        if options.small_copy {
            frames = frames.with_small_copy_lenses();
        }
        if let Some(size) = options.scaled_lens_size {
            frames = frames.with_scaled_lenses(size)?;
        }
        if options.ten_bits {
            frames = frames.with_ten_bits();
        }
        #[cfg(feature = "seam-model")]
        if let Some(model) = &options.seam_model {
            frames = frames.with_seam_model(model.clone())?;
        }
        #[cfg(feature = "seam-model")]
        if options.seam_mix {
            frames = frames.with_seam_mix()?;
        }
        Ok(frames)
    }

    /// Gives the rotation of each frame of a video, see [`frame_orientations`] and [`frame_times_us`].
    /// `imu` is the full IMU stream from [`read_imu`].
    pub fn frame_rotations(
        &self,
        imu: &Imu,
        frame_count: usize,
        fps: f64,
        mode: Stabilization,
    ) -> Result<Vec<math::Mat3>> {
        if let Some(why) = &self.unsupported {
            return Err(Error::Unsupported(why.clone()));
        }
        let times = frame_times_us(&self.trailer, frame_count, fps);
        frame_orientations(&self.trailer, imu, &times, mode)
    }

    /// Gives the rotations of each frame of a video with the rows of the rolling shutter, see
    /// [`rolling_rotations`] and [`lens_frame_times_us`]. `rolling` false, or a file without a rolling shutter
    /// time, gives one rotation for all rows. `imu` is the full IMU stream from [`read_imu`].
    pub fn frame_motions(
        &self,
        imu: &Imu,
        frame_count: usize,
        fps: f64,
        mode: Stabilization,
        rolling: bool,
    ) -> Result<Vec<FrameRotation>> {
        let frames = self.frame_rotations(imu, frame_count, fps, mode)?;
        let times = lens_frame_times_us(&self.trailer, frame_count, fps);
        let sweep_us = if rolling {
            self.trailer.rolling_shutter_ms * 1e3
        } else {
            0.0
        };
        let rows = rolling_rotations(
            &self.trailer,
            imu,
            &frames,
            &times,
            sweep_us,
            ROLLING_SAMPLES,
        )?;
        Ok(frames
            .into_iter()
            .zip(rows)
            .map(|(centre, rows)| FrameRotation { centre, rows })
            .collect())
    }

    /// Makes the remap planes for lens streams of `lens_width` x `lens_height`. See [`video_maps`].
    /// The default width is `2 * lens_width`.
    pub fn video_maps(
        &self,
        lens_width: usize,
        lens_height: usize,
        width: Option<usize>,
    ) -> Result<VideoMaps> {
        let width = width.unwrap_or(lens_width.saturating_mul(2));
        video_maps(&self.model(lens_width)?, width, lens_width, lens_height)
    }
}

#[cfg(all(test, feature = "parallel"))]
mod photo_slot_tests {
    use super::*;

    /// Without the limit, some hundred photos at one time overflow the stack of a rayon thread.
    #[test]
    fn the_photos_that_are_in_rayon_at_one_time_have_a_limit() {
        let bytes = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(parse_trailer(bytes).unwrap()).with_gpu(GpuMode::Off);
        let (width, height) = (64, 32);
        let data = vec![90u8; width * height * 3];
        let source = Image {
            width,
            height,
            channels: 3,
            data: &data,
        };
        let limit = PhotoSlot::limit();
        let used = || *PHOTO_SLOTS.0.lock().unwrap();
        let most = std::thread::scope(|scope| {
            let photos: Vec<_> = (0..limit + 4)
                .map(|_| scope.spawn(|| stitcher.photo(&source, None).unwrap()))
                .collect();
            let mut most = 0;
            while !photos.iter().all(|photo| photo.is_finished()) {
                most = most.max(used());
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            most
        });
        assert_eq!(most, limit);
        // The other tests of this process also take places for a moment. A place that is lost stays in use.
        let start = std::time::Instant::now();
        while used() > 0 && start.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(used(), 0);
    }
}

#[cfg(all(test, feature = "gpu"))]
mod gpu_slot_tests {
    use super::*;
    use crate::gpu::Fail;

    #[test]
    fn a_lost_gpu_is_tried_again_until_it_starts() {
        let lost = |gpu: u32| gpu == 1;
        let no_gpu = || Err(Fail::Unavailable("the driver restarts".to_string()));
        let mut slot = None;
        assert_eq!(usable_gpu(&mut slot, |_| false, || Ok(1)), Ok(1));
        // The driver is not ready at the next photos: these photos use the processor.
        assert!(usable_gpu(&mut slot, lost, no_gpu).is_err());
        assert!(usable_gpu(&mut slot, lost, no_gpu).is_err());
        assert_eq!(usable_gpu(&mut slot, lost, || Ok(2)), Ok(2));
        assert_eq!(
            usable_gpu(&mut slot, lost, || panic!("a second start")),
            Ok(2)
        );
    }

    #[test]
    fn a_computer_without_a_gpu_is_asked_one_time() {
        let mut slot = None;
        let no_gpu = || Err::<u32, _>(Fail::Unavailable("no GPU adapter".to_string()));
        assert!(usable_gpu(&mut slot, |_| false, no_gpu).is_err());
        assert!(usable_gpu(&mut slot, |_| false, || panic!("a second start")).is_err());
    }

    #[test]
    fn a_gpu_start_that_fails_is_tried_again() {
        let mut slot = None;
        let no_memory = || Err(Fail::Failed("out of memory".to_string()));
        assert_eq!(
            usable_gpu(&mut slot, |_| false, no_memory),
            Err("the setup of the GPU failed: out of memory".to_string())
        );
        assert_eq!(usable_gpu(&mut slot, |_| false, || Ok(2)), Ok(2));
    }

    /// Needs a GPU: without one, there is nothing to lose.
    #[test]
    fn the_processor_stitches_the_rest_of_a_photo_when_the_gpu_is_lost() {
        let bytes = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(parse_trailer(bytes).unwrap());
        let (width, height) = (1024, 512);
        let data: Vec<u8> = (0..width * height * 3)
            .map(|i| ((i / 3 % width) * 7 + (i / 3 / width) * 3 + i % 3 * 40) as u8)
            .collect();
        let source = Image {
            width,
            height,
            channels: 3,
            data: &data,
        };
        let stitch = |mode, lose_the_gpu: bool| {
            let model = stitcher.model(height).unwrap();
            let mut photo = FullPhoto::new(&source, model, mode).unwrap();
            let mut out = vec![0u8; data.len()];
            let (first, rest) = out.split_at_mut(300 * width * 3);
            photo.band(&source, 0, first).unwrap();
            if lose_the_gpu {
                let Ok((_, photo)) = &photo.gpu else {
                    panic!("no GPU for this photo");
                };
                photo.lose_device();
            }
            photo.band(&source, 300, rest).unwrap();
            (out, photo.device())
        };
        let (on_processor, _) = stitch(GpuMode::Off, false);
        let (_, gpu) = stitch(GpuMode::Auto, false);
        let name = match gpu {
            Ok(name) => name,
            Err(reason) => {
                let why = format!("no GPU that is not a processor ({reason})");
                photo_gpu::common::skipped("INSTA360_EXPECT_REAL_GPU", why);
                return;
            }
        };
        let (mixed, device) = stitch(GpuMode::Auto, true);
        assert!(device.is_err());
        let difference = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(difference(&mixed, &on_processor) <= Some(2));
        // The next photo has a GPU again.
        let (next, device) = stitch(GpuMode::Auto, false);
        assert_eq!(device, Ok(name));
        assert!(difference(&next, &on_processor) <= Some(2));
    }
}
