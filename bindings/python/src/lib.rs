//! The Python bindings. A trailer read reads only the records that it needs.
//! Each heavy operation has a sync form, which releases the GIL, and an async form.
//! The async form is a native coroutine: it runs the work on a different thread, thus the event loop does not wait.

use std::ffi::OsString;
use std::io::BufReader;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use ::insta360_stitch as core;
use pyo3::buffer::PyBuffer;
use pyo3::create_exception;
use pyo3::exceptions::{PyOSError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

create_exception!(
    insta360_stitch,
    UnsupportedError,
    PyValueError,
    "The library cannot stitch this file. A retry will not help."
);

fn to_py(error: core::Error) -> PyErr {
    match error {
        core::Error::Unsupported(reason) => UnsupportedError::new_err(reason),
        // The subclass for the cause, for example FileNotFoundError.
        core::Error::Io(error) => error.into(),
        core::Error::InvalidArgument(reason) => PyValueError::new_err(reason),
    }
}

/// Refuses a buffer that is not C-contiguous. The stitcher reads the buffer without a copy.
fn check_contiguous(raw: &PyBuffer<u8>) -> PyResult<()> {
    if !raw.is_c_contiguous() {
        return Err(PyValueError::new_err("raw must be a C-contiguous buffer"));
    }
    Ok(())
}

/// Gives the bytes of a C-contiguous `u8` buffer without a copy. Use `check_contiguous` first.
fn bytes_of(raw: &PyBuffer<u8>) -> &[u8] {
    // SAFETY: The buffer view stays valid while `raw` exists, and the stitcher only reads it.
    unsafe { std::slice::from_raw_parts(raw.buf_ptr() as *const u8, raw.len_bytes()) }
}

/// A new ``bytes`` object and the address of its data, for a worker thread that writes the photo into it.
struct Output {
    bytes: Py<PyBytes>,
    data: *mut u8,
    len: usize,
}

// SAFETY: `bytes` keeps the object alive, also when the coroutine is cancelled: the worker thread owns it until it
// stops. Until the coroutine gives the object to Python, only the worker thread uses it.
unsafe impl Send for Output {}

/// The async form of ``photo_bytes``. The stitch writes straight into the ``bytes`` object that the coroutine gives:
/// the output exists one time in memory.
async fn photo_async(
    stitcher: Arc<core::Stitcher>,
    raw: PyBuffer<u8>,
    width: usize,
    height: usize,
    channels: usize,
    band: Option<(usize, usize)>,
) -> PyResult<Py<PyBytes>> {
    check_contiguous(&raw)?;
    fn source(data: &[u8], width: usize, height: usize, channels: usize) -> core::Image<'_> {
        core::Image {
            width,
            height,
            channels,
            data,
        }
    }
    // Check all the arguments before the allocation.
    let len =
        core::photo_len(&source(bytes_of(&raw), width, height, channels), band).map_err(to_py)?;
    let out = Python::attach(|py| -> PyResult<Output> {
        let size = pyo3::ffi::Py_ssize_t::try_from(len)?;
        // SAFETY: a null pointer gives a new object with data that is not set (or null and an exception). The worker
        // thread sets the data: `PyBytes::new_with` would do it here, on the event loop.
        let bytes = unsafe {
            Bound::from_owned_ptr_or_err(
                py,
                pyo3::ffi::PyBytes_FromStringAndSize(std::ptr::null(), size),
            )?
            .cast_into_unchecked::<PyBytes>()
        };
        // SAFETY: `bytes` is a `bytes` object. The address stays valid while the object exists.
        let data = unsafe { pyo3::ffi::PyBytes_AsString(bytes.as_ptr()) }.cast::<u8>();
        Ok(Output {
            bytes: bytes.unbind(),
            data,
            len,
        })
    })?;
    let out = on_worker(move || {
        // SAFETY: see `Output`. No other code reads or writes the data while the worker thread writes it. The zeros
        // come first: a slice needs data that is set.
        let data = unsafe {
            out.data.write_bytes(0, out.len);
            std::slice::from_raw_parts_mut(out.data, out.len)
        };
        let raw = bytes_of(&raw);
        stitcher.photo_into(
            &source(raw, width, height, channels),
            band.map_or(0, |b| b.0),
            data,
        )?;
        Ok(out)
    })
    .await?;
    Ok(out.bytes)
}

/// Stitches the full photo, or the band `(first_row, rows)`, straight into a new ``bytes`` object: the output exists
/// one time in memory, not as a Rust buffer and a copy. The stitch releases the GIL.
#[allow(clippy::too_many_arguments)]
fn photo_bytes<'py>(
    py: Python<'py>,
    stitcher: &core::Stitcher,
    raw: &[u8],
    width: usize,
    height: usize,
    channels: usize,
    band: Option<(usize, usize)>,
) -> PyResult<Bound<'py, PyBytes>> {
    let source = core::Image {
        width,
        height,
        channels,
        data: raw,
    };
    let len = core::photo_len(&source, band).map_err(to_py)?;
    let first_row = band.map_or(0, |b| b.0);
    PyBytes::new_with(py, len, |out| {
        py.detach(|| guarded(|| stitcher.photo_into(&source, first_row, out)))
    })
}

/// Reads the preview of the file at `path` and converts it to RGB.
fn preview_of(path: &PathBuf, stitcher: &core::Stitcher) -> core::Result<(u32, u32, Vec<u8>)> {
    let mut reader = BufReader::new(core::open_file(path)?);
    let preview = core::read_preview(&mut reader, &stitcher.trailer)?;
    Ok((preview.width, preview.height, core::preview_rgb(&preview)))
}

/// The width, the height, the x0, y0, x1 and y1 planes as little-endian bytes, and the mask.
type MapBytes = (usize, usize, [Vec<u8>; 4], Vec<u8>);

/// Makes the remap planes and converts them to bytes. Thus, only the copy into ``bytes`` needs the GIL.
fn map_bytes(
    stitcher: &core::Stitcher,
    lens_width: usize,
    lens_height: usize,
    width: Option<usize>,
) -> core::Result<MapBytes> {
    let maps = stitcher.video_maps(lens_width, lens_height, width)?;
    let (width, height) = (maps.width, maps.height);
    let (planes, mask) = maps.into_le_bytes();
    Ok((width, height, planes, mask))
}

/// Takes the planes by value: each plane is released after its copy into Python, thus only one is held two times.
fn maps_dict<'py>(py: Python<'py>, maps: MapBytes) -> PyResult<Bound<'py, PyDict>> {
    let (width, height, planes, mask) = maps;
    let dict = PyDict::new(py);
    dict.set_item("width", width)?;
    dict.set_item("height", height)?;
    for (name, plane) in ["x0", "y0", "x1", "y1"].into_iter().zip(planes) {
        dict.set_item(name, PyBytes::new(py, &plane))?;
    }
    dict.set_item("mask", PyBytes::new(py, &mask))?;
    Ok(dict)
}

