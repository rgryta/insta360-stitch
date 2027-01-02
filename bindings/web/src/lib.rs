//! The WebAssembly module of the web package. `index.js` is its only caller.
//!
//! A function that can fail returns 0 for an error. Its result, or the text of the error, is then in the memory of the
//! module from `result_data` with `result_len` bytes, until the next call.

use std::cell::RefCell;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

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

/// The place of a dive case: 1 is under water, 2 is above water and 0 is no value.
fn dive_case_of(place: u32) -> Option<core::DiveCase> {
    match place {
        1 => Some(core::DiveCase::Underwater),
        2 => Some(core::DiveCase::AboveWater),
        _ => None,
    }
}

/// # Safety
/// `trailer` points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn file_open(
    trailer: *const u8,
    len: usize,
    dive_case: u32,
) -> *mut core::Stitcher {
    // SAFETY: as the function contract says.
    let trailer = unsafe { std::slice::from_raw_parts(trailer, len) };
    handle(core::parse_trailer(trailer).map(|mut trailer| {
        trailer.dive_case = dive_case_of(dive_case).unwrap_or_default();
        core::Stitcher::new(trailer)
    }))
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

/// The parts of a video file that JavaScript gave. A read of another part fails, and `missing` keeps its place: the
/// caller then adds that part and tries again. Thus the module never holds the pictures of the video.
pub struct Source {
    size: u64,
    at: u64,
    parts: Vec<(u64, Vec<u8>)>,
    missing: Option<(u64, u64)>,
}

impl Read for Source {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.size || out.is_empty() {
            return Ok(0);
        }
        let part = self.parts.iter().find_map(|(start, bytes)| {
            bytes
                .get(self.at.checked_sub(*start)? as usize..)
                .filter(|rest| !rest.is_empty())
        });
        let Some(part) = part else {
            let length = (out.len() as u64).min(self.size - self.at);
            self.missing.get_or_insert((self.at, length));
            return Err(io::Error::other("this part of the file is not loaded"));
        };
        let length = part.len().min(out.len());
        out[..length].copy_from_slice(&part[..length]);
        self.at += length as u64;
        Ok(length)
    }
}

impl Seek for Source {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.size.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

#[no_mangle]
pub extern "C" fn source_new(size: f64) -> *mut Source {
    Box::into_raw(Box::new(Source {
        size: size as u64,
        at: 0,
        parts: Vec::new(),
        missing: None,
    }))
}

/// # Safety
/// `source` is from `source_new`, and nothing uses it.
#[no_mangle]
pub unsafe extern "C" fn source_free(source: *mut Source) {
    // SAFETY: as the function contract says.
    drop(unsafe { Box::from_raw(source) });
}

/// Adds the bytes of the file from `start`.
///
/// # Safety
/// `source` is from `source_new`. `bytes` points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn source_add(source: *mut Source, start: f64, bytes: *const u8, len: usize) {
    // SAFETY: as the function contract says.
    let (source, bytes) = unsafe { (&mut *source, std::slice::from_raw_parts(bytes, len)) };
    source.parts.push((start as u64, bytes.to_vec()));
    source.missing = None;
}

/// Gives the start and the length of the part that the last `recording_open` needs (2 `f64`). Returns 0 if it has all.
///
/// # Safety
/// `source` is from `source_new`.
#[no_mangle]
pub unsafe extern "C" fn source_missing(source: *const Source) -> u32 {
    // SAFETY: as the function contract says.
    let Some((start, length)) = (unsafe { &*source }).missing else {
        return 0;
    };
    give(
        [start, length]
            .iter()
            .flat_map(|&n| (n as f64).to_le_bytes())
            .collect(),
    );
    1
}

/// Opens the recording of one file, or of one file for each lens. The result counts only when `source_missing` gives 0
/// for the sources: a part that is not loaded does not always give an error.
///
/// # Safety
/// The sources are from `source_new`. `second_lens` can be null.
#[no_mangle]
pub unsafe extern "C" fn recording_open(
    source: *mut Source,
    second_lens: *mut Source,
    dive_case: u32,
) -> *mut core::Recording {
    // SAFETY: as the function contract says.
    let (file, second_lens) = unsafe { (&mut *source, second_lens.as_mut()) };
    // A page shows the time of the file, thus no part of the recording is cut.
    let options = core::RecordingOptions {
        camera_trim: false,
        dive_case: dive_case_of(dive_case),
        ..Default::default()
    };
    let name = "the recording".to_owned();
    handle(
        core::RecordingPart::new(name, file, second_lens, None)
            .and_then(|part| core::Recording::open(&mut [part], None, &options)),
    )
}

/// # Safety
/// `recording` is from `recording_open`, and nothing uses it.
#[no_mangle]
pub unsafe extern "C" fn recording_free(recording: *mut core::Recording) {
    // SAFETY: as the function contract says.
    drop(unsafe { Box::from_raw(recording) });
}

/// The properties of `Recording` as JSON, and `tracks`: the positions of the video tracks in the file of `source`.
///
/// # Safety
/// `recording` is from `recording_open` with this `source`.
#[no_mangle]
pub unsafe extern "C" fn recording_info(
    recording: *const core::Recording,
    source: *mut Source,
) -> u32 {
    // SAFETY: as the function contract says.
    let (recording, source) = unsafe { (&*recording, &mut *source) };
    status(core::video_tracks(source).map(|tracks| {
        let streams = recording.streams.as_ref();
        let info = serde_json::json!({
            "fps": recording.fps,
            "frameCount": recording.frame_count,
            "lensSize": streams.map(|streams| streams.size),
            "lensHeight": streams.map(|streams| streams.height),
            "sideBySide": streams.is_some_and(|streams| streams.side_by_side),
            "notes": recording.notes,
            "tracks": tracks,
        });
        info.to_string().into_bytes()
    }))
}

/// # Safety
/// `recording` is from `recording_open`.
#[no_mangle]
pub unsafe extern "C" fn recording_view(recording: *const core::Recording) -> *mut core::LiveView {
    // SAFETY: as the function contract says.
    let recording = unsafe { &*recording };
    let (size, small) = (recording.streams.as_ref()).map_or((0, false), |streams| {
        (streams.size, streams.is_small_copy())
    });
    let rotations = recording.rotations.clone();
    handle(core::LiveView::video(
        &recording.stitcher,
        rotations,
        size,
        small,
    ))
}

/// # Safety
/// `view` is from `view_new` or `recording_view`, and nothing uses it.
#[no_mangle]
pub unsafe extern "C" fn view_free(view: *mut core::LiveView) {
    // SAFETY: as the function contract says.
    drop(unsafe { Box::from_raw(view) });
}

/// # Safety
/// `view` is from `view_new` or `recording_view`. `directions` is from `input_new` and has `len` numbers.
#[no_mangle]
pub unsafe extern "C" fn view_points(
    view: *const core::LiveView,
    directions: *const f32,
    len: usize,
    frame: usize,
) -> u32 {
    // SAFETY: as the function contract says.
    let (view, directions) = unsafe { (&*view, std::slice::from_raw_parts(directions, len)) };
    status(view.points(frame, directions).map(floats))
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
