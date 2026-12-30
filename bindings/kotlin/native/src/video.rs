//! The recordings and the video stitcher, for JNI and for the C API.

use std::fs::File;
use std::io::BufReader;
use std::sync::{Arc, Mutex};

use crate::{core, invalid, size, Failure};

/// The camera data of a recording. Kotlin keeps a pointer to it, and frees it one time.
pub struct RecordingHandle {
    stitcher: Arc<core::Stitcher>,
    rotations: Arc<[core::FrameRotation]>,
    /// See `RecordingInfo` in Recording.kt: the number of frames, the first frame and the number of frames of the
    /// range, `file_times`, `to_end`, the Bullet Time cut (or -1, -1), then the number of frames of each part.
    pub info: Vec<i32>,
    pub notes: Vec<String>,
}

/// A video stitcher. Kotlin keeps a pointer to it, and frees it one time. The mutex is as in `DenoiseHandle`.
pub struct VideoHandle {
    video: Mutex<core::VideoStitcher>,
    /// The width and the height of an output frame, then the number of bytes of an input and of an output frame.
    pub sizes: [i32; 4],
    /// The name of the GPU and the reason for the processor, as in `DenoiseHandle`. iOS has no GPU.
    #[cfg(not(target_os = "ios"))]
    pub gpu: Option<String>,
    #[cfg(not(target_os = "ios"))]
    pub gpu_reason: Option<String>,
}

/// The lens positions for a live view. Kotlin keeps a pointer to it, and frees it one time.
pub struct LiveHandle {
    frames: core::FrameStitcher,
    rotations: Arc<[core::FrameRotation]>,
}

/// A file of a recording: the path, the number of frames and the file with lens 1.
pub type Part = (String, i32, Option<String>);

/// The options of a video stitcher that are not in `core::FrameOptions` in the same form. -1 is the default size.
pub struct VideoArgs {
    pub width: i32,
    pub scaled_lens_size: i32,
    /// See `core::SeamModel::named`.
    pub seam_model: Option<String>,
}

/// A size of the options: -1 is no value. (Kotlin refuses a -1 of the caller.)
fn optional(value: i32, name: &str) -> Result<Option<usize>, Failure> {
    (value != -1).then(|| size(value, name)).transpose()
}

/// A time of the options: NaN is no value. (Kotlin refuses a NaN of the caller.)
pub fn seconds(value: f64) -> Option<f64> {
    (!value.is_nan()).then_some(value)
}

/// Opens a file of a recording. `/proc/self/fd/<n>` is an open file of the app (Android `content://` files): the app can
/// read it, but not always open it again. See `PositionedReader`.
#[cfg(all(unix, not(target_os = "ios")))]
fn open_part(path: &str) -> Result<BufReader<crate::PositionedReader<File>>, Failure> {
    let fd = path.strip_prefix("/proc/self/fd/");
    let file = match fd.and_then(|fd| fd.parse().ok()) {
        Some(fd) => crate::duplicate(fd)?,
        None => core::open_file(path)?,
    };
    Ok(BufReader::new(crate::PositionedReader {
        file,
        position: 0,
    }))
}

#[cfg(not(all(unix, not(target_os = "ios"))))]
fn open_part(path: &str) -> Result<BufReader<File>, Failure> {
    Ok(BufReader::new(core::open_file(path)?))
}

/// A number for Kotlin, where an array has at most `Int.MAX_VALUE` elements.
fn int(value: usize) -> Result<i32, Failure> {
    i32::try_from(value).map_err(|_| invalid("the video is too large"))
}

impl RecordingHandle {
    /// Reads the files. `stabilization` has priority over the value in `options`: `None` is the default of Studio.
    pub fn open(
        parts: Vec<Part>,
        fps: f64,
        stabilization: Option<&str>,
        mut options: core::RecordingOptions,
    ) -> Result<RecordingHandle, Failure> {
        options.stabilization = stabilization.map(str::parse).transpose()?;
        let mut files = Vec::new();
        for (path, frames, second_lens) in parts {
            let frames = size(frames, "frameCount")?;
            let file = open_part(&path)?;
            let second_lens = second_lens.as_deref().map(open_part).transpose()?;
            files.push(core::RecordingPart::new(path, file, second_lens, frames)?);
        }
        let recording = core::Recording::open(&mut files, fps, &options)?;
        let cut = match recording.bullet_time_cut {
            Some((first, last)) => [int(first)?, int(last)?],
            None => [-1, -1],
        };
        let mut info = vec![
            int(recording.frame_count)?,
            int(recording.first)?,
            int(recording.rotations.len())?,
            recording.file_times.into(),
            recording.to_end.into(),
            cut[0],
            cut[1],
        ];
        for frames in recording.part_frames {
            info.push(int(frames)?);
        }
        Ok(RecordingHandle {
            stitcher: Arc::new(recording.stitcher),
            rotations: recording.rotations.into(),
            info,
            notes: recording.notes,
        })
    }

