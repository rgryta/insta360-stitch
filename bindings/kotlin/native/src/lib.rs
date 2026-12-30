//! The native bridge of the Kotlin and Java bindings. The JNI functions are for Android and the JVM. The C API is
//! for iOS (Kotlin/Native cinterop). Both call the same functions in this file, thus they agree.

use std::borrow::Cow;
#[cfg(all(unix, not(target_os = "ios")))]
use std::fs::File;
use std::io::BufReader;
use std::sync::{Arc, Mutex};

use insta360_stitch as core;

#[cfg(target_os = "android")]
mod bitmap;
mod capi;
#[cfg(not(target_os = "ios"))]
mod jni;
mod video;

/// An open Insta360 file. Kotlin keeps a pointer to it, and frees it one time.
pub struct Handle {
    source: Source,
    stitcher: Arc<core::Stitcher>,
}

/// A block denoise. Kotlin keeps a pointer to it, and frees it one time. The Kotlin class makes the calls one after
/// the other (the frames have an order); the mutex makes a wrong call safe. JVM and Android only (no C API yet).
#[cfg(not(target_os = "ios"))]
pub struct DenoiseHandle {
    denoiser: Mutex<core::Denoiser>,
    /// The name of the GPU and the reason for the processor, copied at the start: a read does not wait for a filter.
    gpu: Option<String>,
    gpu_reason: Option<String>,
}

/// A fringe filter. Kotlin keeps a pointer to it, and frees it one time. The mutex is as in `DenoiseHandle`.
pub struct DefringeHandle(Mutex<core::Defringer>);

/// Where the preview is read from.
enum Source {
    Path(String),
    /// A duplicated file descriptor (Android `content://` files). It shares the file position with the descriptor of
    /// the app, thus the bridge reads it only with positioned reads (`PositionedReader`).
    #[cfg(all(unix, not(target_os = "ios")))]
    File(File),
}

/// Reads a file with positioned reads (`pread`) and an own position. The file position of the descriptor does not
/// change: an app that reads the same descriptor (for example with `BitmapFactory.decodeFileDescriptor`) is not
/// disturbed, and two readers do not need a lock.
#[cfg(all(unix, not(target_os = "ios")))]
struct PositionedReader<F> {
    file: F,
    position: u64,
}

#[cfg(all(unix, not(target_os = "ios")))]
impl<F: std::borrow::Borrow<File>> std::io::Read for PositionedReader<F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::os::unix::fs::FileExt;
        let read = self.file.borrow().read_at(buf, self.position)?;
        self.position += read as u64;
        Ok(read)
    }
}

#[cfg(all(unix, not(target_os = "ios")))]
impl<F: std::borrow::Borrow<File>> std::io::Seek for PositionedReader<F> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        use std::io::SeekFrom;
        let (base, offset) = match to {
            SeekFrom::Start(position) => (0, position as i128),
            SeekFrom::Current(offset) => (self.position, offset as i128),
            SeekFrom::End(offset) => (self.file.borrow().metadata()?.len(), offset as i128),
        };
        let position = u64::try_from(base as i128 + offset).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before the start of the file",
            )
        })?;
        self.position = position;
        Ok(position)
    }
}

/// Duplicates a descriptor of the app: the app can then close its own.
#[cfg(all(unix, not(target_os = "ios")))]
fn duplicate(fd: i32) -> Result<File, Failure> {
    use std::os::fd::BorrowedFd;
    if fd < 0 {
        return Err(invalid(format!("the file descriptor {fd} is not valid")));
    }
    // SAFETY: the caller keeps `fd` open during this call. The duplicate does not depend on it after the call.
    let owned = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned();
    Ok(File::from(owned.map_err(core::Error::Io)?))
}

/// The result of a bridge call: a core error or a panic. JNI and C map it to their own errors.
pub enum Failure {
    Core(core::Error),
    Panic,
}

impl From<core::Error> for Failure {
    fn from(error: core::Error) -> Self {
        Failure::Core(error)
    }
}

/// Runs `f`. If it panics, the panic becomes `Failure::Panic`. A panic must not cross the FFI boundary.
fn guarded<T>(f: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(Err(Failure::Panic))
}

