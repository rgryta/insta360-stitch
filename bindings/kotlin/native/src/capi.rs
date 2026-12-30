//! The C API, for iOS (Kotlin/Native cinterop). `include/insta360_stitch.h` declares it.
//!
//! Each fallible function returns a status (`I360_OK` or an error code) and writes the error message to `*error`.
//! Free the message with `i360_string_free`. A null pointer or a string that is not UTF-8 is `I360_INVALID_ARGUMENT`.

use std::ffi::{c_char, CStr, CString};
use std::sync::LazyLock;

use crate::{
    add_spherical_metadata, core, gps_values, guarded, invalid, photo_band, size,
    video::{self, live_points, seconds, Part, RecordingHandle, VideoArgs, VideoHandle},
    DefringeHandle, Failure, Handle,
};

pub const I360_OK: i32 = 0;
pub const I360_UNSUPPORTED: i32 = 1;
pub const I360_IO: i32 = 2;
pub const I360_INVALID_ARGUMENT: i32 = 3;
pub const I360_PANIC: i32 = 4;

/// Bytes that Rust allocated. Free them with `i360_buffer_free`.
#[repr(C)]
pub struct I360Buffer {
    pub data: *mut u8,
    pub len: usize,
    pub width: u32,
    pub height: u32,
}

/// The remap planes. Free them with `i360_video_maps_free`.
#[repr(C)]
pub struct I360VideoMaps {
    pub width: u32,
    pub height: u32,
    pub x0: I360Buffer,
    pub y0: I360Buffer,
    pub x1: I360Buffer,
    pub y1: I360Buffer,
    pub mask: I360Buffer,
}

fn buffer(bytes: Vec<u8>, width: u32, height: u32) -> I360Buffer {
    let bytes = Box::into_raw(bytes.into_boxed_slice());
    I360Buffer {
        len: bytes.len(),
        data: bytes.cast(),
        width,
        height,
    }
}

/// Writes the error to `*error` (if `error` is not null) and gives the status.
fn status(result: Result<(), Failure>, error: *mut *mut c_char) -> i32 {
    let (code, message) = match result {
        Ok(()) => return I360_OK,
        Err(Failure::Core(error @ core::Error::Unsupported(_))) => {
            (I360_UNSUPPORTED, error.to_string())
        }
        Err(Failure::Core(error @ core::Error::Io(_))) => (I360_IO, error.to_string()),
        Err(Failure::Core(error @ core::Error::InvalidArgument(_))) => {
            (I360_INVALID_ARGUMENT, error.to_string())
        }
        Err(Failure::Panic) => (I360_PANIC, "internal error: the stitcher panicked".into()),
    };
    if !error.is_null() {
        // SAFETY: the caller gives a valid pointer to a `char *`.
        unsafe { *error = string(message) };
    }
    code
}

fn string(value: impl Into<String>) -> *mut c_char {
    // An interior NUL cannot come from the library. If it does, the caller gets an empty string.
    CString::new(value.into()).unwrap_or_default().into_raw()
}

/// Reads a C string argument.
///
/// # Safety
/// `value` is null or a valid NUL-terminated string that lives during the call.
unsafe fn str_arg<'a>(value: *const c_char, name: &str) -> Result<&'a str, Failure> {
    if value.is_null() {
        return Err(invalid(format!("{name} is null")));
    }
    // SAFETY: as the function contract says.
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map_err(|_| invalid(format!("{name} is not UTF-8")))
}

/// # Safety
/// `data` is null, or it points to `len` bytes that live during the call.
unsafe fn bytes<'a>(data: *const u8, len: usize) -> Result<&'a [u8], Failure> {
    match data.is_null() {
        true if len == 0 => Ok(&[]),
        true => Err(invalid("a buffer is null")),
        // SAFETY: as the function contract says.
        false => Ok(unsafe { std::slice::from_raw_parts(data, len) }),
    }
}

/// # Safety
/// As for `bytes`, and no other reference to the bytes exists during the call.
unsafe fn bytes_mut<'a>(data: *mut u8, len: usize) -> Result<&'a mut [u8], Failure> {
    match data.is_null() {
        true if len == 0 => Ok(&mut []),
        true => Err(invalid("a buffer is null")),
        // SAFETY: as the function contract says.
        false => Ok(unsafe { std::slice::from_raw_parts_mut(data, len) }),
    }
}

/// # Safety
/// `file` is null or a pointer from `i360_open` that is not freed.
unsafe fn file_arg<'a>(file: *const Handle) -> Result<&'a Handle, Failure> {
    // SAFETY: as the function contract says.
    unsafe { file.as_ref() }.ok_or_else(|| invalid("the file is null"))
}

/// # Safety
/// `path` is a NUL-terminated UTF-8 string. `out` is a valid pointer. `error` is null or a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_open(
    path: *const c_char,
    out: *mut *mut Handle,
    error: *mut *mut c_char,
) -> i32 {
    // NULL first: after a failure, the caller never sees an old or random pointer as a file.
    if !out.is_null() {
        // SAFETY: `out` is not null and valid.
        unsafe { *out = std::ptr::null_mut() };
    }
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: as the function contract says.
            let handle = Handle::open(
                unsafe { str_arg(path, "path") }?.to_owned(),
                core::GpuMode::Auto,
            )?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = Box::into_raw(Box::new(handle)) };
            Ok(())
        }),
        error,
    )
}

/// # Safety
/// `file` is null or a pointer from `i360_open`. Free it one time, after all other calls on it are complete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_free(file: *mut Handle) {
    if !file.is_null() {
        // SAFETY: as the function contract says.
        drop(unsafe { Box::from_raw(file) });
    }
}

/// Gives a string to free with `i360_string_free`, or null.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_unsupported_reason(file: *const Handle) -> *mut c_char {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }
        .ok()
        .and_then(|file| file.unsupported_reason())
        .map_or(std::ptr::null_mut(), string)
}

/// Gives a string to free with `i360_string_free`, or null.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_local_time(file: *const Handle) -> *mut c_char {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }
        .ok()
        .and_then(|file| file.local_time())
        .map_or(std::ptr::null_mut(), string)
}

/// Gives a string to free with `i360_string_free`, or null.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_camera(file: *const Handle) -> *mut c_char {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }
        .ok()
        .and_then(|file| file.camera())
        .map_or(std::ptr::null_mut(), string)
}

/// Gives a string to free with `i360_string_free`, or null.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_mode(file: *const Handle) -> *mut c_char {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }
        .ok()
        .and_then(|file| file.recording_mode())
        .map_or(std::ptr::null_mut(), string)
}

/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_offset_state(file: *const Handle) -> i32 {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.map_or(0, |file| file.offset_state())
}

/// Gives true for a PUREVIDEO (night) recording, else false.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_is_pure_video(file: *const Handle) -> bool {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.is_ok_and(|file| file.is_pure_video())
}

/// Gives true when Insta360 Studio denoises this video, else false (also for a bad pointer). Studio does not denoise
/// a video that the camera chip already filtered in time (`mctf_process_type` 2).
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_studio_denoises(file: *const Handle) -> bool {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.is_ok_and(|file| file.studio_denoises())
}

/// Gives true when Insta360 Studio removes the purple fringes of this video, else false.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_studio_defringes(file: *const Handle) -> bool {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.is_ok_and(|file| file.stitcher.trailer.studio_defringes())
}

/// Gives true for a TimeShift (hyperlapse) recording, else false.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_is_time_shift(file: *const Handle) -> bool {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.is_ok_and(|file| file.stitcher.trailer.is_time_shift())
}

/// Gives true for a Bullet Time recording, else false.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_is_bullet_time(file: *const Handle) -> bool {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.is_ok_and(|file| file.stitcher.trailer.is_bullet_time())
}

/// Writes the first `len` of `values` to `out` and gives the number of values.
///
/// # Safety
/// `out` is null, or it has space for `len` values.
unsafe fn write_values<T: Copy>(values: &[T], out: *mut T, len: usize) -> usize {
    if !out.is_null() {
        // SAFETY: as the function contract says, and `values` does not overlap with memory of the caller.
        unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), out, len.min(values.len())) };
    }
    values.len()
}

/// Writes the highlight marks (ms from the first frame) to `out`, at most `len`, and gives their number. A null `out`
/// only gives the number.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed. `out` is null, or it has space for `len` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_highlights_ms(
    file: *const Handle,
    out: *mut f64,
    len: usize,
) -> usize {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.map_or(0, |file| {
        // SAFETY: as the function contract says.
        unsafe { write_values(&file.stitcher.trailer.highlights_ms(), out, len) }
    })
}

