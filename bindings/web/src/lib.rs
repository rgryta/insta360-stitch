//! The WebAssembly module of the web package. `index.js` is its only caller.
//!
//! A function that can fail returns 0 for an error. Its result, or the text of the error, is then in the memory of the
//! module from `result_data` with `result_len` bytes, until the next call.

use std::cell::RefCell;
use std::io::Cursor;

use insta360_stitch as core;

thread_local! {
    static RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn give(bytes: Vec<u8>) {
    RESULT.set(bytes);
}

/// Puts the bytes, or the text of the error, in `RESULT`. Returns 1, or 0 for an error.
fn status(result: core::Result<Vec<u8>>) -> u32 {
    let ok = result.is_ok();
    give(result.unwrap_or_else(|error| error.to_string().into_bytes()));
    ok.into()
}

/// Gives an object to JavaScript, or null and the text of the error.
fn handle<T>(result: core::Result<T>) -> *mut T {
    match result {
        Ok(value) => Box::into_raw(Box::new(value)),
        Err(error) => {
            give(error.to_string().into_bytes());
            std::ptr::null_mut()
        }
    }
}

fn floats(values: Vec<f32>) -> Vec<u8> {
    values.into_iter().flat_map(f32::to_le_bytes).collect()
}

#[no_mangle]
pub extern "C" fn result_data() -> *const u8 {
    RESULT.with_borrow(|bytes| bytes.as_ptr())
}

#[no_mangle]
pub extern "C" fn result_len() -> usize {
    RESULT.with_borrow(Vec::len)
}

/// Memory for an input, with the alignment of `f32`. Null if there is not sufficient memory.
#[no_mangle]
pub extern "C" fn input_new(len: usize) -> *mut u8 {
    let mut words: Vec<u32> = Vec::new();
    match words.try_reserve_exact(len.div_ceil(4)) {
        Ok(()) => {
            words.extend(std::iter::repeat_n(0, len.div_ceil(4)));
            Box::into_raw(words.into_boxed_slice()).cast()
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// # Safety
/// `data` is from `input_new(len)` and nothing uses it.
#[no_mangle]
pub unsafe extern "C" fn input_free(data: *mut u32, len: usize) {
    let words = std::ptr::slice_from_raw_parts_mut(data, len.div_ceil(4));
    // SAFETY: as the function contract says.
    drop(unsafe { Box::from_raw(words) });
}

/// The length of the trailer from the last `TAIL_LENGTH` bytes of a file of `file_size` bytes, or 0 for an error.
///
/// # Safety
/// `tail` points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn trailer_length(tail: *const u8, len: usize, file_size: f64) -> f64 {
    // SAFETY: as the function contract says.
    let tail = unsafe { std::slice::from_raw_parts(tail, len) };
    match core::trailer_length(tail, file_size as u64) {
        Ok(length) => length as f64,
        Err(error) => {
            give(error.to_string().into_bytes());
            0.0
        }
    }
}

/// # Safety
/// `trailer` points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn file_open(trailer: *const u8, len: usize) -> *mut core::Stitcher {
    // SAFETY: as the function contract says.
    let trailer = unsafe { std::slice::from_raw_parts(trailer, len) };
    handle(core::parse_trailer(trailer).map(core::Stitcher::new))
}

/// # Safety
/// `file` is from `file_open`, and nothing uses it.
#[no_mangle]
pub unsafe extern "C" fn file_free(file: *mut core::Stitcher) {
    // SAFETY: as the function contract says.
    drop(unsafe { Box::from_raw(file) });
}

/// The properties of `Insta360File` as JSON.
///
/// # Safety
/// `file` is from `file_open`.
#[no_mangle]
pub unsafe extern "C" fn file_info(file: *const core::Stitcher) {
    // SAFETY: as the function contract says.
    let file = unsafe { &*file };
    let trailer = &file.trailer;
    let info = serde_json::json!({
        "camera": trailer.camera,
        "recordingMode": trailer.recording_mode(),
        "localTime": trailer.local_time,
        "accessory": trailer.accessory(),
        "isHdr": trailer.is_hdr(),
        "unsupportedReason": file.unsupported_reason(),
    });
    give(info.to_string().into_bytes());
}

/// # Safety
/// `file` is from `file_open`. `raw` points to `width * height * channels` bytes.
#[no_mangle]
pub unsafe extern "C" fn stitch(
    file: *const core::Stitcher,
    raw: *const u8,
    width: usize,
    height: usize,
    channels: usize,
    first_row: usize,
    rows: usize,
) -> u32 {
    let source = core::Image {
        width,
        height,
        channels,
        // SAFETY: as the function contract says.
        data: unsafe { std::slice::from_raw_parts(raw, width * height * channels) },
    };
    // SAFETY: as the function contract says.
    status(unsafe { &*file }.photo(&source, Some((first_row, rows))))
}

/// # Safety
/// `file` is from `file_open`.
#[no_mangle]
pub unsafe extern "C" fn view_new(
    file: *const core::Stitcher,
    lens_size: usize,
) -> *mut core::LiveView {
    // SAFETY: as the function contract says.
    handle(core::LiveView::photo(unsafe { &*file }, lens_size))
}

/// # Safety
/// `view` is from `view_new`, and nothing uses it.
#[no_mangle]
pub unsafe extern "C" fn view_free(view: *mut core::LiveView) {
    // SAFETY: as the function contract says.
    drop(unsafe { Box::from_raw(view) });
}

/// # Safety
/// `view` is from `view_new`. `directions` is from `input_new` and has `len` numbers.
#[no_mangle]
pub unsafe extern "C" fn view_points(
    view: *const core::LiveView,
    directions: *const f32,
    len: usize,
) -> u32 {
    // SAFETY: as the function contract says.
    let (view, directions) = unsafe { (&*view, std::slice::from_raw_parts(directions, len)) };
    status(view.points(0, directions).map(floats))
}

#[no_mangle]
pub extern "C" fn view_directions(
    yaw: f64,
    pitch: f64,
    fov: f64,
    aspect: f64,
    columns: usize,
    rows: usize,
) -> u32 {
    status(core::view_directions(yaw, pitch, fov, aspect, columns, rows).map(floats))
}

/// # Safety
/// `jpeg` points to `jpeg_len` bytes and `source` to `source_len` bytes.
#[no_mangle]
pub unsafe extern "C" fn add_photo_metadata(
    jpeg: *const u8,
    jpeg_len: usize,
    source: *const u8,
    source_len: usize,
) -> u32 {
    // SAFETY: as the function contract says.
    let (jpeg, source) = unsafe {
        (
            std::slice::from_raw_parts(jpeg, jpeg_len),
            std::slice::from_raw_parts(source, source_len),
        )
    };
    status(core::add_photo_metadata(jpeg, Cursor::new(source)))
}
