//! The Python bindings. A trailer read reads only the records that it needs.
//! Each heavy operation has a sync form, which releases the GIL, and an async form.
//! The async form is a native coroutine: it runs the work on a different thread, thus the event loop does not wait.

use std::io::BufReader;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ::insta360_stitch as core;
use pyo3::buffer::PyBuffer;
use pyo3::create_exception;
use pyo3::exceptions::{PyOSError, PyRuntimeError, PyValueError};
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
        let track = self.stitcher.trailer.gps_track(smooth);
        track
            .iter()
            .map(|fix| (fix.time_ms(), fix.latitude, fix.longitude, fix.altitude_m))
            .collect()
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

impl Busy {
    fn acquire(flag: &Arc<AtomicBool>, filter: &str) -> PyResult<Busy> {
        if flag.swap(true, Ordering::AcqRel) {
            return Err(PyValueError::new_err(format!(
                "the previous call of the {filter} has not finished; await each call"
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

/// Pushes `frame` (or finishes, for `None`). Gives the filtered frame if one is ready.
fn denoise_step(
    denoiser: &Mutex<core::Denoiser>,
    frame: Option<&[u8]>,
) -> core::Result<Option<Vec<u8>>> {
    let mut denoiser = denoiser.lock().map_err(|_| {
        core::Error::InvalidArgument("the denoiser stopped after an internal error".into())
    })?;
    denoiser.step(frame)
}

/// The block denoise of a stitched video. Push the frames in order and take the filtered frames in the same order.
/// A frame is planar YUV 4:2:0 with 8 bit samples: ``width x height`` bytes of Y, then U, then V.
#[pyclass(frozen, module = "insta360_stitch")]
struct Denoiser {
    inner: Arc<Mutex<core::Denoiser>>,
    busy: Arc<AtomicBool>,
    frame_bytes: usize,
    gpu: Option<String>,
    gpu_reason: Option<String>,
}

#[pymethods]
impl Denoiser {
    /// A denoise for frames of ``width`` x ``height`` pixels (even, at least 64). ``strength`` multiplies the knee and
    /// the limit of the filter. ``settings`` (from ``Insta360File.denoise_settings``) is the setting of Studio;
    /// without it, a fixed setting near Studio for a normal 8K video.
    #[new]
    #[pyo3(signature = (width, height, strength = 1.0, settings = None, *, gpu = "auto"))]
    fn new(
        py: Python<'_>,
        width: usize,
        height: usize,
        strength: f32,
        settings: Option<(f32, i32)>,
        gpu: &str,
    ) -> PyResult<Self> {
        let settings = settings.map(|(knee, limit)| core::DenoiseSettings { knee, limit });
        let gpu = gpu_mode(gpu)?;
        // The start of the GPU can take seconds: other threads run meanwhile.
        let denoiser = py.detach(|| {
            guarded(|| core::Denoiser::with_gpu(width, height, strength, settings, gpu))
        })?;
        Ok(Denoiser {
            frame_bytes: denoiser.frame_bytes(),
            gpu: denoiser.gpu().map(str::to_string),
            gpu_reason: denoiser.gpu_reason().map(str::to_string),
            inner: Arc::new(Mutex::new(denoiser)),
            busy: Arc::new(AtomicBool::new(false)),
        })
    }

    /// The number of bytes of a frame: ``width * height * 3 // 2``.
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
        check_contiguous(&frame)?;
        let _busy = Busy::acquire(&self.busy, "denoiser")?;
        let frame = bytes_of(&frame);
        let out = py.detach(|| guarded(|| denoise_step(&self.inner, Some(frame))))?;
        Ok(out.map(|out| PyBytes::new(py, &out)))
    }

    /// The async form of ``push``. The event loop does not wait while the frame is filtered. At the end, the copy of
    /// the frame into Python stops it (approximately 17 ms for a frame of 7680 x 3840).
    /// Await each call before the next: a call during another call raises ``ValueError``.
    async fn push_async(&self, frame: PyBuffer<u8>) -> PyResult<Option<Py<PyBytes>>> {
        check_contiguous(&frame)?;
        let busy = Busy::acquire(&self.busy, "denoiser")?;
        let inner = Arc::clone(&self.inner);
        let out = on_worker(move || {
            let _busy = busy;
            denoise_step(&inner, Some(bytes_of(&frame)))
        })
        .await?;
        Ok(Python::attach(|py| {
            out.map(|out| PyBytes::new(py, &out).unbind())
        }))
    }

    /// Gives the next filtered frame after the last frame has been pushed, or ``None`` when there is none.
    /// Call it until it gives ``None``. It releases the GIL.
    fn finish<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let _busy = Busy::acquire(&self.busy, "denoiser")?;
        let out = py.detach(|| guarded(|| denoise_step(&self.inner, None)))?;
        Ok(out.map(|out| PyBytes::new(py, &out)))
    }

    /// The async form of ``finish``. See ``push_async`` for the copy at the end.
    async fn finish_async(&self) -> PyResult<Option<Py<PyBytes>>> {
        let busy = Busy::acquire(&self.busy, "denoiser")?;
        let inner = Arc::clone(&self.inner);
        let out = on_worker(move || {
            let _busy = busy;
            denoise_step(&inner, None)
        })
        .await?;
        Ok(Python::attach(|py| {
            out.map(|out| PyBytes::new(py, &out).unbind())
        }))
    }
}

/// Filters a copy of `frame`.
fn defringed(filter: &Mutex<core::Defringer>, frame: &[u8]) -> core::Result<Vec<u8>> {
    let mut filter = filter.lock().map_err(|_| {
        core::Error::InvalidArgument("the fringe filter stopped after an internal error".into())
    })?;
    let mut frame = frame.to_vec();
    filter.apply(&mut frame)?;
    Ok(frame)
}

/// The filter for the purple fringes of a stitched video. Give it the frames in order, after the denoise.
/// A frame is planar YUV 4:2:0: ``width x height`` samples of Y, then U, then V.
#[pyclass(frozen, module = "insta360_stitch")]
struct Defringer {
    inner: Arc<Mutex<core::Defringer>>,
    busy: Arc<AtomicBool>,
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
            inner: Arc::new(Mutex::new(filter)),
            busy: Arc::new(AtomicBool::new(false)),
        })
    }

    /// The number of bytes of a frame.
    #[getter]
    fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// Gives the next frame without its purple fringes. Only the colour (U and V) changes. It releases the GIL.
    fn apply<'py>(&self, py: Python<'py>, frame: PyBuffer<u8>) -> PyResult<Bound<'py, PyBytes>> {
        check_contiguous(&frame)?;
        let _busy = Busy::acquire(&self.busy, "fringe filter")?;
        let frame = bytes_of(&frame);
        let out = py.detach(|| guarded(|| defringed(&self.inner, frame)))?;
        Ok(PyBytes::new(py, &out))
    }

    /// The async form of ``apply``. See ``Denoiser.push_async`` for the copy at the end.
    /// Await each call before the next: a call during another call raises ``ValueError``.
    async fn apply_async(&self, frame: PyBuffer<u8>) -> PyResult<Py<PyBytes>> {
        check_contiguous(&frame)?;
        let busy = Busy::acquire(&self.busy, "fringe filter")?;
        let inner = Arc::clone(&self.inner);
        let out = on_worker(move || {
            let _busy = busy;
            defringed(&inner, bytes_of(&frame))
        })
        .await?;
        Ok(Python::attach(|py| PyBytes::new(py, &out).unbind()))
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
    m.add_function(wrap_pyfunction!(camera_utc_offset_minutes, m)?)?;
    m.add_function(wrap_pyfunction!(add_spherical_metadata, m)?)?;
    m.add_function(wrap_pyfunction!(add_spherical_metadata_async, m)?)?;
    m.add("FFMPEG_FILTER", core::FFMPEG_FILTER)?;
    m.add("UnsupportedError", m.py().get_type::<UnsupportedError>())?;
    Ok(())
}