fn invalid(reason: impl Into<String>) -> Failure {
    Failure::Core(core::Error::InvalidArgument(reason.into()))
}

/// Converts a Kotlin `Int` to `usize`. A negative value is an error in the calling code.
fn size(value: i32, name: &str) -> Result<usize, Failure> {
    usize::try_from(value)
        .map_err(|_| invalid(format!("{name} must not be negative, it is {value}")))
}

/// The GPS track for Kotlin: the UTC time (ms), the latitude, the longitude and the altitude of each point.
fn gps_values(track: &[core::GpsFix]) -> Vec<f64> {
    track
        .iter()
        .flat_map(|p| [p.time_ms() as f64, p.latitude, p.longitude, p.altitude_m])
        .collect()
}

/// Converts the Kotlin arguments of a photo stitch: gives the photo and the band `(first_row, rows)`.
fn photo_band(
    raw: &[u8],
    width: i32,
    height: i32,
    channels: i32,
    first_row: i32,
    rows: i32,
) -> Result<(core::Image<'_>, (usize, usize)), Failure> {
    let source = core::Image {
        width: size(width, "width")?,
        height: size(height, "height")?,
        channels: size(channels, "channels")?,
        data: raw,
    };
    Ok((source, (size(first_row, "firstRow")?, size(rows, "rows")?)))
}

/// The remap planes for ffmpeg: x0, y0, x1 and y1 as little-endian `u16`, then the mask.
pub struct Maps {
    pub width: usize,
    pub height: usize,
    pub planes: [Vec<u8>; 4],
    pub mask: Vec<u8>,
}

impl Handle {
    /// Reads the trailer of the file at `path`. `gpu` is for the full photos.
    fn open(path: String, gpu: core::GpuMode) -> Result<Handle, Failure> {
        let file = core::open_file(&path)?;
        let trailer = core::read_trailer(&mut BufReader::new(file))?;
        Ok(Handle {
            source: Source::Path(path),
            stitcher: Arc::new(core::Stitcher::new(trailer).with_gpu(gpu)),
        })
    }

    /// Reads the trailer of an open file. The handle keeps its own duplicate of the descriptor, thus the caller can
    /// close its descriptor.
    #[cfg(all(unix, not(target_os = "ios")))]
    fn open_fd(fd: i32, gpu: core::GpuMode) -> Result<Handle, Failure> {
        let file = duplicate(fd)?;
        let reader = PositionedReader {
            file: &file,
            position: 0,
        };
        let trailer = core::read_trailer(&mut BufReader::new(reader))?;
        Ok(Handle {
            source: Source::File(file),
            stitcher: Arc::new(core::Stitcher::new(trailer).with_gpu(gpu)),
        })
    }

    fn unsupported_reason(&self) -> Option<&str> {
        self.stitcher.unsupported_reason()
    }

    fn local_time(&self) -> Option<&str> {
        self.stitcher.trailer.local_time.as_deref()
    }

    fn camera(&self) -> Option<&str> {
        self.stitcher.trailer.camera.as_deref()
    }

    fn recording_mode(&self) -> Option<&str> {
        self.stitcher.trailer.recording_mode()
    }

    fn offset_state(&self) -> i32 {
        u64::from(self.stitcher.trailer.offset_state) as i32
    }

    fn is_pure_video(&self) -> bool {
        self.stitcher.trailer.is_pure_video()
    }

    fn studio_denoises(&self) -> bool {
        self.stitcher.trailer.studio_denoises()
    }

    /// The ISO that was set by hand, or 0 for auto exposure.
    fn iso(&self) -> i32 {
        self.stitcher
            .trailer
            .iso
            .and_then(|iso| i32::try_from(iso).ok())
            .unwrap_or(0)
    }

    fn gps_track(&self, smooth: bool) -> Vec<f64> {
        gps_values(&self.stitcher.trailer.gps_track(smooth))
    }

    fn gpx(&self, smooth: bool) -> Result<Option<String>, Failure> {
        Ok(self.stitcher.trailer.gpx(smooth)?)
    }

    /// Merges the photos of an HDR bracket and stitches the result.
    fn stitch_bracket(
        &self,
        photos: Vec<Cow<[u8]>>,
        width: i32,
        height: i32,
    ) -> Result<Vec<u8>, Failure> {
        let (width, height) = (size(width, "width")?, size(height, "height")?);
        Ok(self.stitcher.photo_of_bracket(photos, width, height)?)
    }

