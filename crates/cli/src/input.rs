//! The input files of the programs: the recording and its parts, ffprobe, and the ffmpeg decoder. The viewer compiles this
//! file too (crates/viewer).

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use image::{ImageFormat, ImageReader};
use insta360_stitch::{
    check_different_files, check_photo_layout, read_trailer, Error, Recording, RecordingOptions,
    RecordingPart, Stitcher, Trailer,
};
use zune_jpeg::zune_core::{bytestream::ZCursor, options::DecoderOptions as JpegOptions};

use crate::{program, Result};

/// Opens a file. The error of the system does not have the path.
pub fn open(path: &Path) -> Result<File> {
    File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()).into())
}

pub fn trailer_of(path: &Path) -> Result<Trailer> {
    read_trailer(&mut BufReader::new(open(path)?)).map_err(|error| {
        let name = path.display();
        match (first_lens_of(path), error) {
            // Only the file of lens 0 has the camera data.
            (Some(first), Error::Unsupported(_)) => format!(
                "{name} is the file of the second lens: give the file of the first lens, {}",
                first.display()
            ),
            (_, error) => format!("cannot read {name}: {error}"),
        }
        .into()
    })
}

/// The width of the largest photo. That of an X5 has 11904 pixels.
const MAX_PHOTO_WIDTH: usize = 16384;

/// Decodes the JPEG of a .insp file (a usual JPEG with the trailer at the end). The decoder of `image` fills the part
/// of a damaged photo that it cannot read with grey, and gives no error. Thus a strict decode comes first. When only
/// the strict decode fails, the photo is damaged: `damaged` gets a message with its path and the reason. The strict decode finds
/// data that is not there and most wrong data, but not a part that is all zeros.
pub fn decode_photo(path: &Path, damaged: &mut Vec<String>) -> Result<image::RgbImage> {
    let mut bytes = Vec::new();
    open(path)?.read_to_end(&mut bytes)?;
    // The camera writes a restart marker (0xd0 to 0xd7) directly before the end mark. The strict decode takes it as damage.
    // With 0xff in its place, these are fill bytes, which are correct.
    for at in 0..bytes.len().saturating_sub(3) {
        if matches!(bytes[at..at + 4], [0xff, 0xd0..=0xd7, 0xff, 0xd9]) {
            bytes[at + 1] = 0xff;
        }
    }
    let options = JpegOptions::default()
        .set_strict_mode(true)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX);
    let mut strict = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&bytes[..]), options);
    // The header of a small file can give any size, and the decode takes the memory for it.
    strict.decode_headers().ok();
    if let Some((width, height)) = strict.dimensions() {
        if width > MAX_PHOTO_WIDTH || height > MAX_PHOTO_WIDTH / 2 {
            let path = path.display();
            return Err(format!("the photo {path} is too large: {width} x {height} pixels").into());
        }
    }
    let strict = strict.decode().map(|pixels| {
        let (width, height) = strict.dimensions()?;
        image::RgbImage::from_raw(width as u32, height as u32, pixels)
    });
    let decoded = match strict {
        Ok(Some(decoded)) => decoded,
        strict => {
            let decoded = ImageReader::with_format(std::io::Cursor::new(&bytes), ImageFormat::Jpeg)
                .decode()
                .map_err(|e| format!("cannot decode the photo {}: {e}", path.display()))?
                .into_rgb8();
            if let Err(error) = strict {
                let error = error.to_string();
                let (path, why) = (path.display(), error.trim_matches('"'));
                damaged.push(format!("the photo {path} is damaged ({why})"));
            }
            decoded
        }
    };
    check_photo_layout(decoded.width() as usize, decoded.height() as usize)?;
    Ok(decoded)
}

/// Refuses a file that the library cannot stitch. The commands call this before they look at the pictures: another
/// camera can have other pictures, and an error about them does not tell the cause.
pub fn check_supported(path: &Path, stitcher: &Stitcher) -> Result<()> {
    match stitcher.unsupported_reason() {
        Some(why) => Err(format!("cannot stitch {}: {why}", path.display()).into()),
        None => Ok(()),
    }
}