/// Writes the GPS track to `out`: 4 values for each point (the UTC time in ms, the latitude, the longitude and the
/// altitude in m). `out`, `len` and the result are as for `i360_highlights_ms`.
///
/// # Safety
/// As for `i360_highlights_ms`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_gps_track(
    file: *const Handle,
    smooth: bool,
    out: *mut f64,
    len: usize,
) -> usize {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.map_or(0, |file| {
        // SAFETY: as the function contract says.
        unsafe { write_values(&file.gps_track(smooth), out, len) }
    })
}

/// Writes the text that `make` gives to `*out`, or null.
///
/// # Safety
/// `out` is null or a valid pointer. `error` is null or valid.
unsafe fn write_string(
    out: *mut *mut c_char,
    error: *mut *mut c_char,
    make: impl FnOnce() -> Result<Option<String>, Failure>,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            let text = make()?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = text.map_or(std::ptr::null_mut(), string) };
            Ok(())
        }),
        error,
    )
}

/// Writes the text of a GPX file to `*out`, or null for a file without GPS data. Free it with `i360_string_free`.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_gpx(
    file: *const Handle,
    smooth: bool,
    out: *mut *mut c_char,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe { write_string(out, error, || file_arg(file)?.gpx(smooth)) }
}

/// Gives the ISO that was set by hand, or 0 for auto exposure (or an invalid `file`).
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_iso(file: *const Handle) -> u32 {
    // SAFETY: as the function contract says.
    unsafe { file_arg(file) }.map_or(0, |file| file.iso() as u32)
}

/// Writes the preview size and gives true, or gives false if the trailer has no preview.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed. `width` and `height` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_preview_size(
    file: *const Handle,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    // SAFETY: as the function contract says.
    match unsafe { file_arg(file) }
        .ok()
        .and_then(|file| file.preview_size())
    {
        Some((w, h)) if !width.is_null() && !height.is_null() => {
            // SAFETY: both pointers are not null and valid.
            unsafe { (*width, *height) = (w, h) };
            true
        }
        _ => false,
    }
}

/// Writes the bytes that `make` gives into `*out`, with their width and height.
///
/// # Safety
/// `out` is null or a valid pointer. `error` is null or valid.
unsafe fn write_buffer(
    out: *mut I360Buffer,
    error: *mut *mut c_char,
    make: impl FnOnce() -> Result<(u32, u32, Vec<u8>), Failure>,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            let (width, height, bytes) = make()?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = buffer(bytes, width, height) };
            Ok(())
        }),
        error,
    )
}

/// Writes the RGB preview into `*out`. Free it with `i360_buffer_free`.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_preview(
    file: *const Handle,
    out: *mut I360Buffer,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe { write_buffer(out, error, || file_arg(file)?.preview()) }
}

/// Adds the metadata of the photo of the camera at `source` to the JPEG file `jpeg` of a stitched photo, and writes the new
/// file into `*out`, without a width and a height. Free it with `i360_buffer_free`.
///
/// # Safety
/// `jpeg` has `len` bytes. `source` is a NUL-terminated string. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_add_photo_metadata(
    jpeg: *const u8,
    len: usize,
    source: *const c_char,
    out: *mut I360Buffer,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe {
        write_buffer(out, error, || {
            let photo = video::add_photo_metadata(bytes(jpeg, len)?, str_arg(source, "source")?)?;
            Ok((0, 0, photo))
        })
    }
}

/// Writes the directions of a view into `*out`, see `core::view_directions`: 3 `float` values for each corner, with
/// `columns` and `rows` as the width and the height. Free it with `i360_buffer_free`.
///
/// # Safety
/// `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn i360_view_directions(
    yaw: f64,
    pitch: f64,
    fov: f64,
    aspect: f64,
    columns: i32,
    rows: i32,
    out: *mut I360Buffer,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe {
        write_buffer(out, error, || {
            let mesh = video::view_directions(yaw, pitch, fov, aspect, columns, rows)?;
            let bytes = mesh.iter().flat_map(|value| value.to_ne_bytes()).collect();
            Ok((columns as u32, rows as u32, bytes))
        })
    }
}

/// Groups the `count` files `paths` by their names. Writes 4 values to `out` for each file of a group, see
/// `video::group_files`, and the number of values to `*len`.
///
/// # Safety
/// `paths` has `count` elements with valid strings. `out` has space for `4 * count` values. `len` is valid. `error` is
/// null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_group_files(
    paths: *const *const c_char,
    count: usize,
    out: *mut i32,
    len: *mut usize,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            if len.is_null() || (count > 0 && (paths.is_null() || out.is_null())) {
                return Err(invalid("paths, out or len is null"));
            }
            // SAFETY: as the function contract says.
            let paths = (0..count)
                .map(|i| unsafe { str_arg(*paths.add(i), "a path") })
                .collect::<Result<Vec<_>, _>>()?;
            // Each file is in the result one time or not at all.
            // SAFETY: as the function contract says.
            unsafe { *len = write_values(&video::group_files(&paths), out, 4 * count) };
            Ok(())
        }),
        error,
    )
}

/// Reads the lens streams from the header of a video, and writes the 11 values of `video::lens_streams` to `out`.
/// `second_lens` is null, or the file with lens 1.
///
/// # Safety
/// `path` and `second_lens` are NUL-terminated strings. `out` has space for 11 values. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_lens_streams(
    path: *const c_char,
    second_lens: *const c_char,
    out: *mut f64,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: as the function contract says.
            unsafe {
                let second_lens = optional_str_arg(second_lens, "second_lens")?;
                let streams = video::lens_streams(str_arg(path, "path")?, second_lens)?;
                write_values(&streams, out, streams.len());
            }
            Ok(())
        }),
        error,
    )
}

/// Stitches the rows `first_row` to `first_row + rows - 1` of the photo `raw` into `out` (`rows * width * channels`
/// bytes), without a copy.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed. `raw` has `raw_len` bytes and `out` has `out_len` bytes.
/// `error` is null or valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn i360_stitch_into(
    file: *const Handle,
    raw: *const u8,
    raw_len: usize,
    width: i32,
    height: i32,
    channels: i32,
    first_row: i32,
    rows: i32,
    out: *mut u8,
    out_len: usize,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            // SAFETY: as the function contract says.
            let file = unsafe { file_arg(file) }?;
            // SAFETY: as the function contract says. A null pointer is an empty buffer if its length is 0.
            let (raw, out) = unsafe { (bytes(raw, raw_len)?, bytes_mut(out, out_len)?) };
            let (source, band) = photo_band(raw, width, height, channels, first_row, rows)?;
            file.stitch_into(&source, band, out)
        }),
        error,
    )
}

/// Merges the `count` photos of an HDR bracket (RGB) and stitches the result into `*out`. The photo i is `raws[i]` with
/// `raw_lens[i]` bytes. Free the result with `i360_buffer_free`.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed. `raws` and `raw_lens` have `count` elements, and each photo has
/// its number of bytes. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn i360_stitch_bracket(
    file: *const Handle,
    raws: *const *const u8,
    raw_lens: *const usize,
    count: i32,
    width: i32,
    height: i32,
    out: *mut I360Buffer,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            let count = size(count, "count")?;
            if out.is_null() || (count > 0 && (raws.is_null() || raw_lens.is_null())) {
                return Err(invalid("raws, raw_lens or out is null"));
            }
            // SAFETY: as the function contract says.
            let photos = (0..count)
                .map(|i| unsafe { bytes(*raws.add(i), *raw_lens.add(i)) }.map(Into::into))
                .collect::<Result<Vec<_>, _>>()?;
            // SAFETY: as the function contract says.
            let photo = unsafe { file_arg(file) }?.stitch_bracket(photos, width, height)?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = buffer(photo, width as u32, height as u32) };
            Ok(())
        }),
        error,
    )
}

/// Writes a new fringe filter to `*out`. After a failure, `*out` is null.
///
/// # Safety
/// `out` is a valid pointer. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_defringer_new(
    width: i32,
    height: i32,
    ten_bits: bool,
    out: *mut *mut DefringeHandle,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: `out` is not null and valid.
            unsafe { *out = std::ptr::null_mut() };
            let filter = DefringeHandle::new(width, height, ten_bits)?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = Box::into_raw(Box::new(filter)) };
            Ok(())
        }),
        error,
    )
}

/// # Safety
/// `filter` is null or a pointer from `i360_defringer_new`. Free it one time, after all other calls on it are complete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_defringer_free(filter: *mut DefringeHandle) {
    if !filter.is_null() {
        // SAFETY: as the function contract says.
        drop(unsafe { Box::from_raw(filter) });
    }
}

/// Filters the next frame in its buffer.
///
/// # Safety
/// `filter` is a pointer from `i360_defringer_new` that is not freed. `frame` has `len` bytes. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_defringer_apply(
    filter: *const DefringeHandle,
    frame: *mut u8,
    len: usize,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            // SAFETY: as the function contract says.
            let filter = unsafe { filter.as_ref() }.ok_or_else(|| invalid("the filter is null"))?;
            // SAFETY: as the function contract says.
            filter.apply(unsafe { bytes_mut(frame, len) }?)
        }),
        error,
    )
}