/// Runs `work` and turns a panic into ``RuntimeError``, as the async forms do. Without it, pyo3 raises
/// ``PanicException``, which is not an ``Exception``, and ``except Exception`` does not catch it.
fn guarded<T>(work: impl FnOnce() -> core::Result<T>) -> PyResult<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
        Ok(result) => result.map_err(to_py),
        Err(_) => Err(PyRuntimeError::new_err(
            "internal error: the stitcher panicked",
        )),
    }
}

/// Runs `work` on a new thread and waits for its result without the event loop.
/// When the result is ready, the waker continues the coroutine on the event loop.
async fn on_worker<T, F>(work: F) -> PyResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> core::Result<T> + Send + 'static,
{
    let (sender, receiver) = futures_channel::oneshot::channel();
    // A cancelled coroutine does not stop the thread. The work continues to the end, and nothing receives the result.
    std::thread::Builder::new()
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            if let Err(unsent) = sender.send(result) {
                // Without Python, PyO3 frees a `bytes` object only at the next call into this module.
                Python::try_attach(|_| drop(unsent));
            }
        })
        .map_err(|error| PyOSError::new_err(format!("cannot start a worker thread: {error}")))?;
    match receiver.await {
        Ok(Ok(result)) => result.map_err(to_py),
        Ok(Err(_)) => Err(PyRuntimeError::new_err(
            "internal error: the stitcher panicked",
        )),
        Err(_) => Err(PyRuntimeError::new_err(
            "internal error: the worker thread stopped",
        )),
    }
}

/// The error of a call that runs a function of Python: that of the library, or that of the function.
struct CallError(PyErr);

impl From<core::Error> for CallError {
    fn from(error: core::Error) -> Self {
        CallError(to_py(error))
    }
}

/// The points of a GPS track as `(time_ms, latitude, longitude, altitude)`.
fn gps_points(track: &[core::GpsFix]) -> Vec<(u64, f64, f64, f64)> {
    track
        .iter()
        .map(|fix| (fix.time_ms(), fix.latitude, fix.longitude, fix.altitude_m))
        .collect()
}

/// The `gpu` argument: "auto" or "off".
fn gpu_mode(gpu: &str) -> PyResult<core::GpuMode> {
    gpu.parse().map_err(to_py)
}

/// An Insta360 .insp or .insv file. The constructor reads its trailer.
#[pyclass(frozen, module = "insta360_stitch")]
struct Insta360File {
    path: PathBuf,
    /// The trailer and its level rotation. The async operations share it with their worker thread.
    stitcher: Arc<core::Stitcher>,
}

impl Insta360File {
    /// Reads the trailer and calculates the level rotation.
    fn read(path: PathBuf, gpu: core::GpuMode) -> core::Result<Self> {
        let trailer = core::read_trailer(&mut BufReader::new(core::open_file(&path)?))?;
        Ok(Insta360File {
            path,
            stitcher: Arc::new(core::Stitcher::new(trailer).with_gpu(gpu)),
        })
    }
}

#[pymethods]
impl Insta360File {
    /// Reads the trailer. The read and the level rotation release the GIL.
    #[new]
    #[pyo3(signature = (path, *, gpu = "auto"))]
    fn new(py: Python<'_>, path: PathBuf, gpu: &str) -> PyResult<Self> {
        let gpu = gpu_mode(gpu)?;
        py.detach(|| guarded(|| Insta360File::read(path, gpu)))
    }

    /// The async form of the constructor. The event loop does not wait while the trailer is read.
    #[staticmethod]
    #[pyo3(signature = (path, *, gpu = "auto".to_string()))]
    async fn open_async(path: PathBuf, gpu: String) -> PyResult<Insta360File> {
        let gpu = gpu_mode(&gpu)?;
        on_worker(move || Insta360File::read(path, gpu)).await
    }

    /// Is ``True`` if the library supports the calibration, the lens guard and the IMU data.
    #[getter]
    fn stitchable(&self) -> bool {
        self.stitcher.unsupported_reason().is_none()
    }

    /// The reason why the library cannot stitch the file, or ``None``.
    #[getter]
    fn unsupported_reason(&self) -> Option<String> {
        self.stitcher.unsupported_reason().map(String::from)
    }

    /// The time on the camera clock when the camera made the file, as ``YYYYMMDDhhmmss``.
    #[getter]
    fn local_time(&self) -> Option<String> {
        self.stitcher.trailer.local_time.clone()
    }

    /// The name of the camera, for example ``Insta360 X5``, or ``None`` if the file does not have it.
    #[getter]
    fn camera(&self) -> Option<&str> {
        self.stitcher.trailer.camera.as_deref()
    }