/// The message of an error of the recording: the reason, with the option that helps.
pub fn recording_error(error: &insta360_stitch::Error) -> String {
    use insta360_stitch::Error;
    let (Error::Unsupported(why) | Error::InvalidArgument(why)) = error else {
        return error.to_string();
    };
    match why.ends_with("The camera trim of the file applies") {
        true => format!("{why} (--no-camera-trim keeps all frames)"),
        false => why.clone(),
    }
}

/// Opens the files of one recording: the pictures of each file, and the time and the rotation of each frame.
pub fn open_recording(
    ffprobe: &str,
    inputs: &[PathBuf],
    second_lens: Option<&Path>,
    options: &RecordingOptions,
) -> Result<(Vec<Part>, Recording)> {
    let mut parts = Vec::with_capacity(inputs.len());
    let mut files = Vec::with_capacity(inputs.len());
    for input in inputs {
        let probe = probe(ffprobe, input, second_lens)?;
        let second_lens = probe.second_lens.as_deref();
        files.push(
            RecordingPart::open(input, second_lens, probe.frame_count)
                .map_err(|error| recording_error(&error))?,
        );
        parts.push(Part {
            input: input.clone(),
            frames: probe.frame_count,
            gap: 0,
            probe,
        });
    }
    same_pictures(&parts)?;
    let recording = Recording::open(&mut files, parts[0].probe.fps, options)
        .map_err(|error| recording_error(&error))?;
    let frames = recording.part_frames.iter().zip(&recording.part_gaps);
    for (part, (&frames, &gap)) in parts.iter_mut().zip(frames) {
        (part.frames, part.gap) = (frames, gap);
        part.probe.wrong_times = !recording.file_times;
    }
    Ok((parts, recording))
}

/// The lens streams of a .insv file, from ffprobe.
#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    pub lens_size: usize,
    /// The height of the lens streams: less than `lens_size` for the band streams of Bullet Time.
    pub lens_height: usize,
    /// One stream with the two lenses side by side, lens 0 on the left: a small copy (`.lrv`).
    pub side_by_side: bool,
    /// The file with lens 1, when each lens has its own file. `probe` sets it; the parser leaves `None`.
    pub second_lens: Option<PathBuf>,
    /// The frame rate as ffprobe gives it (for example 60000/1001), and as a number.
    pub rate: String,
    pub fps: f64,
    /// The frames that the two lens streams have.
    pub frame_count: usize,
    /// The frames of each lens stream, in the order of `parse_probe`.
    pub stream_frames: [usize; 2],
    /// The colour tags of the source, as ffmpeg options for the raw pipe input. A raw pipe does not keep them.
    pub colour_args: Vec<String>,
    /// The source is full range (pc), as all supported cameras except the X6 record.
    pub full_range: bool,
    /// The bits each second of the whole .insv file. `probe` sets it; the parser leaves 0.
    pub file_bitrate: u64,
    /// The duration of the file in whole microseconds, as ffmpeg gives it. `probe` sets it; the parser leaves `None`.
    pub duration_us: Option<u64>,
    /// The time (s) of the first frame after the start of the file (the audio can start first). `probe` sets it; the
    /// parser leaves 0.
    pub start_s: f64,
    /// The frame times of the file are not usable (see `Recording::file_times`): each frame of the file is one output
    /// frame. `video` sets it.
    pub wrong_times: bool,
    /// The list of the files with the audio, when the recording has more than one part (see `write_audio_list`). `video`
    /// sets it.
    pub audio_list: Option<PathBuf>,
}

impl Probe {
    /// Tells if the lens pictures are those of a small copy (.lrv). The ONE X also writes recordings of full size with
    /// the lenses side by side. The lenses of a small copy are 832 pixels, those of the recordings are 1504 or more.
    pub fn is_small_copy(&self) -> bool {
        self.side_by_side && self.lens_size < 1024
    }
}

/// A file of the recording. The camera splits a long recording into more files.
pub struct Part {
    pub input: PathBuf,
    pub probe: Probe,
    /// The number of output frames.
    pub frames: usize,
    /// How many of them are after the last frame of the file (see `Recording::part_gaps`).
    pub gap: usize,
}

