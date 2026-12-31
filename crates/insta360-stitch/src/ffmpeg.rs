//! The arguments of the program ffmpeg: it decodes the lens pictures and encodes the stitched frames. The library does not
//! start ffmpeg. See [`crate::Recording::decoder_args`] and [`crate::Recording::encoder_args`].

use crate::error::{invalid, Result};
pub use crate::mp4::{sound_span, SoundSpan};
use crate::{GpsFix, LensStreams};
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// The options of [`crate::Recording::decoder_args`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DecoderArgs {
    /// ffmpeg makes the lens pictures smaller: the same value as in [`crate::FrameOptions::scaled_lens_size`].
    pub scaled_lens_size: Option<usize>,
    /// The frames have 10 bits, not 8.
    pub ten_bits: bool,
    /// The value of `-hwaccel`.
    pub hwaccel: Option<String>,
    /// The threads for each lens stream. `None`: ffmpeg decides.
    pub threads: Option<u16>,
    /// More input options.
    pub args: Vec<String>,
}

/// One run of ffmpeg, which writes frames for the stitcher to its standard output.
#[derive(Clone, Debug, PartialEq)]
pub struct DecoderRun {
    pub args: Vec<OsString>,
    /// The number of frames that it gives. A damaged file can give fewer.
    pub frame_count: usize,
}

/// The options of [`crate::Recording::encoder_args`].
#[derive(Clone, Debug, PartialEq)]
pub struct EncoderArgs<'a> {
    /// The width of the stitched frames: a multiple of 4. The height is its half.
    pub width: usize,
    /// The frames have 10 bits, not 8.
    pub ten_bits: bool,
    /// The options of the video codec, for example `-c:v libx264 -crf 20`. More output options are possible here, for example
    /// `-an` for a video without sound. If there are none, the codec is libx264, or libx265 for 10 bits. Else give the codec
    /// also: without it, ffmpeg selects one. HEVC gets `-tag:v hvc1` before them.
    pub video: Vec<String>,
    /// The file with the text of [`crate::Recording::sound_list`], for a recording of more than one file.
    pub sound_list: Option<&'a Path>,
    /// The MP4 file.
    pub output: &'a Path,
}

#[derive(Default)]
struct Args(Vec<OsString>);

impl Args {
    fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.0.push(arg.as_ref().into());
        self
    }

    fn args<S: AsRef<OsStr>>(&mut self, args: impl IntoIterator<Item = S>) -> &mut Self {
        self.0
            .extend(args.into_iter().map(|arg| arg.as_ref().into()));
        self
    }
}

/// The frames of a range: the number of the first frame, and the number of frames.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameRange {
    pub first: usize,
    pub count: usize,
    /// The copies of the last frame after it (see [`FrameRange::of_file`]).
    pub repeat_last: usize,
}

impl FrameRange {
    /// The frames of a file that shows `frames` output frames. After them, the last frame of the file repeats.
    pub fn of_file(self, frames: usize) -> FrameRange {
        let first = self.first.min(frames - 1);
        let count = self.count.min(frames - first);
        FrameRange {
            first,
            count,
            repeat_last: self.count - count,
        }
    }
}

/// The frames of `range` that are in a part with `frames` frames after the frame `before`, as a range of that part.
#[doc(hidden)]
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
#[doc(hidden)]
pub fn file_arg(path: &Path) -> OsString {
    let mut file = OsString::from("file:");
    file.push(path);
    file
}

/// A file of a recording for the decoder.
#[doc(hidden)]
pub struct SourceFile<'a> {
    pub input: &'a Path,
    /// The file with lens 1, when each lens has its own file.
    pub second_lens: Option<&'a Path>,
    pub streams: &'a LensStreams,
    /// See [`crate::Recording::file_times`].
    pub file_times: bool,
    /// The row of the pictures of a Bullet Time clip (see [`crate::band_offset`]).
    pub band: Option<usize>,
}

