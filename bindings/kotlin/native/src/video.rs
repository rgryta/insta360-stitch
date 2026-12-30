//! The recordings, the video stitcher and the functions for camera files, for JNI and for the C API.

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::{core, invalid, size, Failure};

/// The camera data of a recording. Kotlin keeps a pointer to it, and frees it one time.
pub struct RecordingHandle {
    pub recording: core::Recording,
    /// The path of each file and of its second lens, for the arguments of ffmpeg. iOS does not have them.
    #[cfg(not(target_os = "ios"))]
    files: Vec<(String, Option<String>)>,
    /// See `RecordingInfo` in Recording.kt: the number of frames, the first frame and the number of frames of the
    /// range, `file_times`, `to_end`, the Bullet Time cut (or -1, -1), then the number of frames of each part.
    pub info: Vec<i32>,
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

/// A file of a recording: the path, the number of frames (-1: that of its header) and the file with lens 1.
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

/// A time or a frame rate: NaN is no value. (Kotlin refuses a NaN of the caller.)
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

/// Groups the files `paths`. Gives 4 values for each file of a group: the number of the group, then the places in `paths`
/// of the file, of its second lens and of its small copy (-1: none).
pub fn group_files<P: AsRef<Path>>(paths: &[P]) -> Vec<i32> {
    let places: HashMap<&Path, i32> = paths.iter().map(AsRef::as_ref).zip(0..).collect();
    let place = |path: Option<&PathBuf>| path.map_or(-1, |path| places[path.as_path()]);
    let mut values = Vec::new();
    for (group, files) in (0..).zip(core::group_files(paths)) {
        for file in files {
            let (second_lens, small_copy) = (file.second_lens.as_ref(), file.small_copy.as_ref());
            values.extend([
                group,
                place(Some(&file.path)),
                place(second_lens),
                place(small_copy),
            ]);
        }
    }
    values
}

/// Adds the metadata of the photo of the camera at `source` to the JPEG file `jpeg`.
pub fn add_photo_metadata(jpeg: &[u8], source: &str) -> Result<Vec<u8>, Failure> {
    Ok(core::add_photo_metadata(jpeg, open_part(source)?)?)
}

/// The directions of a view, with the numbers of Kotlin.
pub fn view_directions(
    yaw: f64,
    pitch: f64,
    fov: f64,
    aspect: f64,
    columns: i32,
    rows: i32,
) -> Result<Vec<f32>, Failure> {
    let (columns, rows) = (size(columns, "columns")?, size(rows, "rows")?);
    Ok(core::view_directions(
        yaw, pitch, fov, aspect, columns, rows,
    )?)
}

/// The number of values of `stream_values`.
const STREAM_VALUES: usize = 11;

/// The values of `LensStreams` in Types.kt, in their order there. The rate has two values.
fn stream_values(streams: &core::LensStreams) -> [f64; STREAM_VALUES] {
    [
        streams.size as f64,
        streams.height as f64,
        streams.side_by_side.into(),
        streams.rate[0].into(),
        streams.rate[1].into(),
        streams.fps(),
        streams.frame_count as f64,
        streams.full_range.into(),
        streams.ten_bits.into(),
        streams.start_s,
        streams.is_small_copy().into(),
    ]
}

/// Reads the lens streams from the header of a video. See `stream_values`.
pub fn lens_streams(
    path: &str,
    second_lens: Option<&str>,
) -> Result<[f64; STREAM_VALUES], Failure> {
    let mut file = open_part(path)?;
    let mut second_lens = second_lens.map(open_part).transpose()?;
    let streams = core::lens_streams(&mut file, second_lens.as_mut())?;
    Ok(stream_values(&streams))
}

/// The options of `RecordingHandle::decoder_args` as Kotlin gives them. -1 is no value.
#[cfg(not(target_os = "ios"))]
pub struct DecoderArgs {
    pub scaled_lens_size: i32,
    pub ten_bits: bool,
    pub hwaccel: Option<String>,
    pub threads: i32,
    pub args: Vec<String>,
}

/// The arguments of ffmpeg as strings for Kotlin.
#[cfg(not(target_os = "ios"))]
fn texts(args: Vec<std::ffi::OsString>) -> Result<Vec<String>, Failure> {
    let texts = args.into_iter().map(std::ffi::OsString::into_string);
    texts
        .collect::<Result<_, _>>()
        .map_err(|arg| invalid(format!("{arg:?} is not Unicode")))
}

#[cfg(not(target_os = "ios"))]
impl RecordingHandle {
    fn files(&self) -> Vec<(&Path, Option<&Path>)> {
        let files = self.files.iter();
        files
            .map(|(path, second_lens)| (path.as_ref(), second_lens.as_deref().map(Path::new)))
            .collect()
    }

    /// The frames `first` to `first + count - 1` of the range. `count` -1: to the end of the range.
    fn frames(&self, first: i32, count: i32) -> Result<std::ops::Range<usize>, Failure> {
        let first = size(first, "first")?;
        let end = match optional(count, "count")? {
            Some(count) => first + count,
            None => self.recording.rotations.len(),
        };
        Ok(first..end)
    }