impl Part {
    /// The frames of the file for the output frames `range` of this part. In the gap, the last frame of the file repeats.
    pub fn file_range(&self, range: FrameRange) -> FrameRange {
        let end = self.frames - self.gap;
        let first = range.first.min(end - 1);
        let count = range.count.min(end - first);
        FrameRange {
            first,
            count,
            repeat_last: range.count - count,
        }
    }
}

/// Refuses parts that do not have the pictures of the first part.
pub fn same_pictures(parts: &[Part]) -> Result<()> {
    let pictures = |p: &Probe| {
        let size = (p.lens_size, p.lens_height, p.side_by_side);
        (size, p.second_lens.is_some(), p.rate.clone(), p.full_range)
    };
    let first = pictures(&parts[0].probe);
    match parts.iter().find(|part| pictures(&part.probe) != first) {
        Some(part) => Err(format!(
            "{} is not the next part of the recording: it has a different picture size or frame rate",
            part.input.display()
        )
        .into()),
        None => Ok(()),
    }
}

/// Tells that the two lens files of a recording have a different length: one is of another recording, or it is not
/// complete. The files of a recording can differ by a frame, or by some lost frames. From half a second, it is not the
/// same recording (the viewer has this limit for a small copy).
pub fn different_lengths(input: &Path, probe: &Probe) -> Option<String> {
    let second_lens = probe.second_lens.as_deref()?;
    let [a, b] = probe.stream_frames;
    (a.abs_diff(b) as f64 >= 0.5 * probe.fps).then(|| {
        format!(
            "the files of the two lenses do not have the same length: {} has {a} frames, {} has {b} frames. One of them \
             is of another recording, or it is not complete",
            input.display(),
            second_lens.display()
        )
    })
}

/// The next file of a split recording, by the names of the camera: only the last number of the name changes.
pub fn next_part_of(input: &Path) -> Option<PathBuf> {
    let (start, number) = input.file_stem()?.to_str()?.rsplit_once('_')?;
    let next = number.parse::<u32>().ok()?.checked_add(1)?;
    let width = number.len();
    let extension = input.extension()?.to_str()?;
    Some(input.with_file_name(format!("{start}_{next:0width$}.{extension}")))
}

/// The frames that the command stitches: the number of the first frame, and the number of frames.
#[derive(Clone, Copy, Debug)]
pub struct FrameRange {
    pub first: usize,
    pub count: usize,
    /// The copies of the last frame after it (see `studio_frame_count` and `Part::file_range`).
    pub repeat_last: usize,
}

impl FrameRange {
    /// All frames of a video.
    #[cfg(test)]
    pub fn whole(probe: &Probe) -> FrameRange {
        FrameRange {
            first: 0,
            count: probe.frame_count,
            repeat_last: 0,
        }
    }

    /// Tells if the range is shorter than the video.
    pub fn is_part_of(&self, probe: &Probe) -> bool {
        self.first > 0 || self.count < probe.frame_count
    }
}

/// The frames of `range` that are in a part with `frames` frames after the frame `before`, as a range of that part.
pub fn range_of_part(range: FrameRange, before: usize, frames: usize) -> Option<FrameRange> {
    let first = range.first.max(before);
    let end = (range.first + range.count).min(before + frames);
    (first < end).then(|| FrameRange {
        first: first - before,
        count: end - first,
        repeat_last: 0,
    })
}

/// A path for ffmpeg: "file:" makes a path that starts with "-" a file and not an option, and a path with a colon
/// (`clip:1.insv`, `cache:x.mp4`) a file and not a protocol.
pub fn ffmpeg_file(path: &Path) -> std::ffi::OsString {
    let mut file = std::ffi::OsString::from("file:");
    file.push(path);
    file
}