    /// The name of the recording mode, as Insta360 Studio has it: for example ``VIDEO_NORMAL``, ``VIDEO_TIMESHIFT``,
    /// ``PHOTO_NORMAL`` or ``PHOTO_HDR``. ``None`` if the file has no mode, or one that this library does not know.
    #[getter]
    fn recording_mode(&self) -> Option<&'static str> {
        self.stitcher.trailer.recording_mode()
    }

    /// The state of the lens guard or accessory: 0 = none, 4 = standard guard, 5 = premium guard.
    #[getter]
    fn offset_state(&self) -> u64 {
        self.stitcher.trailer.offset_state.into()
    }

    /// Is ``True`` for a ``PUREVIDEO`` (night) recording: the camera already filters its noise in time.
    #[getter]
    fn is_pure_video(&self) -> bool {
        self.stitcher.trailer.is_pure_video()
    }

    /// Is ``True`` when Insta360 Studio denoises this video. Studio does not denoise a video that the camera chip
    /// already filtered in time (``mctf_process_type`` 2).
    #[getter]
    fn studio_denoises(&self) -> bool {
        self.stitcher.trailer.studio_denoises()
    }

    /// Is ``True`` when Insta360 Studio removes the purple fringes of this video: the camera asks for it. See
    /// ``Defringer``.
    #[getter]
    fn studio_defringes(&self) -> bool {
        self.stitcher.trailer.studio_defringes()
    }

    /// Is ``True`` for a TimeShift (hyperlapse) recording.
    #[getter]
    fn is_time_shift(&self) -> bool {
        self.stitcher.trailer.is_time_shift()
    }

    /// Is ``True`` for a Bullet Time recording.
    #[getter]
    fn is_bullet_time(&self) -> bool {
        self.stitcher.trailer.is_bullet_time()
    }

    /// The highlight marks that the user set during the recording, in ms from the first frame.
    #[getter]
    fn highlights_ms(&self) -> Vec<f64> {
        self.stitcher.trailer.highlights_ms()
    }

    /// The GPS track of the recording as ``(time_ms, latitude, longitude, altitude)``, one point for each second.
    #[pyo3(signature = (smooth = true))]
    fn gps_track(&self, smooth: bool) -> Vec<(u64, f64, f64, f64)> {
        gps_points(&self.stitcher.trailer.gps_track(smooth))
    }

    /// The GPS track as the text of a GPX file, or ``None`` if the file has no GPS data.
    #[pyo3(signature = (smooth = true))]
    fn gpx(&self, smooth: bool) -> PyResult<Option<String>> {
        self.stitcher.trailer.gpx(smooth).map_err(to_py)
    }

    /// The ISO that was set by hand on the camera, or ``None`` for auto exposure (the camera does not write the ISO
    /// then).
    #[getter]
    fn iso(&self) -> Option<u32> {
        self.stitcher.trailer.iso
    }

    /// The denoise setting of Insta360 Studio for this video, as ``(knee, limit)``, for
    /// ``Denoiser(width, height, strength, settings)``. ``lens_size`` is the width of a lens stream of the file,
    /// ``fps`` its frame rate.
    fn denoise_settings(&self, lens_size: usize, fps: f64) -> (f32, i32) {
        let s = self.stitcher.trailer.denoise_settings(lens_size, fps);
        (s.knee, s.limit)
    }

    /// The name of the GPU that stitched the last full photo, or ``None`` when the processor stitched it or before the
    /// first full photo. A band (``stitch_photo_band``) is stitched on the processor, except a band of all rows (a full photo).
    #[getter]
    fn photo_gpu(&self) -> Option<String> {
        self.stitcher.photo_gpu()?.ok()
    }

    /// Why the processor stitched the last full photo (no GPU, a photo that the GPU cannot stitch, ``gpu="off"``
    /// or ``INSTA360_STITCH_NO_GPU``), or ``None`` when a GPU stitched it or before the first full photo.
    #[getter]
    fn photo_gpu_reason(&self) -> Option<String> {
        self.stitcher.photo_gpu()?.err()
    }

    /// The width and height of the preview, or ``None`` if the trailer has no preview.
    #[getter]
    fn preview_size(&self) -> Option<(u32, u32)> {
        self.stitcher.trailer.preview_size()
    }

    /// Gives the small preview that the camera stitched, as ``(width, height, rgb_bytes)``. It releases the GIL.
    fn preview<'py>(&self, py: Python<'py>) -> PyResult<(u32, u32, Bound<'py, PyBytes>)> {
        let (width, height, rgb) =
            py.detach(|| guarded(|| preview_of(&self.path, &self.stitcher)))?;
        Ok((width, height, PyBytes::new(py, &rgb)))
    }

    /// The async form of ``preview``. The event loop does not wait while the preview is read and converted.
    async fn preview_async(&self) -> PyResult<(u32, u32, Py<PyBytes>)> {
        let (path, stitcher) = (self.path.clone(), Arc::clone(&self.stitcher));
        let (width, height, rgb) = on_worker(move || preview_of(&path, &stitcher)).await?;
        Ok(Python::attach(|py| {
            (width, height, PyBytes::new(py, &rgb).unbind())
        }))
    }

    /// Stitches the decoded raw pixels into an equirectangular image.
    /// The two lenses are side by side (``width == 2 * height``). The output has the same size and channels.
    #[pyo3(signature = (raw, width, height, channels = 3))]
    fn stitch_photo<'py>(
        &self,
        py: Python<'py>,
        raw: PyBuffer<u8>,
        width: usize,
        height: usize,
        channels: usize,
    ) -> PyResult<Bound<'py, PyBytes>> {
        check_contiguous(&raw)?;
        photo_bytes(
            py,
            &self.stitcher,
            bytes_of(&raw),
            width,
            height,
            channels,
            None,
        )
    }

    /// The async form of ``stitch_photo``. The event loop does not wait while the photo is stitched.
    #[pyo3(signature = (raw, width, height, channels = 3))]
    async fn stitch_photo_async(
        &self,
        raw: PyBuffer<u8>,
        width: usize,
        height: usize,
        channels: usize,
    ) -> PyResult<Py<PyBytes>> {
        photo_async(
            Arc::clone(&self.stitcher),
            raw,
            width,
            height,
            channels,
            None,
        )
        .await
    }

    /// Stitches only the output rows ``first_row`` to ``first_row + rows - 1`` of the photo.
    /// Use it to stitch a photo in parts, for example to show progress or to limit memory.
    /// The arguments ``raw``, ``width``, ``height`` and ``channels`` are the same as for ``stitch_photo``.
    #[pyo3(signature = (raw, width, height, first_row, rows, channels = 3))]
    #[allow(clippy::too_many_arguments)]
    fn stitch_photo_band<'py>(
        &self,
        py: Python<'py>,
        raw: PyBuffer<u8>,
        width: usize,
        height: usize,
        first_row: usize,
        rows: usize,
        channels: usize,
    ) -> PyResult<Bound<'py, PyBytes>> {
        check_contiguous(&raw)?;
        let band = Some((first_row, rows));
        photo_bytes(
            py,
            &self.stitcher,
            bytes_of(&raw),
            width,
            height,
            channels,
            band,
        )
    }

    /// The async form of ``stitch_photo_band``.
    #[pyo3(signature = (raw, width, height, first_row, rows, channels = 3))]
    #[allow(clippy::too_many_arguments)]
    async fn stitch_photo_band_async(
        &self,
        raw: PyBuffer<u8>,
        width: usize,
        height: usize,
        first_row: usize,
        rows: usize,
        channels: usize,
    ) -> PyResult<Py<PyBytes>> {
        let band = Some((first_row, rows));
        photo_async(
            Arc::clone(&self.stitcher),
            raw,
            width,
            height,
            channels,
            band,
        )
        .await
    }

    /// Stitches the full photo in bands of ``rows_per_band`` rows and gives each band to ``handler(first_row, band)``.
    /// The stitch releases the GIL. An error in ``handler`` stops the stitch.
    #[pyo3(signature = (raw, width, height, rows_per_band, handler, channels = 3))]
    #[allow(clippy::too_many_arguments)]
    fn stitch_photo_bands(
        &self,
        py: Python<'_>,
        raw: PyBuffer<u8>,
        width: usize,
        height: usize,
        rows_per_band: usize,
        handler: Py<PyAny>,
        channels: usize,
    ) -> PyResult<()> {
        check_contiguous(&raw)?;
        if rows_per_band == 0 {
            return Err(PyValueError::new_err("rows_per_band must be at least 1"));
        }
        if !handler.bind(py).is_callable() {
            return Err(PyTypeError::new_err("handler must be a function"));
        }
        let source = core::Image {
            width,
            height,
            channels,
            data: bytes_of(&raw),
        };
        let each = |first_row: usize, band: &[u8]| {
            Python::attach(|py| handler.call1(py, (first_row, PyBytes::new(py, band))))
                .map(drop)
                .map_err(CallError)
        };
        py.detach(|| guarded(|| Ok(self.stitcher.photo_bands(&source, rows_per_band, each))))?
            .map_err(|error| error.0)
    }

    /// Merges the photos of an HDR bracket (3 or more exposures) and stitches the result, as Insta360 Studio. Use the
    /// file of the first photo of the bracket. It releases the GIL.
    fn stitch_bracket<'py>(
        &self,
        py: Python<'py>,
        raws: Vec<PyBuffer<u8>>,
        width: usize,
        height: usize,
    ) -> PyResult<Bound<'py, PyBytes>> {
        raws.iter().try_for_each(check_contiguous)?;
        let photos = raws.iter().map(|raw| bytes_of(raw).into()).collect();
        let out =
            py.detach(|| guarded(|| self.stitcher.photo_of_bracket(photos, width, height)))?;
        Ok(PyBytes::new(py, &out))
    }

    /// The async form of ``stitch_bracket``. At the end, the copy of the photo into Python stops the event loop
    /// (approximately 0.1 s for a photo of 11904 x 5952).
    async fn stitch_bracket_async(
        &self,
        raws: Vec<PyBuffer<u8>>,
        width: usize,
        height: usize,
    ) -> PyResult<Py<PyBytes>> {
        raws.iter().try_for_each(check_contiguous)?;
        let stitcher = Arc::clone(&self.stitcher);
        let out = on_worker(move || {
            let photos = raws.iter().map(|raw| bytes_of(raw).into()).collect();
            stitcher.photo_of_bracket(photos, width, height)
        })
        .await?;
        Ok(Python::attach(|py| PyBytes::new(py, &out).unbind()))
    }

    /// Makes a live view of a photo, with one frame (0). ``lens_size`` is the height of the photo in the file. It
    /// releases the GIL.
    fn live_view(&self, py: Python<'_>, lens_size: usize) -> PyResult<LiveView> {
        py.detach(|| guarded(|| core::LiveView::photo(&self.stitcher, lens_size)))
            .map(LiveView)
    }

    /// Makes the remap planes for a .insv file with lens streams of ``lens_width`` x ``lens_height``.
    /// The output is ``width`` x ``width / 2``. The default width is ``2 * lens_width``, which keeps the resolution of the lenses.
    /// ``width`` must be a multiple of 4 and at most 16384.
    /// Give the planes to ffmpeg with ``FFMPEG_FILTER``.
    #[pyo3(signature = (lens_width, lens_height, width = None))]
    fn video_maps<'py>(
        &self,
        py: Python<'py>,
        lens_width: usize,
        lens_height: usize,
        width: Option<usize>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let maps =
            py.detach(|| guarded(|| map_bytes(&self.stitcher, lens_width, lens_height, width)))?;
        maps_dict(py, maps)
    }

    /// The async form of ``video_maps``. At the end, the copy of the planes into Python stops the event loop
    /// (approximately 0.1 s for a width of 7680).
    #[pyo3(signature = (lens_width, lens_height, width = None))]
    async fn video_maps_async(
        &self,
        lens_width: usize,
        lens_height: usize,
        width: Option<usize>,
    ) -> PyResult<Py<PyDict>> {
        let stitcher = Arc::clone(&self.stitcher);
        let maps = on_worker(move || map_bytes(&stitcher, lens_width, lens_height, width)).await?;
        Python::attach(|py| Ok(maps_dict(py, maps)?.unbind()))
    }
}