/// A file of a recording. `frame_count` is -1 for that of the header of the file. `second_lens` is null when the file has
/// the two lenses.
#[repr(C)]
pub struct I360RecordingPart {
    pub path: *const c_char,
    pub frame_count: i32,
    pub second_lens: *const c_char,
}

/// The options of a recording. `stabilization` is `lock`, `follow`, `off` or null (the default of Studio). `start` and
/// `end` are NaN for no value.
#[repr(C)]
pub struct I360RecordingOptions {
    pub stabilization: *const c_char,
    pub start: f64,
    pub end: f64,
    pub rolling_shutter: bool,
    pub camera_trim: bool,
    pub bullet_time_view: bool,
}

/// The options of a video stitcher. `width` and `scaled_lens_size` are -1 for no value, `seam_model` can be null.
#[repr(C)]
pub struct I360VideoOptions {
    pub seam_model: *const c_char,
    pub width: i32,
    pub scaled_lens_size: i32,
    pub small_copy: bool,
    pub ten_bits: bool,
    pub seam_flow: bool,
    pub color_fusion: bool,
    pub seam_mix: bool,
}

/// Reads an optional C string argument.
///
/// # Safety
/// As for `str_arg`.
unsafe fn optional_str_arg<'a>(
    value: *const c_char,
    name: &str,
) -> Result<Option<&'a str>, Failure> {
    // SAFETY: as the function contract says.
    (!value.is_null())
        .then(|| unsafe { str_arg(value, name) })
        .transpose()
}

/// Reads the `count` files of a recording and writes the recording to `*out`. After a failure, `*out` is null. `fps` is NaN
/// for the frame rate of the first file.
///
/// # Safety
/// `parts` has `count` elements with valid strings. `options` and `out` are valid pointers. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_open(
    parts: *const I360RecordingPart,
    count: usize,
    fps: f64,
    options: *const I360RecordingOptions,
    out: *mut *mut RecordingHandle,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: `out` is not null and valid.
            unsafe { *out = std::ptr::null_mut() };
            // SAFETY: as the function contract says.
            let options = unsafe { options.as_ref() }.ok_or_else(|| invalid("options is null"))?;
            let parts = match parts.is_null() {
                true if count == 0 => &[],
                true => return Err(invalid("parts is null")),
                // SAFETY: as the function contract says.
                false => unsafe { std::slice::from_raw_parts(parts, count) },
            };
            let mut files: Vec<Part> = Vec::new();
            for part in parts {
                // SAFETY: as the function contract says.
                let (path, second_lens) = unsafe {
                    (
                        str_arg(part.path, "path")?,
                        optional_str_arg(part.second_lens, "second_lens")?,
                    )
                };
                files.push((path.into(), part.frame_count, second_lens.map(Into::into)));
            }
            // SAFETY: as the function contract says.
            let stabilization =
                unsafe { optional_str_arg(options.stabilization, "stabilization") }?;
            let options = core::RecordingOptions {
                stabilization: None,
                rolling_shutter: options.rolling_shutter,
                start: seconds(options.start),
                end: seconds(options.end),
                camera_trim: options.camera_trim,
                bullet_time_view: options.bullet_time_view,
            };
            let recording = RecordingHandle::open(files, seconds(fps), stabilization, options)?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = Box::into_raw(Box::new(recording)) };
            Ok(())
        }),
        error,
    )
}

/// # Safety
/// `recording` is null or a pointer from `i360_recording_open`. Free it one time, after all other calls on it are
/// complete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_free(recording: *mut RecordingHandle) {
    if !recording.is_null() {
        // SAFETY: as the function contract says.
        drop(unsafe { Box::from_raw(recording) });
    }
}

/// # Safety
/// `recording` is null or a pointer from `i360_recording_open` that is not freed.
unsafe fn recording_arg<'a>(
    recording: *const RecordingHandle,
) -> Result<&'a RecordingHandle, Failure> {
    // SAFETY: as the function contract says.
    unsafe { recording.as_ref() }.ok_or_else(|| invalid("the recording is null"))
}

/// Writes the numbers of the recording to `out`, at most `len`, and gives how many there are: see
/// `RecordingHandle::info`. A null `out` only gives how many there are.
///
/// # Safety
/// `recording` is a pointer from `i360_recording_open` that is not freed. `out` is null, or it has space for `len`
/// values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_info(
    recording: *const RecordingHandle,
    out: *mut i32,
    len: usize,
) -> usize {
    // SAFETY: as the function contract says.
    unsafe { recording_arg(recording) }.map_or(0, |recording| {
        // SAFETY: as the function contract says.
        unsafe { write_values(&recording.info, out, len) }
    })
}

/// Gives the message `index` for the user, to free with `i360_string_free`, or null after the last one.
///
/// # Safety
/// `recording` is a pointer from `i360_recording_open` that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_note(
    recording: *const RecordingHandle,
    index: i32,
) -> *mut c_char {
    // SAFETY: as the function contract says.
    unsafe { recording_arg(recording) }
        .ok()
        .and_then(|recording| recording.recording.notes.get(index as usize))
        .map_or(std::ptr::null_mut(), |note| string(note.as_str()))
}

/// Writes the frame rate to `out`, then the 11 values of `i360_lens_streams` if the header of the first file has them:
/// `len` and the result are as for `i360_recording_info`.
///
/// # Safety
/// As for `i360_recording_info`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_streams(
    recording: *const RecordingHandle,
    out: *mut f64,
    len: usize,
) -> usize {
    // SAFETY: as the function contract says.
    unsafe { recording_arg(recording) }.map_or(0, |recording| {
        // SAFETY: as the function contract says.
        unsafe { write_values(&recording.streams(), out, len) }
    })
}

/// Writes the highlight marks of all the files (ms of the output): `len` and the result are as for
/// `i360_recording_info`.
///
/// # Safety
/// As for `i360_recording_info`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_highlights_ms(
    recording: *const RecordingHandle,
    out: *mut f64,
    len: usize,
) -> usize {
    // SAFETY: as the function contract says.
    unsafe { recording_arg(recording) }.map_or(0, |recording| {
        // SAFETY: as the function contract says.
        unsafe { write_values(&recording.recording.highlights_ms(), out, len) }
    })
}

/// Writes the GPS track of all the files, as `i360_gps_track`.
///
/// # Safety
/// As for `i360_recording_info`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_gps_track(
    recording: *const RecordingHandle,
    smooth: bool,
    out: *mut f64,
    len: usize,
) -> usize {
    // SAFETY: as the function contract says.
    unsafe { recording_arg(recording) }.map_or(0, |recording| {
        let track = gps_values(&recording.recording.gps_track(smooth));
        // SAFETY: as the function contract says.
        unsafe { write_values(&track, out, len) }
    })
}

/// Writes the GPS track of all the files as the text of a GPX file, as `i360_gpx`.
///
/// # Safety
/// `recording` is a pointer from `i360_recording_open` that is not freed. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_gpx(
    recording: *const RecordingHandle,
    smooth: bool,
    out: *mut *mut c_char,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe {
        write_string(out, error, || {
            Ok(recording_arg(recording)?.recording.gpx(smooth)?)
        })
    }
}

/// Writes the row of a lens stream in its square to `*row`, or -1 for a square stream.
///
/// # Safety
/// `recording` is a pointer from `i360_recording_open` that is not freed. `row` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_recording_band_offset(
    recording: *const RecordingHandle,
    lens_width: i32,
    lens_height: i32,
    row: *mut i32,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            if row.is_null() {
                return Err(invalid("row is null"));
            }
            // SAFETY: as the function contract says.
            let offset =
                unsafe { recording_arg(recording) }?.band_offset(lens_width, lens_height)?;
            // SAFETY: `row` is not null and valid.
            unsafe { *row = offset };
            Ok(())
        }),
        error,
    )
}

/// Writes the live view that `make` gives to `*out`. After a failure, `*out` is null.
///
/// # Safety
/// `out` is null or a valid pointer. `error` is null or valid.
unsafe fn write_live(
    out: *mut *mut core::LiveView,
    error: *mut *mut c_char,
    make: impl FnOnce() -> Result<core::LiveView, Failure>,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: `out` is not null and valid.
            unsafe { *out = std::ptr::null_mut() };
            let live = make()?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = Box::into_raw(Box::new(live)) };
            Ok(())
        }),
        error,
    )
}

/// Writes a new live view of the recording to `*out`. It does not need the recording after the call.
///
/// # Safety
/// `recording` is a pointer from `i360_recording_open` that is not freed. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_live_new(
    recording: *const RecordingHandle,
    lens_size: i32,
    small_copy: bool,
    out: *mut *mut core::LiveView,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe {
        write_live(out, error, || {
            recording_arg(recording)?.live_view(lens_size, small_copy)
        })
    }
}