    /// The denoise setting of Insta360 Studio for this video: the knee and the limit. iOS has no denoiser.
    #[cfg(not(target_os = "ios"))]
    fn denoise_settings(&self, lens_size: i32, fps: f64) -> Result<(f32, i32), Failure> {
        let s = self
            .stitcher
            .trailer
            .denoise_settings(size(lens_size, "lensSize")?, fps);
        Ok((s.knee, s.limit))
    }

    fn preview_size(&self) -> Option<(u32, u32)> {
        self.stitcher.trailer.preview_size()
    }

    /// Gives the width, the height and the RGB data of the preview that the camera stitched.
    fn preview(&self) -> Result<(u32, u32, Vec<u8>), Failure> {
        let preview = match &self.source {
            Source::Path(path) => {
                let file = core::open_file(path)?;
                core::read_preview(&mut BufReader::new(file), &self.stitcher.trailer)?
            }
            #[cfg(all(unix, not(target_os = "ios")))]
            Source::File(file) => {
                let reader = PositionedReader { file, position: 0 };
                core::read_preview(&mut BufReader::new(reader), &self.stitcher.trailer)?
            }
        };
        Ok((preview.width, preview.height, core::preview_rgb(&preview)))
    }

    /// Stitches the rows `band` (`(first_row, rows)`) of the photo directly into `out`, which has the size of the band.
    /// There is no copy: Android gives the pixels of its bitmaps, iOS gives a pinned array.
    fn stitch_into(
        &self,
        source: &core::Image,
        band: (usize, usize),
        out: &mut [u8],
    ) -> Result<(), Failure> {
        // A photo with a wrong size is the first error, as in the other forms.
        let len = core::photo_len(source, Some(band))?;
        if out.len() != len {
            return Err(invalid(format!(
                "the output has {} bytes, the stitched rows have {len}",
                out.len()
            )));
        }
        Ok(self.stitcher.photo_into(source, band.0, out)?)
    }

    /// Makes the remap planes. `width` is `None` for the default width.
    fn video_maps(
        &self,
        lens_width: i32,
        lens_height: i32,
        width: Option<i32>,
    ) -> Result<Maps, Failure> {
        let width = width.map(|width| size(width, "width")).transpose()?;
        let maps = self.stitcher.video_maps(
            size(lens_width, "lensWidth")?,
            size(lens_height, "lensHeight")?,
            width,
        )?;
        let (width, height) = (maps.width, maps.height);
        let (planes, mask) = maps.into_le_bytes();
        Ok(Maps {
            width,
            height,
            planes,
            mask,
        })
    }
}

#[cfg(not(target_os = "ios"))]
impl DenoiseHandle {
    /// A denoise with the fixed setting, or with `settings` (the knee and the limit), times `strength`.
    fn new(
        width: i32,
        height: i32,
        strength: f32,
        settings: Option<(f32, i32)>,
        gpu: core::GpuMode,
        ten_bits: bool,
    ) -> Result<DenoiseHandle, Failure> {
        let (width, height) = (size(width, "width")?, size(height, "height")?);
        let settings = settings.map(|(knee, limit)| core::DenoiseSettings { knee, limit });
        let make = match ten_bits {
            true => core::Denoiser::with_ten_bits,
            false => core::Denoiser::with_gpu,
        };
        let denoiser = make(width, height, strength, settings, gpu)?;
        Ok(DenoiseHandle {
            gpu: denoiser.gpu().map(str::to_string),
            gpu_reason: denoiser.gpu_reason().map(str::to_string),
            denoiser: Mutex::new(denoiser),
        })
    }

    /// Pushes `frame`, or finishes for `None`. Gives the filtered frame when one is ready.
    fn step(&self, frame: Option<&[u8]>) -> Result<Option<Vec<u8>>, Failure> {
        let mut denoiser = self.denoiser.lock().map_err(|_| Failure::Panic)?;
        Ok(denoiser.step(frame)?)
    }
}