/// Marks a filter as busy until the guard is dropped. The frames have an order, thus the calls must be one
/// after the other.
struct Busy(Arc<AtomicBool>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The object of the library in a class that takes frames.
struct Native<T> {
    inner: Arc<Mutex<T>>,
    busy: Arc<AtomicBool>,
    /// For the errors.
    name: &'static str,
}

impl<T: Send + 'static> Native<T> {
    fn new(name: &'static str, inner: T) -> Self {
        Native {
            inner: Arc::new(Mutex::new(inner)),
            busy: Arc::new(AtomicBool::new(false)),
            name,
        }
    }

    fn acquire(&self) -> PyResult<Busy> {
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err(PyValueError::new_err(format!(
                "the previous call of the {} has not finished; await each call",
                self.name
            )));
        }
        Ok(Busy(self.busy.clone()))
    }

    /// Runs `work` with the bytes of `frame` (no bytes without a frame), without the GIL.
    fn step<'py>(
        &self,
        py: Python<'py>,
        frame: Option<PyBuffer<u8>>,
        work: impl FnOnce(&mut T, &[u8]) -> core::Result<Option<Vec<u8>>> + Send,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        frame.iter().try_for_each(check_contiguous)?;
        let _busy = self.acquire()?;
        let frame = frame.as_ref().map_or(&[][..], bytes_of);
        let out = py.detach(|| guarded(|| work(&mut *locked(&self.inner, self.name)?, frame)))?;
        Ok(out.map(|out| PyBytes::new(py, &out)))
    }

    /// The async form of `step`.
    async fn step_async(
        &self,
        frame: Option<PyBuffer<u8>>,
        work: impl FnOnce(&mut T, &[u8]) -> core::Result<Option<Vec<u8>>> + Send + 'static,
    ) -> PyResult<Option<Py<PyBytes>>> {
        frame.iter().try_for_each(check_contiguous)?;
        let busy = self.acquire()?;
        let (inner, name) = (Arc::clone(&self.inner), self.name);
        let out = on_worker(move || {
            let _busy = busy;
            let bytes = frame.as_ref().map_or(&[][..], bytes_of);
            work(&mut *locked(&inner, name)?, bytes)
        })
        .await?;
        Ok(Python::attach(|py| {
            out.map(|out| PyBytes::new(py, &out).unbind())
        }))
    }
}

fn locked<'a, T>(inner: &'a Mutex<T>, name: &str) -> core::Result<MutexGuard<'a, T>> {
    inner.lock().map_err(|_| {
        core::Error::InvalidArgument(format!("the {name} stopped after an internal error"))
    })
}

/// The block denoise of a stitched video. Push the frames in order and take the filtered frames in the same order.
/// A frame is planar YUV 4:2:0: ``width x height`` samples of Y, then U, then V.
#[pyclass(frozen, module = "insta360_stitch")]
struct Denoiser {
    native: Native<core::Denoiser>,
    frame_bytes: usize,
    gpu: Option<String>,
    gpu_reason: Option<String>,
}