/// Writes a new live view of a photo to `*out`. It does not need the file after the call.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_live_new_photo(
    file: *const Handle,
    lens_size: i32,
    out: *mut *mut core::LiveView,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe { write_live(out, error, || file_arg(file)?.live_view(lens_size)) }
}

/// # Safety
/// `view` is null or a pointer from `i360_live_new` or `i360_live_new_photo`. Free it one time, after all other calls
/// on it are complete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_live_free(view: *mut core::LiveView) {
    if !view.is_null() {
        // SAFETY: as the function contract says.
        drop(unsafe { Box::from_raw(view) });
    }
}

/// Writes 5 values to `out` for each of the `count` directions (3 values), see `core::LiveView::points`.
///
/// # Safety
/// `view` is a pointer from `i360_live_new` or `i360_live_new_photo` that is not freed. `directions` has `3 * count`
/// values and `out` has space for `5 * count` values, or `count` is 0. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_live_points(
    view: *const core::LiveView,
    n: i32,
    directions: *const f32,
    count: usize,
    out: *mut f32,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            // SAFETY: as the function contract says.
            let view = unsafe { view.as_ref() }.ok_or_else(|| invalid("the live view is null"))?;
            let directions = match count {
                0 => &[],
                _ if directions.is_null() || out.is_null() => {
                    return Err(invalid("a buffer is null"))
                }
                // SAFETY: as the function contract says.
                _ => unsafe { std::slice::from_raw_parts(directions, 3 * count) },
            };
            let points = live_points(view, n, directions)?;
            // SAFETY: `out` is null only without points, and has space for them.
            unsafe { write_values(&points, out, points.len()) };
            Ok(())
        }),
        error,
    )
}

/// Writes a new video stitcher for the recording to `*out`. After a failure, `*out` is null. The video stitcher does
/// not need the recording after the call.
///
/// # Safety
/// `recording` is a pointer from `i360_recording_open` that is not freed. `options` and `out` are valid pointers.
/// `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_new(
    recording: *const RecordingHandle,
    lens_size: i32,
    options: *const I360VideoOptions,
    out: *mut *mut VideoHandle,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: `out` is not null and valid.
            unsafe { *out = std::ptr::null_mut() };
            // SAFETY: as the function contract says.
            let (recording, options) = unsafe {
                (
                    recording_arg(recording)?,
                    options.as_ref().ok_or_else(|| invalid("options is null"))?,
                )
            };
            // SAFETY: as the function contract says.
            let seam_model = unsafe { optional_str_arg(options.seam_model, "seam_model") }?;
            let args = VideoArgs {
                width: options.width,
                scaled_lens_size: options.scaled_lens_size,
                seam_model: seam_model.map(Into::into),
            };
            let frames = core::FrameOptions {
                small_copy: options.small_copy,
                ten_bits: options.ten_bits,
                seam_mix: options.seam_mix,
                ..Default::default()
            };
            let options = core::VideoStitcherOptions {
                seam_flow: options.seam_flow,
                color_fusion: options.color_fusion,
                gpu: core::GpuMode::Off,
            };
            let video = recording.video_stitcher(lens_size, args, frames, &options)?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = Box::into_raw(Box::new(video)) };
            Ok(())
        }),
        error,
    )
}

/// # Safety
/// `video` is null or a pointer from `i360_video_new`. Free it one time, after all other calls on it are complete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_free(video: *mut VideoHandle) {
    if !video.is_null() {
        // SAFETY: as the function contract says.
        drop(unsafe { Box::from_raw(video) });
    }
}

/// # Safety
/// `video` is null or a pointer from `i360_video_new` that is not freed.
unsafe fn video_arg<'a>(video: *const VideoHandle) -> Result<&'a VideoHandle, Failure> {
    // SAFETY: as the function contract says.
    unsafe { video.as_ref() }.ok_or_else(|| invalid("the video stitcher is null"))
}

/// Writes the 4 values of `VideoHandle::sizes` to `out`: `len` and the result are as for `i360_recording_info`.
///
/// # Safety
/// `video` is a pointer from `i360_video_new` that is not freed. `out` is null, or it has space for `len` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_sizes(
    video: *const VideoHandle,
    out: *mut i32,
    len: usize,
) -> usize {
    // SAFETY: as the function contract says.
    unsafe { video_arg(video) }.map_or(0, |video| {
        // SAFETY: as the function contract says.
        unsafe { write_values(&video.sizes, out, len) }
    })
}

/// Writes a frame of the video to `*out`. Without a frame, its `data` is null.
///
/// # Safety
/// `out` is null or a valid pointer. `error` is null or valid.
unsafe fn write_frame(
    out: *mut I360Buffer,
    error: *mut *mut c_char,
    call: impl FnOnce() -> Result<(Option<Vec<u8>>, [i32; 4]), Failure>,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            let (frame, [width, height, ..]) = call()?;
            let empty = I360Buffer {
                data: std::ptr::null_mut(),
                len: 0,
                width: 0,
                height: 0,
            };
            let frame = frame.map_or(empty, |frame| buffer(frame, width as u32, height as u32));
            // SAFETY: `out` is not null and valid.
            unsafe { *out = frame };
            Ok(())
        }),
        error,
    )
}

/// Pushes a frame and writes the next stitched frame to `*out`, to free with `i360_buffer_free`. When none is ready,
/// `out->data` is null.
///
/// # Safety
/// `video` is a pointer from `i360_video_new` that is not freed. `frame` has `len` bytes. `out` is valid. `error` is
/// null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_push(
    video: *const VideoHandle,
    frame: *const u8,
    len: usize,
    out: *mut I360Buffer,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe {
        write_frame(out, error, || {
            let video = video_arg(video)?;
            let frame = bytes(frame, len)?.to_vec();
            Ok((video.step(Some(frame))?, video.sizes))
        })
    }
}

/// Writes the next stitched frame after the last frame to `*out`, as `i360_video_push`.
///
/// # Safety
/// `video` is a pointer from `i360_video_new` that is not freed. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_finish(
    video: *const VideoHandle,
    out: *mut I360Buffer,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe {
        write_frame(out, error, || {
            let video = video_arg(video)?;
            Ok((video.step(None)?, video.sizes))
        })
    }
}

/// Stitches frame `n` of the range at once and writes it to `*out`, to free with `i360_buffer_free`.
///
/// # Safety
/// As for `i360_video_push`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_frame(
    video: *const VideoHandle,
    n: i32,
    frame: *const u8,
    len: usize,
    out: *mut I360Buffer,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    unsafe {
        write_frame(out, error, || {
            let video = video_arg(video)?;
            Ok((Some(video.frame(n, bytes(frame, len)?)?), video.sizes))
        })
    }
}

/// Starts the sequence again: the next frame of `i360_video_push` is frame `n` of the range.
///
/// # Safety
/// `video` is a pointer from `i360_video_new` that is not freed. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_seek(
    video: *const VideoHandle,
    n: i32,
    error: *mut *mut c_char,
) -> i32 {
    // SAFETY: as the function contract says.
    status(guarded(|| unsafe { video_arg(video) }?.seek(n)), error)
}

/// Makes the remap planes into `*out`. `width` -1 is the default width (`2 * lens_width`). Free them with
/// `i360_video_maps_free`.
///
/// # Safety
/// `file` is a pointer from `i360_open` that is not freed. `out` is valid. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_maps(
    file: *const Handle,
    lens_width: i32,
    lens_height: i32,
    width: i32,
    out: *mut I360VideoMaps,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: as the function contract says.
            let maps = unsafe { file_arg(file) }?.video_maps(
                lens_width,
                lens_height,
                (width != -1).then_some(width),
            )?;
            let (w, h) = (maps.width as u32, maps.height as u32);
            let [x0, y0, x1, y1] = maps.planes.map(|plane| buffer(plane, w, h));
            // SAFETY: `out` is not null and valid.
            unsafe {
                *out = I360VideoMaps {
                    width: w,
                    height: h,
                    x0,
                    y0,
                    x1,
                    y1,
                    mask: buffer(maps.mask, w, h),
                }
            };
            Ok(())
        }),
        error,
    )
}

/// # Safety
/// `input` and `output` are NUL-terminated UTF-8 strings. `error` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_add_spherical_metadata(
    input: *const c_char,
    output: *const c_char,
    error: *mut *mut c_char,
) -> i32 {
    status(
        guarded(|| {
            // SAFETY: as the function contract says.
            let (input, output) = unsafe { (str_arg(input, "input")?, str_arg(output, "output")?) };
            add_spherical_metadata(input, output)
        }),
        error,
    )
}