impl DefringeHandle {
    fn new(width: i32, height: i32, ten_bits: bool) -> Result<DefringeHandle, Failure> {
        let filter = core::Defringer::new(size(width, "width")?, size(height, "height")?)?;
        Ok(DefringeHandle(Mutex::new(if ten_bits {
            filter.with_ten_bits()
        } else {
            filter
        })))
    }

    /// Filters the next frame in its buffer.
    fn apply(&self, frame: &mut [u8]) -> Result<(), Failure> {
        let mut filter = self.0.lock().map_err(|_| Failure::Panic)?;
        Ok(filter.apply(frame)?)
    }
}

/// Copies the MP4 file at `input` to `output` and adds the 360 video metadata.
fn add_spherical_metadata(input: &str, output: &str) -> Result<(), Failure> {
    Ok(core::write_spherical_mp4_file(
        input.as_ref(),
        output.as_ref(),
    )?)
}

/// Writes `synthetic_video.insv` with the header of a video before it to a new file `name`, and gives its path. The header
/// has two lens streams of 64 x 64 pixels with 3 frames at 10 fps.
#[cfg(test)]
fn video_with_header(name: &str) -> std::path::PathBuf {
    let make = |kind: &[u8; 4], parts: &[&[u8]]| {
        let body = parts.concat();
        [&(8 + body.len() as u32).to_be_bytes(), &kind[..], &body].concat()
    };
    let int = |value: u32| value.to_be_bytes();
    let entry = make(b"hvc1", &[&[0; 24], &int(64 << 16 | 64), &[0; 50]]);
    let stsd = make(b"stsd", &[&int(0), &int(1), &entry]);
    let stts = make(b"stts", &[&int(0), &int(1), &int(3), &int(1)]);
    let minf = make(b"minf", &[&make(b"stbl", &[&stsd, &stts])]);
    let hdlr = make(b"hdlr", &[&[0; 8], b"vide", &[0; 13]]);
    let mdhd = make(b"mdhd", &[&[0; 12], &int(10), &[0; 8]]);
    let trak = make(b"trak", &[&make(b"mdia", &[&mdhd, &hdlr, &minf])]);
    let video = include_bytes!("../../../../tests/fixtures/synthetic_video.insv");
    let path = std::env::temp_dir().join(format!("insta360-{}-{name}", std::process::id()));
    std::fs::write(
        &path,
        [&make(b"moov", &[&trak, &trak]), &video[..]].concat(),
    )
    .unwrap();
    path
}

#[cfg(all(test, unix, not(target_os = "ios")))]
mod tests {
    use std::io::{Seek, SeekFrom};
    use std::os::fd::AsRawFd;

    use super::{core, video::RecordingHandle, Handle};

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../tests/fixtures/synthetic_x5.insp"
    );

    /// The app reads the same descriptor: open and preview must not move its file position.
    #[test]
    fn open_fd_does_not_move_the_file_position() {
        let mut file = std::fs::File::open(FIXTURE).unwrap();
        file.seek(SeekFrom::Start(100)).unwrap();
        let handle = Handle::open_fd(file.as_raw_fd(), core::GpuMode::Auto)
            .ok()
            .unwrap();
        assert_eq!(file.stream_position().unwrap(), 100);
        assert_eq!(handle.preview().ok().unwrap().0, 2);
        assert_eq!(file.stream_position().unwrap(), 100);
    }

    /// The app can have the right to read an open file, but not to open it again.
    #[test]
    fn a_recording_reads_an_open_file_and_does_not_open_it_again() {
        use std::os::unix::fs::PermissionsExt;
        let open = |path: &str| {
            // The number of frames and the frame rate come from the header of the file.
            let parts = vec![(path.to_string(), -1, None)];
            let recording = RecordingHandle::open(parts, None, None, Default::default());
            let recording = recording.ok().expect("cannot open the recording");
            (recording.streams(), recording.info)
        };
        let path = super::video_with_header("fd.insv");
        let info = open(path.to_str().unwrap());
        assert_eq!((info.0[0], info.1[0]), (10.0, 3));
        let mut file = std::fs::File::open(&path).unwrap();
        file.seek(SeekFrom::Start(100)).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o000)).unwrap();
        let by_descriptor = open(&format!("/proc/self/fd/{}", file.as_raw_fd()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(by_descriptor, info);
        assert_eq!(file.stream_position().unwrap(), 100);
    }
}