#[pymethods]
impl Denoiser {
    /// A denoise for frames of ``width`` x ``height`` pixels (even, at least 64). ``strength`` multiplies the knee and
    /// the limit of the filter. ``settings`` (from ``Insta360File.denoise_settings``) is the setting of Studio;
    /// without it, a fixed setting near Studio for a normal 8K video. A sample has 8 bits, or with ``ten_bits`` 10 bits
    /// in two bytes, the low byte first (``yuv420p10le``).
    #[new]
    #[pyo3(signature = (width, height, strength = 1.0, settings = None, *, gpu = "auto", ten_bits = false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        width: usize,
        height: usize,
        strength: f32,
        settings: Option<(f32, i32)>,
        gpu: &str,
        ten_bits: bool,
    ) -> PyResult<Self> {
        let settings = settings.map(|(knee, limit)| core::DenoiseSettings { knee, limit });
        let gpu = gpu_mode(gpu)?;
        let make = match ten_bits {
            true => core::Denoiser::with_ten_bits,
            false => core::Denoiser::with_gpu,
        };
        // The start of the GPU can take seconds: other threads run meanwhile.
        let denoiser = py.detach(|| guarded(|| make(width, height, strength, settings, gpu)))?;
        Ok(Denoiser {
            frame_bytes: denoiser.frame_bytes(),
            gpu: denoiser.gpu().map(str::to_string),
            gpu_reason: denoiser.gpu_reason().map(str::to_string),
            native: Native::new("denoiser", denoiser),
        })
    }

    /// The number of bytes of a frame: ``width * height * 3 // 2``, two times that for 10 bits.
    #[getter]
    fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// The name of the GPU that filters the frames, or ``None`` when the processor filters them.
    #[getter]
    fn gpu(&self) -> Option<&str> {
        self.gpu.as_deref()
    }

    /// Why the processor filters the frames, or ``None`` when a GPU filters them.
    #[getter]
    fn gpu_reason(&self) -> Option<&str> {
        self.gpu_reason.as_deref()
    }

    /// Adds the next frame. It gives the filtered frame when one is ready (the frame n - 3 when the frame n has been
    /// pushed), else ``None``. It releases the GIL.
    fn push<'py>(
        &self,
        py: Python<'py>,
        frame: PyBuffer<u8>,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        self.native.step(py, Some(frame), |denoiser, frame| {
            denoiser.step(Some(frame))
        })
    }

    /// The async form of ``push``. The event loop does not wait while the frame is filtered. At the end, the copy of
    /// the frame into Python stops it (approximately 17 ms for a frame of 7680 x 3840).
    /// Await each call before the next: a call during another call raises ``ValueError``.
    async fn push_async(&self, frame: PyBuffer<u8>) -> PyResult<Option<Py<PyBytes>>> {
        self.native
            .step_async(Some(frame), |denoiser, frame| denoiser.step(Some(frame)))
            .await
    }

    /// Gives the next filtered frame after the last frame has been pushed, or ``None`` when there is none.
    /// Call it until it gives ``None``. It releases the GIL.
    fn finish<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyBytes>>> {
        self.native
            .step(py, None, |denoiser, _| denoiser.step(None))
    }

    /// The async form of ``finish``. See ``push_async`` for the copy at the end.
    async fn finish_async(&self) -> PyResult<Option<Py<PyBytes>>> {
        self.native
            .step_async(None, |denoiser, _| denoiser.step(None))
            .await
    }
}

/// Filters a copy of `frame`.
fn defringed(filter: &mut core::Defringer, frame: &[u8]) -> core::Result<Option<Vec<u8>>> {
    let mut frame = frame.to_vec();
    filter.apply(&mut frame)?;
    Ok(Some(frame))
}

/// The filter for the purple fringes of a stitched video. Give it the frames in order, after the denoise.
/// A frame is planar YUV 4:2:0: ``width x height`` samples of Y, then U, then V.
#[pyclass(frozen, module = "insta360_stitch")]
struct Defringer {
    native: Native<core::Defringer>,
    frame_bytes: usize,
}

#[pymethods]
impl Defringer {
    /// A filter for frames of ``width`` x ``height`` pixels (even). A sample has 8 bits, or with ``ten_bits`` 10 bits in
    /// two bytes, the low byte first (``yuv420p10le``).
    #[new]
    #[pyo3(signature = (width, height, *, ten_bits = false))]
    fn new(width: usize, height: usize, ten_bits: bool) -> PyResult<Self> {
        let filter = guarded(|| core::Defringer::new(width, height))?;
        let filter = if ten_bits {
            filter.with_ten_bits()
        } else {
            filter
        };
        Ok(Defringer {
            frame_bytes: filter.frame_bytes(),
            native: Native::new("fringe filter", filter),
        })
    }

    /// The number of bytes of a frame.
    #[getter]
    fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// Gives the next frame without its purple fringes. Only the colour (U and V) changes. It releases the GIL.
    fn apply<'py>(
        &self,
        py: Python<'py>,
        frame: PyBuffer<u8>,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        self.native.step(py, Some(frame), defringed)
    }

    /// The async form of ``apply``. See ``Denoiser.push_async`` for the copy at the end.
    /// Await each call before the next: a call during another call raises ``ValueError``.
    async fn apply_async(&self, frame: PyBuffer<u8>) -> PyResult<Option<Py<PyBytes>>> {
        self.native.step_async(Some(frame), defringed).await
    }
}

/// A file of a recording from ``group_files``.
#[pyclass(frozen, get_all, module = "insta360_stitch")]
struct CameraFile {
    /// The file with the camera data. Open this one.
    path: PathBuf,
    /// The file with lens 1, when each lens has its own file (X3, ONE X2, ONE X).
    second_lens: Option<PathBuf>,
    /// The small copy that the camera writes next to a video.
    small_copy: Option<PathBuf>,
}

/// The lens streams of a video of the camera, from the header of its file.
#[pyclass(frozen, get_all, module = "insta360_stitch")]
struct LensStreams {
    /// The width of the picture of one lens in the file.
    size: usize,
    /// The height of the picture of one lens: less than ``size`` for a Bullet Time clip.
    height: usize,
    /// Is ``True`` if one stream has the two lenses side by side, lens 0 on the left. Else each lens has its own stream.
    side_by_side: bool,
    /// The frame rate as a fraction, for example 30000 and 1001.
    rate: (u32, u32),
    /// The frame rate as a number.
    fps: f64,
    /// The number of frames that the two lenses have.
    frame_count: usize,
    /// Is ``True`` if the values go from 0 to 255. Else they go from 16 to 235.
    full_range: bool,
    /// Is ``True`` if the samples have 10 bits, not 8.
    ten_bits: bool,
    /// The time (s) of the first picture.
    start_s: f64,
    /// Is ``True`` if the lens pictures are those of a small copy (.lrv).
    small_copy: bool,
}

impl From<&core::LensStreams> for LensStreams {
    fn from(streams: &core::LensStreams) -> Self {
        LensStreams {
            size: streams.size,
            height: streams.height,
            side_by_side: streams.side_by_side,
            rate: streams.rate.into(),
            fps: streams.fps(),
            frame_count: streams.frame_count,
            full_range: streams.full_range,
            ten_bits: streams.ten_bits,
            start_s: streams.start_s,
            small_copy: streams.is_small_copy(),
        }
    }
}

/// One run of ffmpeg, which writes frames for the stitcher to its standard output.
#[pyclass(frozen, get_all, module = "insta360_stitch")]
struct DecoderRun {
    /// The arguments of ffmpeg.
    args: Vec<String>,
    /// The number of frames that it gives. A damaged file can give fewer.
    frame_count: usize,
}

/// The arguments of ffmpeg as text.
fn arg_strings(args: Vec<OsString>) -> core::Result<Vec<String>> {
    args.into_iter()
        .map(|arg| {
            arg.into_string().map_err(|arg| {
                core::Error::InvalidArgument(format!("{} is not Unicode", arg.display()))
            })
        })
        .collect()
}

/// A file of a recording: its path, its number of frames (without it, that of the header of the file), and the file with
/// lens 1 when each lens has its own file.
#[derive(FromPyObject)]
enum Part {
    Path(PathBuf),
    One((PathBuf, Option<usize>)),
    Two((PathBuf, Option<usize>, Option<PathBuf>)),
}