/// The decoder: lens 0 is the second video stream, or the left half of the stream of a small copy, or the first of two
/// files. ffmpeg stacks the two lenses into one frame, lens 0 on top.
#[doc(hidden)]
pub fn decoder_args(file: &SourceFile, options: &DecoderArgs, range: FrameRange) -> Vec<OsString> {
    let streams = file.streams;
    let lens_size = options.scaled_lens_size.unwrap_or(streams.size);
    let rate = rate_text(streams.rate);
    // yuvj420p is the full-range form of yuv420p (the same bytes). Thus, no ffmpeg version changes the range of a
    // full-range source. The colour fusion and the noise reduction need full range.
    let mut scale = Vec::new();
    if lens_size < streams.size {
        // The positions: ffmpeg puts the colour samples between two columns. The stitch and the camera have them on
        // the left column, and the colour would be 0.3 pixel to the side.
        scale.push(format!(
            "{lens_size}:{}:flags=area:in_h_chr_pos=0:out_h_chr_pos=0",
            2 * lens_size
        ));
    }
    if !streams.full_range {
        // ffmpeg rounds the colour planes down when it changes the range: at 8 bits, the colours are half a level too
        // low (measured). At 12 bits, the error is 0.1 level. The last filter then changes the frame to 8 bits.
        // For 10 bits, a table: with the scale filter of ffmpeg 6, white is 1019 and not 1023.
        scale.push(match options.ten_bits {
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
    let (last, format) = match options.ten_bits {
        true => (
            "scale=in_range=pc:out_range=pc,format=yuv420p10le",
            "yuv420p10le",
        ),
        false => ("format=yuvj420p", "yuvj420p"),
    };
    // A band stream goes into a square at its row (see `band_offset`), lens 0 on top as for a square stream.
    let pad = file.band.map_or(String::new(), |row| {
        let size = streams.size;
        format!("pad={size}:{size}:0:{row},")
    });
    // Each lens gets the frame rate as its clock: output frame n is the picture at the time n / fps. vstack alone pairs
    // the frames by time: a lens that is one tick late gives each frame two times.
    let start = match range.first > 0 || !file.file_times {
        true => 0.0,
        false => streams.start_s,
    };
    // Wrong times: the number of the frame gives its time and the start of the range.
    let count = match !file.file_times {
        true => format!("select=gte(n\\,{}),setpts=N/({})/TB,", range.first, rate),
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
        rate
    );
    let lenses = if streams.side_by_side {
        let size = streams.size;
        format!(
            "[0:v:0]{clock},split[a][b];[a]crop={size}:{size}:0:0[l0];[b]crop={size}:{size}:{size}:0[l1];[l0][l1]"
        )
    } else {
        let (lens0, lens1) = match file.second_lens {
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
    let mut command = Args::default();
    command.args(["-v", "error", "-nostdin"]);
    // One filter thread is sufficient for vstack and the format change.
    command.args(["-filter_complex_threads", "1"]);
    // More decoder threads do not make an 8K lens stream faster (measured), but they use much more memory.
    for input in std::iter::once(file.input).chain(file.second_lens) {
        if let Some(hwaccel) = &options.hwaccel {
            command.args(["-hwaccel", hwaccel]);
        }
        if let Some(threads) = options.threads {
            command.args(["-threads", &threads.to_string()]);
        }
        // A quarter of a frame before the first frame of the range: the clock then rounds its time to 0, also when the
        // time is not exact.
        if range.first > 0 && file.file_times {
            let seek = streams.start_s + (range.first as f64 - 0.25) / streams.fps();
            command.args(["-ss", &format!("{seek:.6}")]);
        }
        command
            // Else the HEVC decoder is silent about damage inside a frame.
            .args(["-err_detect", "explode"])
            // Else ffmpeg ends with the status 69 when most frames are damaged, and the good frames are lost.
            .args(["-max_error_rate", "1"])
            // After the defaults: thus an option of the user replaces a default.
            .args(&options.args)
            .arg("-i")
            .arg(file_arg(input));
    }
    command
        .arg("-filter_complex")
        .arg(format!("{lenses}vstack=inputs=2,{repeat}{scale}{last}[v]"))
        // passthrough: after the clock, no frame is dropped or repeated.
        .args(["-map", "[v]", "-fps_mode", "passthrough"])
        // The decoder stops by itself after the last frame of the range. Else it writes errors to a closed pipe.
        .args(["-frames:v", &(range.count + range.repeat_last).to_string()]);
    command.args(["-f", "rawvideo", "-pix_fmt", format, "pipe:1"]);
    command.0
}

fn rate_text([n, d]: [u32; 2]) -> String {
    format!("{n}/{d}")
}

/// The colour options of the frames that the decoder gives: they have full range.
pub(crate) fn colour_args(streams: &LensStreams) -> Vec<String> {
    let names = ["-color_primaries", "-color_trc", "-colorspace"];
    let mut args: Vec<String> = (names.iter().zip(streams.colour))
        .filter(|&(_, value)| value != 2)
        .flat_map(|(name, value)| [name.to_string(), value.to_string()])
        .collect();
    args.extend(["-color_range", "pc"].map(String::from));
    args
}

/// The `-ss` and `-t` input options that cut the sound to the frames of `range`. None for all the frames.
#[doc(hidden)]
pub fn sound_range(start_s: f64, fps: f64, frame_count: usize, range: FrameRange) -> Vec<String> {
    match range.first > 0 || range.count < frame_count || start_s > 0.0 {
        true => vec![
            "-ss".into(),
            format!("{:.6}", start_s + range.first as f64 / fps),
            "-t".into(),
            format!("{:.6}", range.count as f64 / fps),
        ],
        false => Vec::new(),
    }
}

/// The input options for the sound of the range `cut`, from a file of the recording or from a list ([`sound_list`]).
#[doc(hidden)]
pub fn sound_input(list: bool, cut: Vec<String>) -> Vec<String> {
    if !list {
        return cut;
    }
    // safe: the paths in the list are the inputs of the user, in any folder. auto_convert: ffmpeg also reads the video of
    // the files here, and would stop at damage in it.
    let options = ["-f", "concat", "-safe", "0", "-auto_convert", "0"];
    options.map(String::from).into_iter().chain(cut).collect()
}

/// A file of a recording for [`sound_list`].
#[doc(hidden)]
pub struct SoundFile<'a> {
    pub input: &'a Path,
    /// The time of the first picture (s).
    pub start_s: f64,
    pub fps: f64,
    /// The number of output frames.
    pub frames: usize,
    /// How many of them are after the last frame of the file (see [`crate::Recording::part_gaps`]).
    pub gap: usize,
    pub sound: Option<SoundSpan>,
}

/// The list of the files for the ffmpeg input `concat`, which gives their sound as one stream. The camera writes
/// the sound packet after packet into the next file: in our recording, the sound of the first file is 31 ms longer than
/// its picture. Thus, the sound of a file starts at the end of the sound before it, and only a larger difference from the
/// picture (lost sound) makes a gap. When the file before also lost its last frames, a hole in the sound is lost sound.
/// When only its frames are lost, its sound stops where the next one starts: ffmpeg does not copy sounds that overlap.
#[doc(hidden)]
pub fn sound_list(files: &[SoundFile]) -> Result<String> {
    let mut text = String::from("ffconcat version 1.0\n");
    let (mut before, mut sound_end, mut hole) = (0, None::<f64>, 0.1);
    // The time of the start of each file on the clock of the first, and the time in the file where its sound stops.
    let mut starts = Vec::new();
    let mut stops = vec![String::new(); files.len()];
    let mut file_start_before = 0.0;
    for file in files {
        let picture = files[0].start_s + before as f64 / file.fps;
        let mut start = picture - file.start_s;
        if let Some(SoundSpan {
            start_s: from,
            seconds,
            file_start_s: file_start,
        }) = file.sound
        {
            start = match sound_end {
                Some(end) if (-0.1..hole).contains(&(start + from - end)) => end - from,
                Some(end) if start + from < end => {
                    let last = starts.len() - 1;
                    let stop = start + from - starts[last] + file_start_before;
                    stops[last] = format!("outpoint {stop:.6}\n");
                    start
                }
                _ => start,
            };
            file_start_before = file_start;
            sound_end = Some(start + from + seconds);
        }
        starts.push(start);
        before += file.frames;
        hole = if file.gap > 0 { 0.0 } else { 0.1 };
    }
    starts.push(before as f64 / files[0].fps);
    for ((file, stop), start) in files.iter().zip(stops).zip(starts.windows(2)) {
        let file = std::path::absolute(file.input)?;
        // ffmpeg reads the list line by line: the text after a line break is an option of its own.
        let Some(file) = file.to_str().filter(|file| !file.contains(['\n', '\r'])) else {
            return invalid(format!(
                "the path {file:?} is not Unicode, or it has a line break: it cannot be a part"
            ));
        };
        text += &format!(
            "file 'file:{}'\n{stop}duration {:.6}\n",
            file.replace('\'', r"'\''"),
            start[1] - start[0]
        );
    }
    Ok(text)
}

/// The sound of the video.
#[doc(hidden)]
pub enum Sound<'a> {
    None,
    /// That of the recording, without a new encode.
    Copy,
    /// A file with raw samples (`f32le`), which has only the range.
    Samples {
        file: &'a Path,
        rate: usize,
        channels: usize,
    },
}

#[doc(hidden)]
pub struct EncoderInput<'a> {
    pub size: (usize, usize),
    pub ten_bits: bool,
    pub rate: [u32; 2],
    /// The colour tags of the frames.
    pub colour_args: &'a [String],
    /// The first file of the recording: it has the date.
    pub input: &'a Path,
    pub sound_list: Option<&'a Path>,
    /// See [`sound_range`].
    pub sound_range: Vec<String>,
    pub sound: Sound<'a>,
    /// The first point of the GPS track. It is in the trailer, thus ffmpeg cannot copy it.
    pub place: Option<GpsFix>,
    pub video: &'a [String],
    pub output: &'a Path,
}

/// The encoder: raw stitched frames from the pipe (input 0), the sound and the metadata of the recording (input 1), and the
/// raw samples of the sound (input 2) when there are some.
#[doc(hidden)]
pub fn encoder_args(encoder: &EncoderInput) -> Vec<OsString> {
    let (width, height) = encoder.size;
    let mut command = Args::default();
    command
        // Without -xerror, ffmpeg ends the audio at a part of the file that it cannot read, and gives no error.
        .args(["-v", "error", "-y", "-xerror"])
        .args(["-f", "rawvideo", "-pix_fmt"])
        .arg(match encoder.ten_bits {
            true => "yuv420p10le",
            false => "yuv420p",
        })
        .args(["-s", &format!("{width}x{height}"), "-framerate"])
        .arg(rate_text(encoder.rate))
        // The colour tags of the source on the pipe input. Thus, the output gets them, and ffmpeg does not
        // convert the frames: with the tags on the output only, ffmpeg changes full range to limited range.
        .args(encoder.colour_args)
        .args(["-i", "pipe:0"]);
    // The audio of the same range. ffmpeg cuts the copied audio at the packets (approximately 21 ms).
    let cut = !encoder.sound_range.is_empty();
    command
        .args(sound_input(
            encoder.sound_list.is_some(),
            encoder.sound_range.clone(),
        ))
        .arg("-i")
        .arg(file_arg(encoder.sound_list.unwrap_or(encoder.input)));
    let mut metadata = 1;
    if let Sound::Samples {
        file,
        rate,
        channels,
    } = encoder.sound
    {
        command
            .args(["-f", "f32le", "-ar"])
            .arg(rate.to_string())
            .arg("-ac")
            .arg(channels.to_string())
            .arg("-i")
            .arg(file_arg(file));
        metadata += usize::from(encoder.sound_list.is_some());
    }
    // A list does not give the metadata of its files.
    if encoder.sound_list.is_some() {
        command.arg("-i").arg(file_arg(encoder.input));
        metadata += 1;
    }
    command.args(["-map", "0:v:0"]);
    match encoder.sound {
        Sound::None => command.arg("-an"),
        // Studio uses 128k. The X5 records approximately 190k: 256k loses less in this second encode.
        Sound::Samples { .. } => command.args(["-map", "2:a", "-c:a", "aac", "-b:a", "256k"]),
        Sound::Copy => command.args(["-map", "1:a?", "-c:a", "copy"]),
    };
    if cut {
        // Else the file keeps the copied audio from the key frame before the start, and only hides it.
        command.args(["-copypriorss", "0"]);
    }
    command
        // The global metadata (for example creation_time) of the .insv. ffmpeg copies it from input 0 only.
        .args(["-map_metadata", &metadata.to_string()]);
    if let Some(at) = encoder.place {
        // ISO 6709, with the digits that an Android phone writes.
        let place = format!("location={:+08.4}{:+09.4}/", at.latitude, at.longitude);
        command.args(["-metadata", &place]);
    }
    command.args(encoder.video).arg(file_arg(encoder.output));
    command.0
}

/// Tells if the video encoder of ffmpeg makes HEVC. The MP4 file then needs `-tag:v hvc1`: Apple players do not play it
/// without this tag.
#[doc(hidden)]
pub fn is_hevc(encoder: &str) -> bool {
    encoder.starts_with("hevc") || matches!(encoder, "libx265" | "libkvazaar")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_break_in_a_name_does_not_add_a_file_to_the_sound_list() {
        let list = |name: &str| {
            sound_list(&[SoundFile {
                input: Path::new(name),
                start_s: 0.0,
                fps: 30.0,
                frames: 30,
                gap: 0,
                sound: None,
            }])
        };
        assert!(list("a b.insv").unwrap().contains("a b.insv'\n"));
        for name in ["a\nfile other.insv", "a\rfile other.insv"] {
            let error = list(name).unwrap_err().to_string();
            assert!(error.contains("line break"), "{error}");
        }
    }
}