    /// The row of a lens stream in its square, or -1 for a square stream.
    pub fn band_offset(&self, lens_width: i32, lens_height: i32) -> Result<i32, Failure> {
        let (width, height) = (
            size(lens_width, "lensWidth")?,
            size(lens_height, "lensHeight")?,
        );
        core::band_offset(&self.stitcher.trailer, width, height)?.map_or(Ok(-1), int)
    }

    /// A stitcher for the frames of the range. It does not need this recording after the call.
    pub fn video_stitcher(
        &self,
        lens_size: i32,
        args: VideoArgs,
        frames: core::FrameOptions,
        options: &core::VideoStitcherOptions,
    ) -> Result<VideoHandle, Failure> {
        let frames = core::FrameOptions {
            width: optional(args.width, "width")?,
            scaled_lens_size: optional(args.scaled_lens_size, "scaledLensSize")?,
            seam_model: args.seam_model.map(core::SeamModel::named).transpose()?,
            ..frames
        };
        let lens_size = size(lens_size, "lensSize")?;
        let frames = self.stitcher.frame_stitcher_with(lens_size, &frames)?;
        let sizes = [
            int(frames.width())?,
            int(frames.height())?,
            int(frames.input_frame_bytes())?,
            int(frames.output_frame_bytes())?,
        ];
        let video = core::VideoStitcher::new(frames, Arc::clone(&self.rotations), options);
        Ok(VideoHandle {
            sizes,
            #[cfg(not(target_os = "ios"))]
            gpu: video.gpu().map(str::to_string),
            #[cfg(not(target_os = "ios"))]
            gpu_reason: video.gpu_reason().map(str::to_string),
            video: Mutex::new(video),
        })
    }

    /// The data of a live view for the frames of the range. It does not need this recording after the call.
    pub fn live_view(&self, lens_size: i32, small_copy: bool) -> Result<LiveHandle, Failure> {
        let options = core::FrameOptions {
            small_copy,
            ..Default::default()
        };
        let lens_size = size(lens_size, "lensSize")?;
        Ok(LiveHandle {
            frames: self.stitcher.frame_stitcher_with(lens_size, &options)?,
            rotations: Arc::clone(&self.rotations),
        })
    }
}

impl LiveHandle {
    /// 5 values for each direction (3 values), see `core::FrameStitcher::view_points`.
    pub fn points(&self, n: i32, directions: &[f32]) -> Result<Vec<f32>, Failure> {
        let count = self.rotations.len();
        let rotation = (size(n, "n")?.lt(&count)).then(|| &self.rotations[n as usize]);
        let rotation = rotation
            .ok_or_else(|| invalid(format!("the range has {count} frames, no frame {n}")))?;
        let (directions, rest) = directions.as_chunks::<3>();
        if !rest.is_empty() {
            return Err(invalid("a direction has 3 values"));
        }
        Ok(self
            .frames
            .view_points(rotation, directions)
            .into_flattened())
    }
}

impl VideoHandle {
    fn with<T>(
        &self,
        call: impl FnOnce(&mut core::VideoStitcher) -> core::Result<T>,
    ) -> Result<T, Failure> {
        let mut video = self.video.lock().map_err(|_| Failure::Panic)?;
        Ok(call(&mut video)?)
    }

    /// Pushes `frame`, or finishes for `None`. Gives the next stitched frame when one is ready.
    pub fn step(&self, frame: Option<Vec<u8>>) -> Result<Option<Vec<u8>>, Failure> {
        self.with(|video| match frame {
            Some(frame) => video.push(frame),
            None => video.finish(),
        })
    }

    pub fn frame(&self, n: i32, frame: &[u8]) -> Result<Vec<u8>, Failure> {
        let n = size(n, "n")?;
        self.with(|video| video.frame(n, frame))
    }

    pub fn seek(&self, n: i32) -> Result<(), Failure> {
        let n = size(n, "n")?;
        self.with(|video| {
            video.seek(n);
            Ok(())
        })
    }
}