/// The camera data of a video recording of one or more files: the frames that Insta360 Studio keeps, and the rotation
/// of each one.
#[pyclass(frozen, module = "insta360_stitch")]
struct Recording {
    inner: core::Recording,
    /// The path of each file, and that of its second lens.
    files: Vec<(PathBuf, Option<PathBuf>)>,
}

impl Recording {
    fn read(
        parts: Vec<Part>,
        fps: Option<f64>,
        options: &core::RecordingOptions,
    ) -> core::Result<Self> {
        let (mut files, mut opened) = (Vec::new(), Vec::new());
        for part in parts {
            let (path, frames, second_lens) = match part {
                Part::Path(path) => (path, None, None),
                Part::One((path, frames)) => (path, frames, None),
                Part::Two(part) => part,
            };
            opened.push(core::RecordingPart::open(
                &path,
                second_lens.as_ref(),
                frames,
            )?);
            files.push((path, second_lens));
        }
        Ok(Recording {
            inner: core::Recording::open(&mut opened, fps, options)?,
            files,
        })
    }

    fn files(&self) -> Vec<(&Path, Option<&Path>)> {
        self.files
            .iter()
            .map(|(path, second_lens)| (path.as_path(), second_lens.as_deref()))
            .collect()
    }

    /// The `count` frames from `first`. Without `count`, those to the end of the range. The library checks the range.
    fn frames(&self, first: usize, count: Option<usize>) -> Range<usize> {
        first..count.map_or(self.inner.rotations.len(), |n| first.saturating_add(n))
    }
}

fn recording_options(
    stabilization: Option<&str>,
    rolling_shutter: bool,
    start: Option<f64>,
    end: Option<f64>,
    camera_trim: bool,
    bullet_time_view: bool,
) -> PyResult<core::RecordingOptions> {
    Ok(core::RecordingOptions {
        stabilization: stabilization.map(str::parse).transpose().map_err(to_py)?,
        rolling_shutter,
        start,
        end,
        camera_trim,
        bullet_time_view,
    })
}

#[pymethods]
impl Recording {
    /// Reads the frame times and the motion data of the files. ``fps`` is the frame rate of the video streams
    /// (without it, that of the header of the first file). It releases the GIL.
    #[new]
    #[pyo3(signature = (parts, fps = None, *, stabilization = None, rolling_shutter = true, start = None, end = None, camera_trim = true, bullet_time_view = false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        parts: Vec<Part>,
        fps: Option<f64>,
        stabilization: Option<&str>,
        rolling_shutter: bool,
        start: Option<f64>,
        end: Option<f64>,
        camera_trim: bool,
        bullet_time_view: bool,
    ) -> PyResult<Self> {
        let options = recording_options(
            stabilization,
            rolling_shutter,
            start,
            end,
            camera_trim,
            bullet_time_view,
        )?;
        py.detach(|| guarded(|| Recording::read(parts, fps, &options)))
    }

    /// The async form of the constructor. The event loop does not wait while the files are read.
    #[staticmethod]
    #[pyo3(signature = (parts, fps = None, *, stabilization = None, rolling_shutter = true, start = None, end = None, camera_trim = true, bullet_time_view = false))]
    #[allow(clippy::too_many_arguments)]
    async fn open_async(
        parts: Vec<Part>,
        fps: Option<f64>,
        stabilization: Option<String>,
        rolling_shutter: bool,
        start: Option<f64>,
        end: Option<f64>,
        camera_trim: bool,
        bullet_time_view: bool,
    ) -> PyResult<Recording> {
        let options = recording_options(
            stabilization.as_deref(),
            rolling_shutter,
            start,
            end,
            camera_trim,
            bullet_time_view,
        )?;
        on_worker(move || Recording::read(parts, fps, &options)).await
    }

    /// The frame rate of the output.
    #[getter]
    fn fps(&self) -> f64 {
        self.inner.fps
    }

    /// The lens streams of the first file. The other files have the same. ``None`` if the header of the file does not
    /// have them.
    #[getter]
    fn streams(&self) -> Option<LensStreams> {
        self.inner.streams.as_ref().map(LensStreams::from)
    }

    /// The number of output frames of the whole recording.
    #[getter]
    fn frame_count(&self) -> usize {
        self.inner.frame_count
    }

    /// The number of output frames of each file. If a file has fewer frames, repeat its last frame.
    #[getter]
    fn part_frames(&self) -> Vec<usize> {
        self.inner.part_frames.clone()
    }

    /// Is ``False`` if the frame times in the files are not usable. Each frame of the files is then one output frame.
    #[getter]
    fn file_times(&self) -> bool {
        self.inner.file_times
    }

    /// The first output frame of the range.
    #[getter]
    fn first(&self) -> usize {
        self.inner.first
    }

    /// The number of frames of the range.
    #[getter]
    fn count(&self) -> usize {
        self.inner.rotations.len()
    }

    /// Is ``True`` if the range goes to the end of the recording, and no option or cut asked for its end.
    #[getter]
    fn to_end(&self) -> bool {
        self.inner.to_end
    }

    /// The first and the last frame of the cut of a Bullet Time clip, or ``None``.
    #[getter]
    fn bullet_time_cut(&self) -> Option<(usize, usize)> {
        self.inner.bullet_time_cut
    }

    /// What is not as usual with this recording, for the user.
    #[getter]
    fn notes(&self) -> Vec<String> {
        self.inner.notes.clone()
    }

    /// The highlight marks of the user in all the files, in ms of the output from the start of the recording.
    #[getter]
    fn highlights_ms(&self) -> Vec<f64> {
        self.inner.highlights_ms()
    }

    /// The GPS track of all the files, see ``Insta360File.gps_track``.
    #[pyo3(signature = (smooth = true))]
    fn gps_track(&self, smooth: bool) -> Vec<(u64, f64, f64, f64)> {
        gps_points(&self.inner.gps_track(smooth))
    }

    /// The GPS track of all the files as the text of a GPX file, see ``Insta360File.gpx``.
    #[pyo3(signature = (smooth = true))]
    fn gpx(&self, smooth: bool) -> PyResult<Option<String>> {
        self.inner.gpx(smooth).map_err(to_py)
    }

    /// The arguments of ffmpeg (5.1 or later) that give ``count`` frames from the frame ``first`` of the range to the
    /// stitcher. A recording of more than one file needs one run after the other. It releases the GIL.
    #[pyo3(signature = (first = 0, count = None, *, scaled_lens_size = None, ten_bits = false, hwaccel = None, threads = None, args = Vec::new()))]
    #[allow(clippy::too_many_arguments)]
    fn decoder_args(
        &self,
        py: Python<'_>,
        first: usize,
        count: Option<usize>,
        scaled_lens_size: Option<usize>,
        ten_bits: bool,
        hwaccel: Option<String>,
        threads: Option<u16>,
        args: Vec<String>,
    ) -> PyResult<Vec<DecoderRun>> {
        let options = core::ffmpeg::DecoderArgs {
            scaled_lens_size,
            ten_bits,
            hwaccel,
            threads,
            args,
        };
        let frames = self.frames(first, count);
        py.detach(|| {
            guarded(|| {
                let runs = self.inner.decoder_args(&self.files(), frames, &options)?;
                runs.into_iter()
                    .map(|run| {
                        Ok(DecoderRun {
                            args: arg_strings(run.args)?,
                            frame_count: run.frame_count,
                        })
                    })
                    .collect()
            })
        })
    }

    /// The arguments of ffmpeg (5.1 or later) that make the video ``output`` from the stitched frames on its standard
    /// input. ``width`` is the width of the frames. It releases the GIL.
    #[pyo3(signature = (output, width, *, first = 0, count = None, ten_bits = false, video = Vec::new(), sound_list = None))]
    #[allow(clippy::too_many_arguments)]
    fn encoder_args(
        &self,
        py: Python<'_>,
        output: PathBuf,
        width: usize,
        first: usize,
        count: Option<usize>,
        ten_bits: bool,
        video: Vec<String>,
        sound_list: Option<PathBuf>,
    ) -> PyResult<Vec<String>> {
        // The widths of the video stitcher. The library does not check it here.
        if !width.is_multiple_of(4) || !(4..=16384).contains(&width) {
            return Err(PyValueError::new_err(format!(
                "the output width must be a multiple of 4 and at most 16384, not {width}"
            )));
        }
        let options = core::ffmpeg::EncoderArgs {
            width,
            ten_bits,
            video,
            sound_list: sound_list.as_deref(),
            output: &output,
        };
        let frames = self.frames(first, count);
        py.detach(|| {
            guarded(|| arg_strings(self.inner.encoder_args(&self.files(), frames, &options)?))
        })
    }

    /// The text of the file for the option ``sound_list`` of ``encoder_args``: it joins the sound of the files. It
    /// releases the GIL.
    fn sound_list(&self, py: Python<'_>) -> PyResult<String> {
        py.detach(|| guarded(|| self.inner.sound_list(&self.files())))
    }

    /// The row at which a lens stream of ``lens_width`` x ``lens_height`` goes in a square of ``lens_width`` x
    /// ``lens_width``, or ``None`` for a square stream.
    fn band_offset(&self, lens_width: usize, lens_height: usize) -> PyResult<Option<usize>> {
        core::band_offset(&self.inner.stitcher.trailer, lens_width, lens_height).map_err(to_py)
    }

    /// Makes a live view of the frames of the range, for a player. ``lens_size`` is the size of the lens streams in the
    /// file. It releases the GIL.
    #[pyo3(signature = (lens_size, *, small_copy = false))]
    fn live_view(&self, py: Python<'_>, lens_size: usize, small_copy: bool) -> PyResult<LiveView> {
        let rotations = Arc::clone(&self.inner.rotations);
        py.detach(|| {
            guarded(|| {
                core::LiveView::video(&self.inner.stitcher, rotations, lens_size, small_copy)
            })
        })
        .map(LiveView)
    }
}