/// Writes the UTC offset of the camera in minutes and gives true, or gives false if the difference is not a real time
/// zone (or `local_time` is not valid).
///
/// # Safety
/// `local_time` is a NUL-terminated string. `minutes` is valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_camera_utc_offset_minutes(
    local_time: *const c_char,
    utc_unix_seconds: i64,
    minutes: *mut i32,
) -> bool {
    // SAFETY: as the function contract says.
    let Ok(local_time) = (unsafe { str_arg(local_time, "local_time") }) else {
        return false;
    };
    match core::camera_utc_offset_minutes(local_time, utc_unix_seconds) {
        Some(offset) if !minutes.is_null() => {
            // SAFETY: `minutes` is not null and valid.
            unsafe { *minutes = offset };
            true
        }
        _ => false,
    }
}

static FFMPEG_FILTER: LazyLock<CString> =
    LazyLock::new(|| CString::new(core::FFMPEG_FILTER).unwrap_or_default());

/// The ffmpeg `-filter_complex` for the video maps. Do not free it.
#[unsafe(no_mangle)]
pub extern "C" fn i360_ffmpeg_filter() -> *const c_char {
    FFMPEG_FILTER.as_ptr()
}

/// # Safety
/// `value` is null or a string from this library that is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_string_free(value: *mut c_char) {
    if !value.is_null() {
        // SAFETY: as the function contract says.
        drop(unsafe { CString::from_raw(value) });
    }
}

/// # Safety
/// `buffer` comes from this library and is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_buffer_free(buffer: I360Buffer) {
    if !buffer.data.is_null() {
        // SAFETY: `buffer` comes from `buffer()`, a boxed slice of `len` bytes.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(buffer.data, buffer.len)) });
    }
}