    /// The arguments and the number of frames of each run of the decoder. The numbers of frames are for an `IntArray`.
    pub fn decoder_args(
        &self,
        first: i32,
        count: i32,
        options: DecoderArgs,
    ) -> Result<(Vec<Vec<String>>, Vec<i32>), Failure> {
        let threads = optional(options.threads, "threads")?.map(u16::try_from);
        let options = core::ffmpeg::DecoderArgs {
            scaled_lens_size: optional(options.scaled_lens_size, "scaledLensSize")?,
            ten_bits: options.ten_bits,
            hwaccel: options.hwaccel,
            threads: threads
                .transpose()
                .map_err(|_| invalid("too many threads"))?,
            args: options.args,
        };
        let frames = self.frames(first, count)?;
        let (mut args, mut counts) = (Vec::new(), Vec::new());
        for run in self
            .recording
            .decoder_args(&self.files(), frames, &options)?
        {
            args.push(texts(run.args)?);
            counts.push(int(run.frame_count)?);
        }
        Ok((args, counts))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encoder_args(
        &self,
        output: &str,
        width: i32,
        first: i32,
        count: i32,
        ten_bits: bool,
        video: Vec<String>,
        sound_list: Option<&str>,
    ) -> Result<Vec<String>, Failure> {
        // The widths that a video stitcher can have. The library does not check the width here.
        if width <= 0 || width % 4 != 0 {
            return Err(invalid(format!(
                "the output width must be a multiple of 4, it is {width}"
            )));
        }
        let options = core::ffmpeg::EncoderArgs {
            width: size(width, "width")?,
            ten_bits,
            video,
            sound_list: sound_list.map(Path::new),
            output: output.as_ref(),
        };
        let frames = self.frames(first, count)?;
        texts(
            self.recording
                .encoder_args(&self.files(), frames, &options)?,
        )
    }

    pub fn sound_list(&self) -> Result<String, Failure> {
        Ok(self.recording.sound_list(&self.files())?)
    }
}

impl RecordingHandle {
    /// Reads the files. `fps`: `None` is the frame rate of the first file. `stabilization` has priority over the value in
    /// `options`: `None` is the default of Studio.
    pub fn open(
        parts: Vec<Part>,
        fps: Option<f64>,
        stabilization: Option<&str>,
        mut options: core::RecordingOptions,
    ) -> Result<RecordingHandle, Failure> {
        options.stabilization = stabilization.map(str::parse).transpose()?;
        let mut files = Vec::new();
        for (path, frames, second_lens) in &parts {
            let frames = optional(*frames, "frameCount")?;
            let file = open_part(path)?;
            let second_lens = second_lens.as_deref().map(open_part).transpose()?;
            let part = core::RecordingPart::new(path.clone(), file, second_lens, frames)?;
            files.push(part);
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
        for &frames in &recording.part_frames {
            info.push(int(frames)?);
        }
        Ok(RecordingHandle {
            recording,
            #[cfg(not(target_os = "ios"))]
            files: (parts.into_iter())
                .map(|(path, _, second_lens)| (path, second_lens))
                .collect(),
            info,
        })
    }

    /// The frame rate, then `stream_values` if the header of the first file has the lens streams.
    pub fn streams(&self) -> Vec<f64> {
        let streams = self.recording.streams.as_ref().map(stream_values);
        let mut values = vec![self.recording.fps];
        values.extend(streams.into_iter().flatten());
        values
    }

    /// The row of a lens stream in its square, or -1 for a square stream.
    pub fn band_offset(&self, lens_width: i32, lens_height: i32) -> Result<i32, Failure> {
        let (width, height) = (
            size(lens_width, "lensWidth")?,
            size(lens_height, "lensHeight")?,
        );
        core::band_offset(&self.recording.stitcher.trailer, width, height)?.map_or(Ok(-1), int)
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
        let frames = self
            .recording
            .stitcher
            .frame_stitcher_with(lens_size, &frames)?;
        let sizes = [
            int(frames.width())?,
            int(frames.height())?,
            int(frames.input_frame_bytes())?,
            int(frames.output_frame_bytes())?,
        ];
        let video =
            core::VideoStitcher::new(frames, Arc::clone(&self.recording.rotations), options);
        Ok(VideoHandle {
            sizes,
            #[cfg(not(target_os = "ios"))]
            gpu: video.gpu().map(str::to_string),
            #[cfg(not(target_os = "ios"))]
            gpu_reason: video.gpu_reason().map(str::to_string),
            video: Mutex::new(video),
        })
    }

    /// A live view of the frames of the range. It does not need this recording after the call.
    pub fn live_view(&self, lens_size: i32, small_copy: bool) -> Result<core::LiveView, Failure> {
        let lens_size = size(lens_size, "lensSize")?;
        let rotations = Arc::clone(&self.recording.rotations);
        Ok(core::LiveView::video(
            &self.recording.stitcher,
            rotations,
            lens_size,
            small_copy,
        )?)
    }
}

impl crate::Handle {
    /// A live view of a photo. It does not need this file after the call.
    pub fn live_view(&self, lens_size: i32) -> Result<core::LiveView, Failure> {
        Ok(core::LiveView::photo(
            &self.stitcher,
            size(lens_size, "lensSize")?,
        )?)
    }
}

/// 5 values for each direction (3 values), see `core::LiveView::points`.
pub fn live_points(view: &core::LiveView, n: i32, directions: &[f32]) -> Result<Vec<f32>, Failure> {
    Ok(view.points(size(n, "n")?, directions)?)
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