/// Gives where the two lens pictures show the directions of a view, to draw a video or a photo on a screen without a
/// stitch of the full sphere.
#[pyclass(frozen, module = "insta360_stitch")]
struct LiveView(core::LiveView);

#[pymethods]
impl LiveView {
    /// The lens positions of frame ``n`` of the range (0 for a photo) for the directions of a view. It releases the GIL.
    fn points<'py>(
        &self,
        py: Python<'py>,
        n: usize,
        directions: PyBuffer<f32>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let directions = directions.to_vec(py)?;
        let points = py.detach(|| guarded(|| self.0.points(n, &directions)))?;
        let bytes: Vec<u8> = points.into_iter().flat_map(f32::to_ne_bytes).collect();
        Ok(PyBytes::new(py, &bytes))
    }
}

/// Stitches the frames of a video. Push the decoded frames in order and take the stitched frames in the same order.
#[pyclass(frozen, module = "insta360_stitch")]
struct VideoStitcher {
    native: Native<core::VideoStitcher>,
    /// The size of an output frame.
    #[pyo3(get)]
    width: usize,
    #[pyo3(get)]
    height: usize,
    /// The number of bytes of an input frame.
    #[pyo3(get)]
    input_frame_bytes: usize,
    /// The number of bytes of an output frame.
    #[pyo3(get)]
    output_frame_bytes: usize,
    /// The name of the GPU that stitches the frames, or ``None`` when the processor stitches them.
    #[pyo3(get)]
    gpu: Option<String>,
    /// Why the processor stitches the frames, or ``None`` when a GPU stitches them.
    #[pyo3(get)]
    gpu_reason: Option<String>,
}

#[pymethods]
impl VideoStitcher {
    /// A stitcher for the frames of the range of ``recording``. ``lens_size`` is the size of the lens streams in the
    /// file. The start of the GPU can take seconds; it releases the GIL.
    #[new]
    #[pyo3(signature = (recording, lens_size, *, width = None, scaled_lens_size = None, small_copy = false, ten_bits = false, seam_flow = true, color_fusion = true, seam_model = None, seam_mix = false, gpu = "auto"))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        recording: &Recording,
        lens_size: usize,
        width: Option<usize>,
        scaled_lens_size: Option<usize>,
        small_copy: bool,
        ten_bits: bool,
        seam_flow: bool,
        color_fusion: bool,
        seam_model: Option<PathBuf>,
        seam_mix: bool,
        gpu: &str,
    ) -> PyResult<Self> {
        let options = core::VideoStitcherOptions {
            seam_flow,
            color_fusion,
            gpu: gpu_mode(gpu)?,
        };
        let video = py.detach(|| {
            guarded(|| {
                let frames = core::FrameOptions {
                    width,
                    scaled_lens_size,
                    small_copy,
                    ten_bits,
                    seam_model: seam_model.map(core::SeamModel::named).transpose()?,
                    seam_mix,
                };
                let frames = recording
                    .inner
                    .stitcher
                    .frame_stitcher_with(lens_size, &frames)?;
                let rotations = Arc::clone(&recording.inner.rotations);
                Ok(core::VideoStitcher::new(frames, rotations, &options))
            })
        })?;
        let frames = video.frames();
        Ok(VideoStitcher {
            width: frames.width(),
            height: frames.height(),
            input_frame_bytes: frames.input_frame_bytes(),
            output_frame_bytes: frames.output_frame_bytes(),
            gpu: video.gpu().map(str::to_string),
            gpu_reason: video.gpu_reason().map(str::to_string),
            native: Native::new("video stitcher", video),
        })
    }

    /// Adds the next frame. It gives the next stitched frame when one is ready, else ``None``. It releases the GIL.
    fn push<'py>(
        &self,
        py: Python<'py>,
        frame: PyBuffer<u8>,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        self.native
            .step(py, Some(frame), |video, frame| video.push(frame.to_vec()))
    }

    /// The async form of ``push``. See ``Denoiser.push_async`` for the copy at the end.
    async fn push_async(&self, frame: PyBuffer<u8>) -> PyResult<Option<Py<PyBytes>>> {
        self.native
            .step_async(Some(frame), |video, frame| video.push(frame.to_vec()))
            .await
    }

    /// Gives the next stitched frame after the last frame has been pushed, or ``None`` when there is none.
    fn finish<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyBytes>>> {
        self.native.step(py, None, |video, _| video.finish())
    }

    /// The async form of ``finish``.
    async fn finish_async(&self) -> PyResult<Option<Py<PyBytes>>> {
        self.native
            .step_async(None, |video, _| video.finish())
            .await
    }

    /// Stitches frame ``n`` of the range at once, for a jump. It does not change the sequence of ``push``.
    fn frame<'py>(
        &self,
        py: Python<'py>,
        n: usize,
        frame: PyBuffer<u8>,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        self.native.step(py, Some(frame), |video, frame| {
            video.frame(n, frame).map(Some)
        })
    }

    /// The async form of ``frame``.
    async fn frame_async(&self, n: usize, frame: PyBuffer<u8>) -> PyResult<Option<Py<PyBytes>>> {
        self.native
            .step_async(Some(frame), move |video, frame| {
                video.frame(n, frame).map(Some)
            })
            .await
    }

    /// Starts the sequence again: the next ``push`` is frame ``n`` of the range.
    fn seek(&self, py: Python<'_>, n: usize) -> PyResult<()> {
        let seek = |video: &mut core::VideoStitcher, _: &[u8]| {
            video.seek(n);
            Ok(None)
        };
        self.native.step(py, None, seek).map(drop)
    }
}