/// Reads the size, the frame rate, the frame count and the colour tags of the lens streams.
/// A .insv file that the library can stitch has two square video streams, one for each lens. A small copy (.lrv) has
/// one stream with the two lenses side by side. The older cameras write each lens into its own file (see
/// `VideoOptions::second_lens`).
pub fn probe(ffprobe: &str, input: &Path, second_lens: Option<&Path>) -> Result<Probe> {
    let mut text = streams_of(ffprobe, input)?;
    let is_stream = |line: &&str| line.contains("width=");
    let mut bytes = std::fs::metadata(input)?.len();
    let streams = text.lines().filter(is_stream).count();
    let second_file = match second_lens {
        Some(_) if streams > 1 => {
            return Err(format!(
                "{} has the two lenses: it needs no --second-lens",
                input.display()
            )
            .into())
        }
        Some(file) => Some(file.to_path_buf()),
        None if streams == 1 => second_lens_of(input).filter(|file| file.exists()),
        None => None,
    };
    if let Some(file) = &second_file {
        if check_different_files(input, file).is_err() {
            return Err(format!(
                "the file of the second lens is the input {}: give the file with the other lens",
                input.display()
            )
            .into());
        }
        let other = streams_of(ffprobe, file)?;
        text.push('\n');
        text.push_str(other.lines().find(is_stream).unwrap_or(""));
        bytes += std::fs::metadata(file)?.len();
    }
    let mut probe = parse_probe(&text).map_err(|error| -> Box<dyn std::error::Error> {
        match second_lens_of(input).filter(|_| streams == 1 && second_file.is_none()) {
            Some(file) => format!(
                "{error}. The second lens can be in its own file: {} is not there. Put it in the same folder, or give it to the command `video` with --second-lens",
                file.display()
            )
            .into(),
            None => format!("{}: {error}", input.display()).into(),
        }
    })?;
    probe.second_lens = second_file;
    // The lines of the streams have a width, the line of the format has none.
    let seconds = |stream: bool, key: &str| {
        text.lines()
            .find(|line| line.contains("width=") == stream && line.contains(key))
            .and_then(|line| line.trim().split('|').find_map(|kv| kv.strip_prefix(key)))
            .and_then(|seconds| seconds.parse::<f64>().ok())
    };
    // Seconds with 6 decimals, thus whole microseconds.
    probe.duration_us = seconds(false, "duration=").map(|seconds| (seconds * 1e6).round() as u64);
    if let (Some(video), Some(file)) = (seconds(true, "start_time="), seconds(false, "start_time="))
    {
        probe.start_s = (video - file).max(0.0);
    }
    probe.file_bitrate = file_bitrate(bytes, probe.frame_count, probe.fps);
    Ok(probe)
}

/// The file with the second lens, by the names of the camera: `VID_<date>_<time>_00_<number>.insv` has lens 0 and the
/// camera data, and `VID_<date>_<time>_10_<number>.insv` has lens 1.
pub fn second_lens_of(input: &Path) -> Option<PathBuf> {
    let name = input.file_name()?.to_str()?;
    let at = name.rfind("_00_")?;
    Some(input.with_file_name(format!("{}_10_{}", &name[..at], &name[at + 4..])))
}

/// The file with lens 0 of a `_10_` file, which has no trailer (see `second_lens_of`).
pub fn first_lens_of(path: &Path) -> Option<PathBuf> {
    let (start, end) = path.file_name()?.to_str()?.rsplit_once("_10_")?;
    Some(path.with_file_name(format!("{start}_00_{end}")))
}

/// The message for the user when `is_old_ffmpeg` gives `true`.
pub const OLD_FFMPEG: &str = "ffmpeg is too old: version 5.1 or later is necessary";

/// Tells if `message` is that of an ffmpeg that does not have `-fps_mode`.
pub fn is_old_ffmpeg(message: &str) -> bool {
    message.contains("Unrecognized option 'fps_mode'")
}

/// The ffprobe lines of the video streams and of the file.
pub fn streams_of(ffprobe: &str, input: &Path) -> Result<String> {
    ffprobe_lines(ffprobe, input, "v", "stream=width,height,r_frame_rate,nb_frames,color_space,color_primaries,color_transfer,color_range,start_time:format=duration,start_time")
}

