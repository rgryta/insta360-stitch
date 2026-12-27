//! The C API, for iOS (Kotlin/Native cinterop). `include/insta360_stitch.h` declares it.
//!
//! Each fallible function returns a status (`I360_OK` or an error code) and writes the error message to `*error`.
//! Free the message with `i360_string_free`. A null pointer or a string that is not UTF-8 is `I360_INVALID_ARGUMENT`.

use std::ffi::{c_char, CStr, CString};
use std::sync::LazyLock;

use crate::{
    add_spherical_metadata, core, guarded, invalid, photo_band, size, DefringeHandle, Failure,
    Handle,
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
unsafe fn write_values(values: &[f64], out: *mut f64, len: usize) -> usize {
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
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: as the function contract says.
            let gpx = unsafe { file_arg(file) }?.gpx(smooth)?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = gpx.map_or(std::ptr::null_mut(), string) };
            Ok(())
        }),
        error,
    )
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
    status(
        guarded(|| {
            if out.is_null() {
                return Err(invalid("out is null"));
            }
            // SAFETY: as the function contract says.
            let (width, height, rgb) = unsafe { file_arg(file) }?.preview()?;
            // SAFETY: `out` is not null and valid.
            unsafe { *out = buffer(rgb, width, height) };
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