/// Copies the MP4 file at ``input`` to ``output`` and adds the 360 video metadata (Spherical Video V1 and V2).
/// It also moves the ``moov`` box to the start, the same as ffmpeg ``-movflags +faststart``.
/// Give ffmpeg an output without ``+faststart``, then use this function. ``output`` must be a different file.
/// The function writes a temporary file next to ``output`` and renames it. Thus, after an error, ``output`` did not change.
/// It refuses a fragmented MP4 file. It also refuses a file a little smaller than 4 GB with 32-bit data offsets.
#[pyfunction]
fn add_spherical_metadata(py: Python<'_>, input: PathBuf, output: PathBuf) -> PyResult<()> {
    py.detach(|| guarded(|| core::write_spherical_mp4_file(&input, &output)))
}

/// The async form of ``add_spherical_metadata``. The event loop does not wait while the file is copied.
#[pyfunction]
async fn add_spherical_metadata_async(input: PathBuf, output: PathBuf) -> PyResult<()> {
    on_worker(move || core::write_spherical_mp4_file(&input, &output)).await
}

/// Groups the files of camera folders by their names, without a look into the files. Each group is one recording or one
/// shot.
#[pyfunction]
fn group_files(py: Python<'_>, paths: Vec<PathBuf>) -> Vec<Vec<CameraFile>> {
    let camera_file = |file: core::CameraFile| CameraFile {
        path: file.path,
        second_lens: file.second_lens,
        small_copy: file.small_copy,
    };
    py.detach(|| {
        let groups = core::group_files(&paths).into_iter();
        groups
            .map(|group| group.into_iter().map(camera_file).collect())
            .collect()
    })
}

/// Reads the size, the frame rate and the number of frames of the lens streams from the header of the video file at
/// ``path``. ``second_lens`` is the file with lens 1, when each lens has its own file. It releases the GIL.
#[pyfunction]
#[pyo3(signature = (path, second_lens = None))]
fn lens_streams(
    py: Python<'_>,
    path: PathBuf,
    second_lens: Option<PathBuf>,
) -> PyResult<LensStreams> {
    let open = |path: PathBuf| core::open_file(path).map(BufReader::new);
    py.detach(|| {
        guarded(|| {
            let mut second_lens = second_lens.map(open).transpose()?;
            let streams = core::lens_streams(&mut open(path)?, second_lens.as_mut())?;
            Ok(LensStreams::from(&streams))
        })
    })
}

/// Adds the metadata to the JPEG file ``jpeg`` of a stitched photo, without a new encode: the packet that makes other
/// programs show it in 360 degrees, and the EXIF data of the photo of the camera at ``source_path``. It releases the GIL.
#[pyfunction]
fn add_photo_metadata<'py>(
    py: Python<'py>,
    jpeg: PyBuffer<u8>,
    source_path: PathBuf,
) -> PyResult<Bound<'py, PyBytes>> {
    if !jpeg.is_c_contiguous() {
        return Err(PyValueError::new_err("jpeg must be a C-contiguous buffer"));
    }
    let jpeg = bytes_of(&jpeg);
    let out = py.detach(|| {
        guarded(|| core::add_photo_metadata(jpeg, BufReader::new(core::open_file(&source_path)?)))
    })?;
    Ok(PyBytes::new(py, &out))
}

/// The directions of a view for ``LiveView.points``, as an ``array("f")``: a mesh of ``columns`` x ``rows`` corners over
/// the screen. It releases the GIL.
#[pyfunction]
fn view_directions(
    py: Python<'_>,
    yaw: f64,
    pitch: f64,
    fov: f64,
    aspect: f64,
    columns: usize,
    rows: usize,
) -> PyResult<Bound<'_, PyAny>> {
    let bytes: Vec<u8> = py.detach(|| {
        guarded(|| {
            let directions = core::view_directions(yaw, pitch, fov, aspect, columns, rows)?;
            Ok(directions.into_iter().flat_map(f32::to_ne_bytes).collect())
        })
    })?;
    py.import("array")?
        .call_method1("array", ("f", PyBytes::new(py, &bytes)))
}

/// Gives the UTC offset of the camera in minutes, from the camera clock and the same time in UTC.
/// It gives ``None`` if the difference is not a real time zone. In that condition, the camera clock is wrong.
#[pyfunction]
fn camera_utc_offset_minutes(local_time: &str, utc_unix_seconds: i64) -> Option<i32> {
    core::camera_utc_offset_minutes(local_time, utc_unix_seconds)
}

#[pymodule(gil_used = false)]
#[pyo3(name = "insta360_stitch")]
fn python_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Insta360File>()?;
    m.add_class::<Denoiser>()?;
    m.add_class::<Defringer>()?;
    m.add_class::<Recording>()?;
    m.add_class::<VideoStitcher>()?;
    m.add_class::<LiveView>()?;
    m.add_class::<CameraFile>()?;
    m.add_class::<LensStreams>()?;
    m.add_class::<DecoderRun>()?;
    m.add_function(wrap_pyfunction!(group_files, m)?)?;
    m.add_function(wrap_pyfunction!(lens_streams, m)?)?;
    m.add_function(wrap_pyfunction!(add_photo_metadata, m)?)?;
    m.add_function(wrap_pyfunction!(view_directions, m)?)?;
    m.add_function(wrap_pyfunction!(camera_utc_offset_minutes, m)?)?;
    m.add_function(wrap_pyfunction!(add_spherical_metadata, m)?)?;
    m.add_function(wrap_pyfunction!(add_spherical_metadata_async, m)?)?;
    m.add("FFMPEG_FILTER", core::FFMPEG_FILTER)?;
    m.add("UnsupportedError", m.py().get_type::<UnsupportedError>())?;
    Ok(())
}