/// The ffprobe lines `key=value|key=value...` with the values `entries` of the streams `streams`.
pub fn ffprobe_lines(ffprobe: &str, input: &Path, streams: &str, entries: &str) -> Result<String> {
    let out = program(ffprobe)
        .args(["-v", "error", "-select_streams", streams])
        .args(["-show_entries", entries])
        .args(["-of", "compact=p=0"])
        .arg("-i")
        .arg(ffmpeg_file(input))
        .output()
        .map_err(|e| format!("cannot start {ffprobe}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The bits each second of a file: its size divided by the duration of its video. Studio takes the bitrate of
/// its HEVC export from the .insv file in this way (within 1.4% on four clips).
pub fn file_bitrate(bytes: u64, frame_count: usize, fps: f64) -> u64 {
    (bytes as f64 * 8.0 / (frame_count as f64 / fps)) as u64
}

/// Parses the ffprobe lines `key=value|key=value...`, one for each video stream.
pub fn parse_probe(text: &str) -> Result<Probe> {
    let streams: Vec<std::collections::HashMap<&str, &str>> = text
        .lines()
        .filter(|line| line.contains("width="))
        .map(|line| {
            line.trim()
                .split('|')
                .filter_map(|kv| kv.split_once('='))
                .collect()
        })
        .collect();
    let (first, second) = match streams.as_slice() {
        [first, second, ..] => (first, second),
        [both] => (both, both),
        [] => return Err("the file has no video stream".into()),
    };
    let number = |s: &std::collections::HashMap<&str, &str>, key: &str| -> Option<usize> {
        s.get(key).and_then(|v| v.parse().ok())
    };
    let size = |s| -> Result<(usize, usize)> {
        Ok((
            number(s, "width").ok_or("no stream width")?,
            number(s, "height").ok_or("no stream height")?,
        ))
    };
    let (mut width, height) = size(first)?;
    let mut other = size(second)?;
    let side_by_side = streams.len() == 1;
    if side_by_side {
        if width != 2 * height {
            return Err("expected one video stream per lens".into());
        }
        width = height;
        other.0 = width;
    }
    if other != (width, height) || height > width {
        return Err(format!(
            "unsupported lens streams {width}x{height} and {}x{}",
            other.0, other.1
        )
        .into());
    }
    let rate = first.get("r_frame_rate").copied().unwrap_or("").to_string();
    let fps = match rate.split_once('/') {
        Some((n, d)) => n.parse::<f64>()? / d.parse::<f64>()?,
        None => rate.parse()?,
    };
    if !fps.is_finite() || fps <= 0.0 {
        return Err(format!("invalid frame rate {rate}").into());
    }
    // The two streams can differ by a frame. The CLI stitches the frames that both streams have.
    let stream_frames = match (number(first, "nb_frames"), number(second, "nb_frames")) {
        (Some(a), Some(b)) => [a, b],
        _ => return Err("ffprobe gives no frame count for the lens streams".into()),
    };
    let frame_count = stream_frames[0].min(stream_frames[1]);
    if frame_count == 0 {
        return Err("the lens streams have no frames".into());
    }
    let mut colour_args = Vec::new();
    for (key, option) in [
        ("color_space", "-colorspace"),
        ("color_primaries", "-color_primaries"),
        ("color_transfer", "-color_trc"),
    ] {
        if let Some(value) = first.get(key).filter(|v| !v.is_empty() && **v != "unknown") {
            colour_args.extend([option.to_string(), value.to_string()]);
        }
    }
    // The decoder gives full range (see `decoder_command`).
    colour_args.extend(["-color_range", "pc"].map(String::from));
    Ok(Probe {
        lens_size: width,
        lens_height: height,
        side_by_side,
        second_lens: None,
        rate,
        fps,
        frame_count,
        stream_frames,
        colour_args,
        full_range: first.get("color_range") == Some(&"pc"),
        file_bitrate: 0,
        duration_us: None,
        start_s: 0.0,
        wrong_times: false,
        audio_list: None,
    })
}

/// The ffmpeg options of the decoder.
pub struct DecoderOptions<'a> {
    pub ffmpeg: &'a str,
    /// The value of `-hwaccel`.
    pub hwaccel: Option<&'a str>,
    /// The threads for each lens stream.
    pub threads: u16,
    /// More input options.
    pub args: &'a [String],
    /// The frames have 10 bits, not 8.
    pub ten_bit: bool,
}

/// The decoder: lens 0 is the second video stream, or the left half of the stream of a small copy, or the first of two
/// files. ffmpeg stacks the two lenses into one frame, lens 0 on top.
pub fn decoder_command(
    options: &DecoderOptions,
    probe: &Probe,
    lens_size: usize,
    band: Option<usize>,
    input: &Path,
    range: FrameRange,
) -> Command {
    // yuvj420p is the full-range form of yuv420p (the same bytes). Thus, no ffmpeg version changes the range of a
    // full-range source. The colour fusion and the noise reduction need full range.
    let mut scale = Vec::new();
    if lens_size < probe.lens_size {
        // The positions: ffmpeg puts the colour samples between two columns. The stitch and the camera have them on
        // the left column, and the colour would be 0.3 pixel to the side.
        scale.push(format!(
            "{lens_size}:{}:flags=area:in_h_chr_pos=0:out_h_chr_pos=0",
            2 * lens_size
        ));
    }
    if !probe.full_range {
        // ffmpeg rounds the colour planes down when it changes the range: at 8 bits, the colours are half a level too
        // low (measured). At 12 bits, the error is 0.1 level. The last filter then changes the frame to 8 bits.
        // For 10 bits, a table: with the scale filter of ffmpeg 6, white is 1019 and not 1023.
        scale.push(match options.ten_bit {
            true => "in_range=tv:out_range=tv,format=yuv420p10le,\
                     lutyuv=y=(val-64)*1023/876+0.5:u=(val-512)*1023/896+512.5:v=(val-512)*1023/896+512.5"
                .into(),
            false => "in_range=tv:out_range=pc,format=yuv420p12le".into(),
        });
    }
    let scale = match scale.is_empty() {
        true => String::new(),
        false => format!("scale={},", scale.join(":")),
    };
    // For 10 bits, there is no format as yuvj420p: the filter gets the range.
    let (last, format) = match options.ten_bit {
        true => (
            "scale=in_range=pc:out_range=pc,format=yuv420p10le",
            "yuv420p10le",
        ),
        false => ("format=yuvj420p", "yuvj420p"),
    };
    // A band stream goes into a square at its row (see `band_offset`), lens 0 on top as for a square stream.
    let pad = band.map_or(String::new(), |row| {
        let size = probe.lens_size;
        format!("pad={size}:{size}:0:{row},")
    });
    // Each lens gets the frame rate as its clock: output frame n is the picture at the time n / fps. vstack alone pairs
    // the frames by time: a lens that is one tick late gives each frame two times.
    let start = match range.first > 0 || probe.wrong_times {
        true => 0.0,
        false => probe.start_s,
    };
    // Wrong times: the number of the frame gives its time and the start of the range.
    let count = match probe.wrong_times {
        true => format!(
            "select=gte(n\\,{}),setpts=N/({})/TB,",
            range.first, probe.rate
        ),
        false => String::new(),
    };
    // setpts, not the start_time of fps: with it, ffmpeg 6 loses a last frame that is shorter than half a frame.
    let start = match start > 0.0 {
        true => format!("setpts=PTS-{start:.6}/TB,"),
        false => String::new(),
    };
    // eof_action: a last frame that is shorter than half a frame stays. -frames:v removes a frame too many.
    let clock = format!(
        "{pad}{count}{start}fps={}:start_time=0:eof_action=pass",
        probe.rate
    );
    let lenses = if probe.side_by_side {
        let size = probe.lens_size;
        format!(
            "[0:v:0]{clock},split[a][b];[a]crop={size}:{size}:0:0[l0];[b]crop={size}:{size}:{size}:0[l1];[l0][l1]"
        )
    } else {
        let (lens0, lens1) = match probe.second_lens {
            Some(_) => ("0:v:0", "1:v:0"),
            None => ("0:v:1", "0:v:0"),
        };
        format!("[{lens0}]{clock}[l0];[{lens1}]{clock}[l1];[l0][l1]")
    };
    // trim: one lens stream can have a frame more.
    let repeat = match range.repeat_last {
        0 => String::new(),
        n => format!(
            "trim=end_frame={},tpad=stop={n}:stop_mode=clone,",
            range.count
        ),
    };
    let mut command = program(options.ffmpeg);
    command.args(["-v", "error", "-nostdin"]);
    // One filter thread is sufficient for vstack and the format change.
    command.args(["-filter_complex_threads", "1"]);
    // More decoder threads do not make an 8K lens stream faster (measured), but they use much more memory.
    let threads = options.threads.to_string();
    for file in std::iter::once(input).chain(probe.second_lens.as_deref()) {
        if let Some(hwaccel) = options.hwaccel {
            command.args(["-hwaccel", hwaccel]);
        }
        command.args(["-threads", &threads]);
        // A quarter of a frame before the first frame of the range: the clock then rounds its time to 0, also when the
        // time is not exact.
        if range.first > 0 && !probe.wrong_times {
            let seek = probe.start_s + (range.first as f64 - 0.25) / probe.fps;
            command.args(["-ss", &format!("{seek:.6}")]);
        }
        command
            // Else the HEVC decoder is silent about damage inside a frame.
            .args(["-err_detect", "explode"])
            // Else ffmpeg ends with the status 69 when most frames are damaged, and the good frames are lost.
            .args(["-max_error_rate", "1"])
            // After the defaults: thus an option of the user replaces a default.
            .args(options.args)
            .arg("-i")
            .arg(ffmpeg_file(file));
    }
    command
        .arg("-filter_complex")
        .arg(format!("{lenses}vstack=inputs=2,{repeat}{scale}{last}[v]"))
        // passthrough: after the clock, no frame is dropped or repeated.
        .args(["-map", "[v]", "-fps_mode", "passthrough"])
        // The decoder stops by itself after the last frame of the range. Else it writes errors to a closed pipe.
        .args(["-frames:v", &(range.count + range.repeat_last).to_string()]);
    command.args(["-f", "rawvideo", "-pix_fmt", format, "pipe:1"]);
    command
}

/// The `-ss` and `-t` input options that cut the audio to the frames of `range`.
pub fn audio_range(probe: &Probe, range: FrameRange) -> Vec<String> {
    match range.is_part_of(probe) || probe.start_s > 0.0 {
        true => vec![
            "-ss".into(),
            format!("{:.6}", probe.start_s + range.first as f64 / probe.fps),
            "-t".into(),
            format!("{:.6}", range.count as f64 / probe.fps),
        ],
        false => Vec::new(),
    }
}

/// The number of channels of the first audio stream, or `None` if the file has no audio.
pub fn audio_channels(ffprobe: &str, input: &Path) -> Result<Option<usize>> {
    let lines = ffprobe_lines(ffprobe, input, "a:0", "stream=channels")?;
    let Some((_, channels)) = lines.lines().next().and_then(|line| line.split_once('=')) else {
        return Ok(None);
    };
    Ok(Some(channels.trim().parse().map_err(|_| {
        format!("ffprobe gave no number of audio channels: {channels}")
    })?))
}

/// The decoder of the audio (a stream of `channels` channels): raw f32le stereo.
///
/// 4 channels are the "360° audio" of the camera: channel 0 has the sound from all directions, the other channels have
/// the directions. ffmpeg reads them as 4 loudspeakers and gives channel 0 only to the left side. Thus
/// channel 0 goes to the two sides.
pub fn audio_decoder_command(
    ffmpeg: &str,
    input: &Path,
    range: &[String],
    channels: usize,
    rate: usize,
) -> Command {
    let mut command = program(ffmpeg);
    let mix = if channels == 4 {
        "pan=stereo|c0=c0|c1=c0,"
    } else {
        ""
    };
    command
        .args(["-v", "error", "-nostdin"])
        .args(range)
        .arg("-i")
        .arg(ffmpeg_file(input))
        // A raw stream has no timestamps: aresample fills a gap of the source audio with silence, thus the audio
        // after it stays in sync with the video. The default does that only from 0.1 s.
        .args(["-map", "0:a:0", "-af"])
        .arg(format!(
            "{mix}aresample=async=1:min_hard_comp=0.01:first_pts=0"
        ))
        .args(["-ac", "2"])
        .arg("-ar")
        .arg(rate.to_string())
        .args(["-f", "f32le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}