/// # Safety
/// `maps` comes from `i360_video_maps` and is not freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn i360_video_maps_free(maps: I360VideoMaps) {
    // SAFETY: as the function contract says.
    unsafe {
        for plane in [maps.x0, maps.y0, maps.x1, maps.y1, maps.mask] {
            i360_buffer_free(plane);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../tests/fixtures/synthetic_x5.insp"
    );

    fn c(value: &str) -> CString {
        CString::new(value).unwrap()
    }

    /// Opens a file and gives the status, the handle and the error message.
    fn open(path: &str) -> (i32, *mut Handle, Option<String>) {
        let (mut file, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        let code = unsafe { i360_open(c(path).as_ptr(), &mut file, &mut error) };
        (code, file, take(error))
    }

    fn take(error: *mut c_char) -> Option<String> {
        (!error.is_null()).then(|| {
            let text = unsafe { CStr::from_ptr(error) }
                .to_str()
                .unwrap()
                .to_owned();
            unsafe { i360_string_free(error) };
            text
        })
    }

    #[test]
    fn tells_a_pure_video_through_the_c_api() {
        let pure_video = FIXTURE.replace("synthetic_x5", "synthetic_pure_video");
        for (path, expected) in [(pure_video.as_str(), true), (FIXTURE, false)] {
            let (code, file, _) = open(path);
            assert_eq!(code, I360_OK);
            assert_eq!(unsafe { i360_is_pure_video(file) }, expected, "{path}");
            unsafe { i360_free(file) };
        }
        assert!(!unsafe { i360_is_pure_video(std::ptr::null()) });
    }

    #[test]
    fn gives_the_iso_and_the_denoise_strength_through_the_c_api() {
        let manual = FIXTURE.replace("synthetic_x5", "synthetic_iso400");
        for (path, expected) in [(manual.as_str(), 400), (FIXTURE, 0)] {
            let (code, file, _) = open(path);
            assert_eq!(code, I360_OK);
            assert_eq!(unsafe { i360_iso(file) }, expected, "{path}");
            unsafe { i360_free(file) };
        }
        assert_eq!(unsafe { i360_iso(std::ptr::null()) }, 0);
    }

    #[test]
    fn gives_the_marks_and_the_gps_track_through_the_c_api() {
        let (_, file, _) = open(&FIXTURE.replace("synthetic_x5", "synthetic_marks"));
        let mut kinds = [false; 3];
        unsafe {
            kinds[0] = i360_is_time_shift(file);
            kinds[1] = i360_is_bullet_time(file);
            kinds[2] = i360_studio_defringes(file);
        }
        assert_eq!(kinds, [true, false, true]);
        let null = std::ptr::null_mut();
        assert_eq!(unsafe { i360_highlights_ms(file, null, 0) }, 2);
        // A short output gets the first values, and the result is the full number.
        let mut marks = [0.0; 1];
        assert_eq!(
            unsafe { i360_highlights_ms(file, marks.as_mut_ptr(), 1) },
            2
        );
        assert_eq!(marks, [500.0]);
        let mut track = [0.0; 12];
        assert_eq!(
            unsafe { i360_gps_track(file, false, track.as_mut_ptr(), 12) },
            12
        );
        assert_eq!(
            track[..4],
            [1_787_280_787_000.0, -33.501953125, 151.25, 14.5]
        );
        let (mut gpx, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(
            unsafe { i360_gpx(file, true, &mut gpx, &mut error) },
            I360_OK
        );
        assert!(take(gpx).unwrap().contains("<trkpt"));
        unsafe { i360_free(file) };
        let (_, file, _) = open(FIXTURE);
        assert_eq!(unsafe { i360_gps_track(file, true, null, 0) }, 0);
        assert_eq!(
            unsafe { i360_gpx(file, true, &mut gpx, &mut error) },
            I360_OK
        );
        assert_eq!(take(gpx), None);
        unsafe { i360_free(file) };
        assert_eq!(unsafe { i360_highlights_ms(std::ptr::null(), null, 0) }, 0);
        assert_eq!(
            unsafe { i360_gpx(std::ptr::null(), true, &mut gpx, &mut error) },
            I360_INVALID_ARGUMENT
        );
        assert_eq!(take(error).unwrap(), "invalid argument: the file is null");
    }

    #[test]
    fn gives_the_camera_and_the_recording_mode_through_the_c_api() {
        let (_, file, _) = open(&FIXTURE.replace("synthetic_x5", "synthetic_marks"));
        assert_eq!(
            take(unsafe { i360_recording_mode(file) }).unwrap(),
            "VIDEO_TIMESHIFT"
        );
        let camera = unsafe { &*file }.camera().map(str::to_owned);
        assert_eq!(take(unsafe { i360_camera(file) }), camera);
        unsafe { i360_free(file) };
        assert!(unsafe { i360_camera(std::ptr::null()) }.is_null());
        assert!(unsafe { i360_recording_mode(std::ptr::null()) }.is_null());
    }

    #[test]
    fn groups_files_through_the_c_api() {
        let paths = ["b_10_001.insv", "notes.txt", "a.insp", "b_00_001.insv"].map(c);
        let pointers = paths.each_ref().map(|path| path.as_ptr());
        let (mut out, mut len, mut error) = ([0; 16], 0, std::ptr::null_mut());
        let mut group = |paths: *const *const c_char, count, len: *mut usize| {
            let code = unsafe { i360_group_files(paths, count, out.as_mut_ptr(), len, &mut error) };
            take(std::mem::replace(&mut error, std::ptr::null_mut()));
            (code, out)
        };
        let (code, values) = group(pointers.as_ptr(), 4, &mut len);
        assert_eq!((code, len), (I360_OK, 8));
        assert_eq!(values[..8], [0, 2, -1, -1, 1, 3, 0, -1]);
        assert_eq!(group(std::ptr::null(), 0, &mut len).0, I360_OK);
        assert_eq!(len, 0);
        assert_eq!(
            group(std::ptr::null(), 1, &mut len).0,
            I360_INVALID_ARGUMENT
        );
        assert_eq!(
            group([std::ptr::null()].as_ptr(), 1, &mut len).0,
            I360_INVALID_ARGUMENT
        );
        assert_eq!(
            group(pointers.as_ptr(), 4, std::ptr::null_mut()).0,
            I360_INVALID_ARGUMENT
        );
    }

    #[test]
    fn gives_the_directions_of_a_view_and_the_metadata_of_a_photo_through_the_c_api() {
        // The bytes, or the status and the message of the error.
        let give = |call: &dyn Fn(*mut I360Buffer, *mut *mut c_char) -> i32| {
            let (mut out, mut error) = (std::mem::MaybeUninit::uninit(), std::ptr::null_mut());
            match call(out.as_mut_ptr(), &mut error) {
                I360_OK => {
                    let out: I360Buffer = unsafe { out.assume_init() };
                    let copy = unsafe { bytes(out.data, out.len) }.ok().unwrap().to_vec();
                    unsafe { i360_buffer_free(out) };
                    Ok(copy)
                }
                code => Err((code, take(error).unwrap())),
            }
        };
        let view = |columns| {
            give(&move |out, error| unsafe {
                i360_view_directions(10.0, 20.0, 90.0, 2.0, columns, 3, out, error)
            })
        };
        let expected = core::view_directions(10.0, 20.0, 90.0, 2.0, 4, 3).unwrap();
        let expected: Vec<u8> = expected.iter().flat_map(|v| v.to_ne_bytes()).collect();
        assert_eq!(view(4).unwrap(), expected);
        for columns in [-4, 1, i32::MAX] {
            assert_eq!(view(columns).unwrap_err().0, I360_INVALID_ARGUMENT);
        }

        // A start of a frame with 32 rows of 64 pixels, then the start of the image data.
        let size = [0xff, 0xc0, 0, 11, 8, 0, 32, 0, 64, 1, 1, 0x11, 0];
        let photo = [&[0xff, 0xd8][..], &size, &[0xff, 0xda, 0, 2, 7]].concat();
        let add = |photo: &[u8], source: *const c_char| {
            give(&|out, error| unsafe {
                i360_add_photo_metadata(photo.as_ptr(), photo.len(), source, out, error)
            })
        };
        let source = c(FIXTURE);
        let expected = core::add_photo_metadata(&photo, std::fs::File::open(FIXTURE).unwrap());
        assert_eq!(add(&photo, source.as_ptr()).unwrap(), expected.unwrap());
        let code = |photo: &[u8], source| add(photo, source).unwrap_err().0;
        assert_eq!(code(&photo[..9], source.as_ptr()), I360_INVALID_ARGUMENT);
        assert_eq!(code(&photo, std::ptr::null()), I360_INVALID_ARGUMENT);
        assert_eq!(code(&photo, c("/not/there.insp").as_ptr()), I360_IO);
    }

    #[test]
    fn a_recording_reads_the_header_of_its_file_through_the_c_api() {
        let file = crate::video_with_header("capi.insv");
        let path = c(file.to_str().unwrap());
        let (null, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        let expected = [64.0, 64.0, 0.0, 10.0, 1.0, 10.0, 3.0, 1.0, 0.0, 0.0, 0.0];
        let mut streams = [-1.0; 11];
        let mut read = |path: *const c_char, second_lens, out| {
            let code = unsafe { i360_lens_streams(path, second_lens, out, &mut error) };
            take(std::mem::replace(&mut error, std::ptr::null_mut()));
            code
        };
        let out = streams.as_mut_ptr();
        assert_eq!(read(path.as_ptr(), std::ptr::null(), out), I360_OK);
        assert_eq!(streams, expected);
        let missing = c("/not/there.insv");
        assert_eq!(read(path.as_ptr(), missing.as_ptr(), out), I360_IO);
        assert_eq!(
            read(c(FIXTURE).as_ptr(), std::ptr::null(), out),
            I360_UNSUPPORTED
        );
        assert_eq!(
            read(std::ptr::null(), std::ptr::null(), out),
            I360_INVALID_ARGUMENT
        );
        assert_eq!(
            read(path.as_ptr(), std::ptr::null(), null),
            I360_INVALID_ARGUMENT
        );

        let options = I360RecordingOptions {
            stabilization: std::ptr::null(),
            start: f64::NAN,
            end: f64::NAN,
            rolling_shutter: true,
            camera_trim: true,
            bullet_time_view: false,
        };
        let open = |path: &CString, frame_count, fps| {
            let part = I360RecordingPart {
                path: path.as_ptr(),
                frame_count,
                second_lens: std::ptr::null(),
            };
            let (mut recording, null) = (std::ptr::null_mut(), std::ptr::null_mut());
            let code =
                unsafe { i360_recording_open(&part, 1, fps, &options, &mut recording, null) };
            (code, recording)
        };
        let (code, recording) = open(&path, -1, f64::NAN);
        assert_eq!(code, I360_OK);
        std::fs::remove_file(file).unwrap();
        let mut frames = 0;
        let mut values = [0.0; 12];
        unsafe {
            i360_recording_info(recording, &mut frames, 1);
            assert_eq!(
                i360_recording_streams(recording, values.as_mut_ptr(), 12),
                12
            );
        }
        assert_eq!((frames, values[0]), (3, 10.0));
        assert_eq!(values[1..], expected);
        unsafe { i360_recording_free(recording) };

        // The marks and the GPS track. This file has no header of a video.
        let marks = c(&FIXTURE.replace("synthetic_x5", "synthetic_marks"));
        assert_eq!(open(&marks, -1, 1.0).0, I360_UNSUPPORTED);
        assert_eq!(open(&marks, 3, f64::NAN).0, I360_UNSUPPORTED);
        let (_, recording) = open(&marks, 3, 1.0);
        let mut gpx = std::ptr::null_mut();
        unsafe {
            let none = std::ptr::null_mut();
            assert_eq!(i360_recording_streams(recording, none, 0), 1);
            assert_eq!(
                i360_recording_highlights_ms(recording, values.as_mut_ptr(), 12),
                1
            );
            assert_eq!(values[0], 500.0);
            assert_eq!(
                i360_recording_gps_track(recording, false, values.as_mut_ptr(), 12),
                12
            );
            assert_eq!(values[..2], [1_787_280_787_000.0, -33.501953125]);
            let code = i360_recording_gpx(recording, false, &mut gpx, std::ptr::null_mut());
            assert_eq!(code, I360_OK);
            assert!(take(gpx).unwrap().contains("<trkpt"));
            i360_recording_free(recording);
            assert_eq!(i360_recording_streams(std::ptr::null(), none, 0), 0);
            assert_eq!(i360_recording_highlights_ms(std::ptr::null(), none, 0), 0);
            assert_eq!(i360_recording_gps_track(std::ptr::null(), true, none, 0), 0);
            let code = i360_recording_gpx(std::ptr::null(), true, &mut gpx, std::ptr::null_mut());
            assert_eq!(code, I360_INVALID_ARGUMENT);
        }
    }

    #[test]
    fn stitches_a_bracket_through_the_c_api() {
        let (_, file, _) = open(FIXTURE);
        let photos = [2, 1, 3].map(|gain| {
            let photo = (0..128 * 64 * 3).map(|i| (i * 7 % 80 * gain) as u8);
            photo.collect::<Vec<u8>>()
        });
        let raws = photos.each_ref().map(|photo| photo.as_ptr());
        let lens = photos.each_ref().map(Vec::len);
        let mut out = std::mem::MaybeUninit::<I360Buffer>::uninit();
        let mut error = std::ptr::null_mut();
        let mut merge = |count: i32| {
            let (raws, lens) = (raws.as_ptr(), lens.as_ptr());
            let out = out.as_mut_ptr();
            let code =
                unsafe { i360_stitch_bracket(file, raws, lens, count, 128, 64, out, &mut error) };
            (
                code,
                take(std::mem::replace(&mut error, std::ptr::null_mut())),
            )
        };
        assert_eq!(merge(2).0, I360_UNSUPPORTED);
        assert_eq!(merge(-1).0, I360_INVALID_ARGUMENT);
        assert_eq!(merge(3), (I360_OK, None));
        let out = unsafe { out.assume_init() };
        let bytes = unsafe { std::slice::from_raw_parts(out.data, out.len) };
        let borrowed = photos.iter().map(|photo| photo.as_slice().into()).collect();
        let stitcher = &unsafe { &*file }.stitcher;
        assert!(bytes == stitcher.photo_of_bracket(borrowed, 128, 64).unwrap());
        assert_eq!((out.width, out.height), (128, 64));
        unsafe { i360_buffer_free(out) };
        unsafe { i360_free(file) };
    }

    #[test]
    fn filters_the_fringes_through_the_c_api() {
        let (mut filter, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        let new = |w, h, filter: &mut *mut DefringeHandle, error: &mut *mut c_char| unsafe {
            i360_defringer_new(w, h, false, filter, error)
        };
        assert_eq!(new(63, 64, &mut filter, &mut error), I360_INVALID_ARGUMENT);
        assert!(filter.is_null() && take(error).unwrap().contains("even frame size"));
        error = std::ptr::null_mut();
        assert_eq!(new(64, 64, &mut filter, &mut error), I360_OK);
        let mut frame: Vec<u8> = (0..64 * 64 * 3 / 2).map(|i| (i * 31 % 256) as u8).collect();
        let mut expected = frame.clone();
        let mut own = core::Defringer::new(64, 64).unwrap();
        own.apply(&mut expected).unwrap();
        let data = frame.as_mut_ptr();
        assert_eq!(
            unsafe { i360_defringer_apply(filter, data, frame.len(), &mut error) },
            I360_OK
        );
        assert_eq!(frame, expected);
        assert_eq!(
            unsafe { i360_defringer_apply(filter, data, 10, &mut error) },
            I360_INVALID_ARGUMENT
        );
        take(error);
        unsafe { i360_defringer_free(filter) };
        unsafe { i360_defringer_free(std::ptr::null_mut()) };
    }

    /// The frames of the core for the same input: `tests/fixtures/synthetic_video.yuv` (its first 3 frames).
    #[test]
    fn stitches_a_video_through_the_c_api() {
        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/fixtures");
        let path = c(&format!("{fixtures}/synthetic_video.insv"));
        let expected = std::fs::read(format!("{fixtures}/synthetic_video.yuv")).unwrap();
        let part = |frame_count| I360RecordingPart {
            path: path.as_ptr(),
            frame_count,
            second_lens: std::ptr::null(),
        };
        let lock = c("lock");
        let options = I360RecordingOptions {
            stabilization: lock.as_ptr(),
            start: f64::NAN,
            end: f64::NAN,
            rolling_shutter: true,
            camera_trim: true,
            bullet_time_view: false,
        };
        let mut error = std::ptr::null_mut();
        let mut recording = std::ptr::NonNull::<RecordingHandle>::dangling().as_ptr();
        let mut open = |parts: &[I360RecordingPart], options: *const _, out: *mut *mut _| {
            let code = unsafe {
                i360_recording_open(parts.as_ptr(), parts.len(), 10.0, options, out, &mut error)
            };
            (
                code,
                take(std::mem::replace(&mut error, std::ptr::null_mut())),
            )
        };
        for (parts, options, out) in [
            (&[part(3)][..], std::ptr::null(), &raw mut recording),
            (&[], &raw const options, &raw mut recording),
            (&[part(-3)], &raw const options, &raw mut recording),
            (&[part(3)], &raw const options, std::ptr::null_mut()),
        ] {
            let (code, message) = open(parts, options, out);
            assert_eq!(code, I360_INVALID_ARGUMENT);
            assert!(message.is_some());
            assert!(recording.is_null());
        }
        assert_eq!(open(&[part(3)], &options, &mut recording), (I360_OK, None));

        let mut info = [0; 9];
        assert_eq!(
            unsafe { i360_recording_info(recording, info.as_mut_ptr(), 9) },
            8
        );
        assert_eq!(info, [3, 0, 3, 1, 1, -1, -1, 3, 0]);
        let note = |i| take(unsafe { i360_recording_note(recording, i) });
        assert!(note(0).unwrap().contains("the time of all frames"));
        assert_eq!((note(1), note(-1)), (None, None));
        let mut row = 0;
        let mut offset = |height| unsafe {
            i360_recording_band_offset(recording, 64, height, &mut row, std::ptr::null_mut())
        };
        assert_eq!(offset(32), I360_UNSUPPORTED);
        assert_eq!(offset(64), I360_OK);
        assert_eq!(row, -1);

        let options = |width| I360VideoOptions {
            seam_model: std::ptr::null(),
            width,
            scaled_lens_size: -1,
            small_copy: false,
            ten_bits: false,
            seam_flow: true,
            color_fusion: true,
            seam_mix: false,
        };
        let mut video = std::ptr::NonNull::<VideoHandle>::dangling().as_ptr();
        let mut start = |width, recording| unsafe {
            i360_video_new(
                recording,
                64,
                &options(width),
                &mut video,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(start(126, recording), I360_INVALID_ARGUMENT);
        assert_eq!(start(-1, std::ptr::null_mut()), I360_INVALID_ARGUMENT);
        assert_eq!(start(-1, recording), I360_OK);
        // The video stitcher does not need the recording.
        unsafe { i360_recording_free(recording) };
        let mut sizes = [0; 4];
        assert_eq!(unsafe { i360_video_sizes(video, sizes.as_mut_ptr(), 4) }, 4);
        assert_eq!(sizes, [128, 64, 64 * 128 * 3 / 2, 128 * 64 * 3 / 2]);

        let frame = |n: usize| -> Vec<u8> {
            let luma = (0..2 * 64 * 64).map(|k| 40 + (k % 64 * 7 + k / 64 * 13 + n * 5) % 150);
            let colour = (0..64 * 64).map(|k| 110 + (k * 3 + n) % 30);
            luma.chain(colour).map(|sample| sample as u8).collect()
        };
        let give = |call: &dyn Fn(*mut I360Buffer) -> i32| {
            let mut out = std::mem::MaybeUninit::uninit();
            assert_eq!(call(out.as_mut_ptr()), I360_OK);
            let out: I360Buffer = unsafe { out.assume_init() };
            let frame = unsafe { bytes(out.data, out.len) }.ok().unwrap().to_vec();
            unsafe { i360_buffer_free(out) };
            frame
        };
        let none = std::ptr::null_mut();
        let mut stitched = Vec::new();
        for n in 0..3 {
            let frame = frame(n);
            let push =
                |out| unsafe { i360_video_push(video, frame.as_ptr(), frame.len(), out, none) };
            stitched.extend(give(&push));
        }
        for _ in 0..3 {
            stitched.extend(give(&|out| unsafe { i360_video_finish(video, out, none) }));
        }
        assert_eq!(stitched.len(), 3 * 128 * 64 * 3 / 2);
        // Processors can give a byte that is different by 1.
        let different = stitched
            .iter()
            .zip(&expected)
            .filter(|(a, b)| a.abs_diff(**b) > 1);
        assert!(different.count() < 20);

        let last = frame(2);
        let jump =
            |n, out| unsafe { i360_video_frame(video, n, last.as_ptr(), last.len(), out, none) };
        assert_eq!(give(&|out| jump(2, out)).len(), 128 * 64 * 3 / 2);
        let mut out = std::mem::MaybeUninit::uninit();
        assert_eq!(jump(3, out.as_mut_ptr()), I360_INVALID_ARGUMENT);
        assert_eq!(jump(2, none.cast()), I360_INVALID_ARGUMENT);
        assert_eq!(
            unsafe { i360_video_seek(video, -1, none) },
            I360_INVALID_ARGUMENT
        );
        assert_eq!(unsafe { i360_video_seek(video, 0, none) }, I360_OK);
        assert!(give(&|out| unsafe {
            i360_video_push(video, last.as_ptr(), last.len(), out, none)
        })
        .is_empty());
        unsafe { i360_video_free(video) };
        // A null pointer is an error, not a crash.
        unsafe {
            i360_video_free(std::ptr::null_mut());
            i360_recording_free(std::ptr::null_mut());
            assert_eq!(
                i360_video_seek(std::ptr::null(), 0, none),
                I360_INVALID_ARGUMENT
            );
            assert_eq!(
                i360_recording_info(std::ptr::null(), std::ptr::null_mut(), 0),
                0
            );
        }
    }

    #[test]
    fn opens_and_stitches_through_the_c_api() {
        let (code, file, error) = open(FIXTURE);
        assert_eq!((code, error), (I360_OK, None));
        assert!(unsafe { i360_unsupported_reason(file) }.is_null());
        let pattern: Vec<u8> = (0..64 * 32 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let mut out = vec![0; pattern.len()];
        let mut error = std::ptr::null_mut();
        let code = unsafe {
            i360_stitch_into(
                file,
                pattern.as_ptr(),
                pattern.len(),
                64,
                32,
                3,
                0,
                32,
                out.as_mut_ptr(),
                out.len(),
                &mut error,
            )
        };
        assert_eq!((code, take(error)), (I360_OK, None));
        let photo = core::Image {
            width: 64,
            height: 32,
            channels: 3,
            data: &pattern,
        };
        let expected = unsafe { &*file }.stitcher.photo(&photo, None).unwrap();
        assert_eq!(out, expected);
        // A band gives the same rows.
        let mut band = vec![0; 7 * 64 * 3];
        let code = unsafe {
            i360_stitch_into(
                file,
                pattern.as_ptr(),
                pattern.len(),
                64,
                32,
                3,
                10,
                7,
                band.as_mut_ptr(),
                band.len(),
                &mut error,
            )
        };
        assert_eq!(code, I360_OK);
        assert_eq!(band, expected[10 * 64 * 3..17 * 64 * 3]);
        let mut maps = std::mem::MaybeUninit::<I360VideoMaps>::uninit();
        assert_eq!(
            unsafe { i360_video_maps(file, 64, 64, -1, maps.as_mut_ptr(), &mut error) },
            I360_OK
        );
        let maps = unsafe { maps.assume_init() };
        assert_eq!(
            (maps.width, maps.height, maps.x0.len, maps.mask.len),
            (128, 64, 128 * 64 * 2, 128 * 64)
        );
        unsafe { i360_video_maps_free(maps) };
        let mut preview = std::mem::MaybeUninit::<I360Buffer>::uninit();
        assert_eq!(
            unsafe { i360_preview(file, preview.as_mut_ptr(), &mut error) },
            I360_OK
        );
        let preview = unsafe { preview.assume_init() };
        assert_eq!((preview.width, preview.height, preview.len), (2, 2, 12));
        unsafe { i360_buffer_free(preview) };
        unsafe { i360_free(file) };
    }

    #[test]
    fn maps_each_error_to_its_status() {
        let (code, file, error) = open("/nonexistent/IMG_1.insp");
        assert_eq!(code, I360_IO);
        assert!(file.is_null());
        let error = error.unwrap();
        assert!(error.starts_with("i/o error") && error.contains("IMG_1.insp"));
        let (code, _, error) = open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        assert_eq!(code, I360_UNSUPPORTED);
        assert!(error
            .unwrap()
            .starts_with("unsupported: no Insta360 trailer"));
        let (mut out, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(
            unsafe { i360_open(std::ptr::null(), &mut out, &mut error) },
            I360_INVALID_ARGUMENT
        );
        assert_eq!(take(error).unwrap(), "invalid argument: path is null");
        let (_, file, _) = open(FIXTURE);
        let pattern = vec![0u8; 64 * 32 * 3];
        let mut small = vec![0u8; 10];
        let code = unsafe {
            i360_stitch_into(
                file,
                pattern.as_ptr(),
                pattern.len(),
                64,
                32,
                3,
                0,
                32,
                small.as_mut_ptr(),
                small.len(),
                &mut error,
            )
        };
        assert_eq!(code, I360_INVALID_ARGUMENT);
        assert!(take(error)
            .unwrap()
            .starts_with("invalid argument: the output has 10 bytes"));
        // A source with the wrong size: the error is about the source, as on the JVM. The output has the correct size.
        let mut out = vec![0u8; pattern.len()];
        let code = unsafe {
            i360_stitch_into(
                file,
                pattern.as_ptr(),
                10,
                64,
                32,
                3,
                0,
                32,
                out.as_mut_ptr(),
                out.len(),
                &mut error,
            )
        };
        let photo = core::Image {
            width: 64,
            height: 32,
            channels: 3,
            data: &pattern[..10],
        };
        let expected = unsafe { &*file }.stitcher.photo(&photo, None).unwrap_err();
        assert_eq!(code, I360_INVALID_ARGUMENT);
        assert_eq!(take(error).unwrap(), expected.to_string());
        let code = unsafe {
            i360_stitch_into(
                file,
                pattern.as_ptr(),
                pattern.len(),
                -1,
                32,
                3,
                0,
                32,
                small.as_mut_ptr(),
                small.len(),
                &mut error,
            )
        };
        assert_eq!(
            (code, take(error).unwrap().as_str()),
            (
                I360_INVALID_ARGUMENT,
                "invalid argument: width must not be negative, it is -1"
            )
        );
        // Kotlin/Native gives a null output with the length 0 when the size is negative: the bridge reports the cause.
        let code = unsafe {
            i360_stitch_into(
                file,
                pattern.as_ptr(),
                pattern.len(),
                64,
                -32,
                3,
                0,
                -32,
                std::ptr::null_mut(),
                0,
                &mut error,
            )
        };
        assert_eq!(
            (code, take(error).unwrap().as_str()),
            (
                I360_INVALID_ARGUMENT,
                "invalid argument: height must not be negative, it is -32"
            )
        );
        let code = unsafe {
            i360_stitch_into(
                file,
                pattern.as_ptr(),
                pattern.len(),
                64,
                32,
                3,
                0,
                32,
                std::ptr::null_mut(),
                5,
                &mut error,
            )
        };
        assert_eq!(
            (code, take(error).unwrap().as_str()),
            (I360_INVALID_ARGUMENT, "invalid argument: a buffer is null")
        );
        unsafe { i360_free(file) };
    }

    #[test]
    fn each_option_of_a_bullet_time_recording_and_the_small_copy_work_through_the_c_api() {
        let path = c(&FIXTURE.replace("synthetic_x5.insp", "synthetic_bullet_time.insv"));
        let part = I360RecordingPart {
            path: path.as_ptr(),
            frame_count: 240,
            second_lens: std::ptr::null(),
        };
        let none = std::ptr::null_mut();
        // The first 7 values of the recording, and its frame 120.
        let stitched = |rolling_shutter, camera_trim, bullet_time_view, small_copy| unsafe {
            let options = I360RecordingOptions {
                stabilization: std::ptr::null(),
                start: f64::NAN,
                end: f64::NAN,
                rolling_shutter,
                camera_trim,
                bullet_time_view,
            };
            let mut recording = std::ptr::null_mut();
            let code = i360_recording_open(&part, 1, 30.0, &options, &mut recording, none);
            assert_eq!(code, I360_OK);
            let mut info = [0; 7];
            i360_recording_info(recording, info.as_mut_ptr(), 7);
            let options = I360VideoOptions {
                seam_model: std::ptr::null(),
                width: -1,
                scaled_lens_size: -1,
                small_copy,
                ten_bits: false,
                seam_flow: false,
                color_fusion: false,
                seam_mix: false,
            };
            let mut video = std::ptr::null_mut();
            let code = i360_video_new(recording, 64, &options, &mut video, none);
            assert_eq!(code, I360_OK);
            let picture: Vec<u8> = (0..64 * 128 * 3 / 2).map(|k| (k % 64 * 3) as u8).collect();
            let (data, len) = (picture.as_ptr(), picture.len());
            let mut out = std::mem::MaybeUninit::<I360Buffer>::uninit();
            let code = i360_video_frame(video, 120 - info[1], data, len, out.as_mut_ptr(), none);
            assert_eq!(code, I360_OK);
            let out = out.assume_init();
            let frame = std::slice::from_raw_parts(out.data, out.len).to_vec();
            i360_buffer_free(out);
            i360_video_free(video);
            i360_recording_free(recording);
            (info, frame)
        };
        let (info, usual) = stitched(true, true, false, false);
        assert_eq!(info, [240, 65, 138, 1, 0, 65, 202]);
        // Without the cut, frame 120 is the same.
        let (all, same) = stitched(true, false, false, false);
        assert_eq!(all, [240, 0, 240, 1, 1, -1, -1]);
        assert!(same == usual, "camera_trim");
        for (rolling_shutter, bullet_time_view, small_copy) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let (same, frame) = stitched(rolling_shutter, true, bullet_time_view, small_copy);
            assert_eq!(same, info);
            assert!(
                frame != usual,
                "{rolling_shutter} {bullet_time_view} {small_copy}"
            );
        }
    }

    /// A failed open writes NULL: the caller must never see an old or random pointer as a file.
    #[test]
    fn failed_open_writes_null() {
        let mut out = std::ptr::NonNull::<Handle>::dangling().as_ptr();
        let mut error = std::ptr::null_mut();
        let path = c("/nonexistent/IMG_1.insp");
        assert_eq!(
            unsafe { i360_open(path.as_ptr(), &mut out, &mut error) },
            I360_IO
        );
        assert!(out.is_null());
        take(error);
        let mut out = std::ptr::NonNull::<Handle>::dangling().as_ptr();
        assert_eq!(
            unsafe { i360_open(std::ptr::null(), &mut out, &mut error) },
            I360_INVALID_ARGUMENT
        );
        assert!(out.is_null());
        take(error);
    }

    #[test]
    fn unsupported_reason_of_null_is_null() {
        assert!(unsafe { i360_unsupported_reason(std::ptr::null()) }.is_null());
    }

    #[test]
    fn module_functions() {
        let filter = unsafe { CStr::from_ptr(i360_ffmpeg_filter()) }
            .to_str()
            .unwrap();
        assert!(filter.contains("maskedmerge"));
        let mut minutes = 0;
        assert!(unsafe {
            i360_camera_utc_offset_minutes(
                c("20260821105307").as_ptr(),
                1_787_280_787,
                &mut minutes,
            )
        });
        assert_eq!(minutes, 480);
        assert!(!unsafe {
            i360_camera_utc_offset_minutes(
                c("20260821050207").as_ptr(),
                1_787_280_787,
                &mut minutes,
            )
        });
        let mut error = std::ptr::null_mut();
        let code = unsafe {
            i360_add_spherical_metadata(
                c("/nonexistent/a.mp4").as_ptr(),
                c("/nonexistent/b.mp4").as_ptr(),
                &mut error,
            )
        };
        assert_eq!(code, I360_IO);
        assert!(take(error).is_some());
    }

    /// The header and this file must agree on the status codes.
    #[test]
    fn header_has_the_same_status_codes() {
        let header = include_str!("../include/insta360_stitch.h");
        for (name, value) in [
            ("I360_OK", I360_OK),
            ("I360_UNSUPPORTED", I360_UNSUPPORTED),
            ("I360_IO", I360_IO),
            ("I360_INVALID_ARGUMENT", I360_INVALID_ARGUMENT),
            ("I360_PANIC", I360_PANIC),
        ] {
            assert!(
                header.contains(&format!("#define {name} {value}\n")),
                "{name} in the header"
            );
        }
    }
}
