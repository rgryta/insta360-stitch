//! The files that the viewer shows: photos, recordings and their small copies.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;

use insta360_stitch::{
    ffmpeg::{range_of_part, DecoderArgs},
    next_part_of, video_key_samples, video_sample_times, DiveCase, FrameOptions, Image, LiveView,
    Recording, RecordingOptions, Stitcher, VideoStitcher, VideoStitcherOptions,
};

use crate::input::*;
use crate::sound::SoundPart;
use crate::{program, Result};

/// The largest difference (s) between the ends of a recording and of its small copy.
pub const LENGTH_TOLERANCE: f64 = 0.5;

/// A stitched panorama, or two lens pictures.
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// The data is the planes Y, U and V with half the size for the colours (full range). Else it is RGBA.
    pub yuv: bool,
    /// The picture is not stitched: the two lens pictures, lens 0 on top. The window draws them with these positions.
    pub live: Option<Live>,
    pub data: Vec<u8>,
}

/// Where the lens pictures of a frame show the directions of a view.
#[derive(Clone)]
pub struct Live {
    pub view: Arc<LiveView>,
    pub n: usize,
    /// The height of the lens streams as a part of their width. The decoder puts them at the lower end of a square.
    pub band: f32,
}

impl Live {
    /// As [`LiveView::points`], for the pictures from the decoder.
    pub fn points(&self, directions: &[f32]) -> insta360_stitch::Result<Vec<f32>> {
        let mut points = self.view.points(self.n, directions)?;
        for point in points.as_chunks_mut::<5>().0 {
            for y in [1, 3] {
                point[y] = 1.0 - (1.0 - point[y]) * self.band;
            }
        }
        Ok(points)
    }
}

/// Tells if the name is that of a photo. All other files are videos.
pub fn is_photo(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    ["insp", "jpg", "jpeg"].contains(&extension.to_ascii_lowercase().as_str())
}

/// Stitches a photo. `limit`: the largest width of a texture. Also tells if the camera was in a dive case, and gives a
/// note about a damaged photo.
pub fn photo(
    path: &Path,
    dive_case: DiveCase,
    limit: usize,
) -> Result<(Picture, bool, Vec<String>)> {
    let mut trailer = trailer_of(path)?;
    trailer.dive_case = dive_case;
    let stitcher = Stitcher::new(trailer);
    check_supported(path, &stitcher)?;
    let mut notes = Vec::new();
    let decoded = decode_photo(path, &mut notes)?;
    let (width, height) = (decoded.width() as usize, decoded.height() as usize);
    let source = Image {
        width,
        height,
        channels: 3,
        data: decoded.as_raw(),
    };
    let stitched = stitcher.photo(&source, None)?;
    let picture = rgba(&stitched, width, height, width.div_ceil(limit));
    Ok((picture, stitcher.trailer.has_dive_case(), notes))
}

/// Makes an RGBA picture that is `step` times smaller: each pixel is the mean of `step` x `step` pixels.
fn rgba(rgb: &[u8], width: usize, height: usize, step: usize) -> Picture {
    let (small, rows) = (width / step, height / step);
    let mut data = Vec::with_capacity(small * rows * 4);
    for y in 0..rows {
        for x in 0..small {
            for channel in 0..3 {
                let row = |r| 3 * ((y * step + r) * width + x * step) + channel;
                let sum: usize = (0..step)
                    .flat_map(|r| (0..step).map(move |c| row(r) + 3 * c))
                    .map(|at| usize::from(rgb[at]))
                    .sum();
                data.push((sum / (step * step)) as u8);
            }
            data.push(255);
        }
    }
    Picture {
        width: small,
        height: rows,
        yuv: false,
        live: None,
        data,
    }
}

/// A recording, or a small copy that the user opened. Times are seconds from its first frame.
pub struct Video {
    /// The time of the last frame.
    pub end: f64,
    pub fps: f64,
    pub notes: Vec<String>,
    pub has_dive_case: bool,
    /// From the small copies of the camera (.lrv), if they are there.
    pub small: Option<Track>,
    /// From the recording, for the play and for a drag without a small copy.
    pub play: Track,
    /// From the recording, with all pixels and with the seam flow.
    pub sharp: Track,
}

impl Video {
    /// `limit`: the largest width of a texture.
    pub fn open(path: &Path, dive_case: DiveCase, limit: usize) -> Result<Video> {
        let mut parts = parts_of(path);
        let mut without = None;
        let (source, mut notes) = loop {
            match Source::open(&parts, dive_case) {
                // The user asked only for the first file: the others are there as long as they fit.
                Err(error) if parts.len() > 1 => without = parts.pop().zip(Some(error)),
                opened => break opened?,
            }
        };
        if let Some((part, error)) = without {
            let name = part.file_name().unwrap_or_default().to_string_lossy();
            notes.push(format!(
                "The video has only the files before {name}: {error}"
            ));
        }
        let source = Rc::new(source);
        let end = source.time_of(source.recording.rotations.len() - 1);
        // A small copy that is not of this recording, or that is damaged, is not necessary for the view.
        let small = small_copies_of(&parts)
            .and_then(|parts| Source::open(&parts, dive_case).ok())
            .map(|(small, _)| small)
            .filter(|small| {
                (small.time_of(small.recording.rotations.len() - 1) - end).abs() < LENGTH_TOLERANCE
            });
        // The GPU stitches a width that is a multiple of 8.
        let lenses = (2 * source.parts[0].probe.lens_size).min(limit / 8 * 8);
        Ok(Video {
            end,
            fps: source.recording.fps,
            notes,
            has_dive_case: source.recording.stitcher.trailer.has_dive_case(),
            small: small.and_then(|small| {
                let width = 2 * small.parts[0].probe.lens_size;
                Track::new(Rc::new(small), width, true).ok()
            }),
            // 4K is sufficient for the play, and the pixels of 8K would cost 4 times the work.
            play: Track::new(source.clone(), lenses.min(3840), true)?,
            sharp: Track::new(source, lenses, false)?,
        })
    }
}

/// The files of a split recording from `path` on.
fn parts_of(path: &Path) -> Vec<PathBuf> {
    let next = |part: &PathBuf| next_part_of(part).filter(|next| next.exists());
    std::iter::successors(Some(path.to_path_buf()), next).collect()
}

/// The small copies of all the parts.
fn small_copies_of(parts: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let small = |part: &PathBuf| {
        let names = insta360_stitch::small_copies_of(part)?;
        names.into_iter().find(|file| file.exists())
    };
    parts.iter().map(small).collect()
}

/// The files of a video, and the rotation of each frame.
struct Source {
    parts: Vec<Part>,
    recording: Recording,
    /// The output frames that are key frames, in order. Empty if they are not known.
    keys: Vec<usize>,
}

impl Source {
    /// Also gives the notes for the user.
    fn open(paths: &[PathBuf], dive_case: DiveCase) -> Result<(Source, Vec<String>)> {
        let path = &paths[0];
        check_supported(path, &Stitcher::new(trailer_of(path)?))?;
        let options = RecordingOptions {
            dive_case: Some(dive_case),
            ..Default::default()
        };
        let (parts, mut recording) = open_recording("ffprobe", paths, None, &options)?;
        let notes = std::mem::take(&mut recording.notes);
        let source = Source {
            keys: keys_of(&parts, recording.fps).unwrap_or_default(),
            parts,
            recording,
        };
        Ok((source, notes))
    }

    fn time_of(&self, n: usize) -> f64 {
        n as f64 / self.recording.fps
    }
}

/// The key frames of all the parts. `None` if the times of the file are not usable: the decoder then counts all frames.
pub fn keys_of(parts: &[Part], fps: f64) -> Option<Vec<usize>> {
    let (mut keys, mut before) = (Vec::new(), 0);
    for part in parts {
        if part.probe.wrong_times {
            return None;
        }
        let mut file = std::io::BufReader::new(open(&part.input).ok()?);
        let times = video_sample_times(&mut file, 0).ok()??;
        let samples = video_key_samples(&mut file, 0).ok()??;
        let frames = samples.iter().filter_map(|&sample| times.get(sample));
        keys.extend(
            frames
                .map(|time| (time * fps).round() as usize)
                .filter(|&frame| frame < part.frames)
                .map(|frame| before + frame),
        );
        before += part.frames;
    }
    Some(keys)
}

/// One way to show a video: a source, and the size of the pictures.
pub struct Track {
    source: Rc<Source>,
    /// The width of a stitched picture. The lens pictures have at most half of it.
    width: usize,
    /// The window draws the lens pictures without a stitch. The seam flow and the colour fusion are then not in the picture.
    live: Option<Arc<LiveView>>,
    /// The value of `-hwaccel` for ffmpeg.
    pub hwaccel: Option<&'static str>,
    /// It starts with the first picture: it can use much memory of the GPU.
    stitcher: Option<VideoStitcher>,
}

/// What a decoder gives.
pub struct Decode {
    /// One for each file, in order, with the number of its first frame.
    pub commands: Vec<(Command, usize)>,
    /// The number of the first frame.
    pub first: usize,
    pub frame_bytes: usize,
}

impl Track {
    fn new(source: Rc<Source>, width: usize, live: bool) -> Result<Self> {
        let probe = &source.parts[0].probe;
        // The start of a hardware decoder takes longer than the decode of a small copy (measured: 0.4 s, not 0.16 s).
        let hwaccel = match probe.is_small_copy() {
            true => None,
            false => Some("auto"),
        };
        let view = || {
            let (stitcher, rotations) = (
                &source.recording.stitcher,
                source.recording.rotations.clone(),
            );
            LiveView::video(stitcher, rotations, probe.lens_size, probe.is_small_copy())
        };
        Ok(Track {
            live: live.then(view).transpose()?.map(Arc::new),
            source,
            width,
            hwaccel,
            stitcher: None,
        })
    }

    /// The frame that shows at `time`.
    pub fn frame_at(&self, time: f64) -> usize {
        let frame = (time * self.source.recording.fps).round().max(0.0) as usize;
        frame.min(self.last())
    }

    /// The number of the last frame.
    pub fn last(&self) -> usize {
        self.source.recording.rotations.len() - 1
    }

    pub fn time_of(&self, n: usize) -> f64 {
        self.source.time_of(n)
    }

    fn stitcher(&mut self) -> Result<&mut VideoStitcher> {
        if self.stitcher.is_none() {
            let probe = &self.source.parts[0].probe;
            let options = FrameOptions {
                width: Some(self.width),
                scaled_lens_size: Some(self.lens_size()),
                small_copy: probe.is_small_copy(),
                ..Default::default()
            };
            let stitcher = &self.source.recording.stitcher;
            let frames = stitcher.frame_stitcher(probe.lens_size, &options)?;
            let rotations = self.source.recording.rotations.clone();
            let options = VideoStitcherOptions::default();
            self.stitcher = Some(VideoStitcher::new(frames, rotations, &options));
        }
        Ok(self.stitcher.as_mut().expect("it is there now"))
    }

    fn lens_size(&self) -> usize {
        self.source.parts[0].probe.lens_size.min(self.width / 2)
    }

    /// Decodes `count` frames from frame `first`, or to the end.
    pub fn decode(&mut self, first: usize, count: usize) -> Result<Decode> {
        self.decode_with(first, count, self.hwaccel, &[])
    }

    /// Decodes only frame `n`, without the hardware decoder.
    pub fn decode_software(&mut self, n: usize) -> Result<Decode> {
        self.decode_with(n, 1, None, &[])
    }

    /// Decodes only the last key frame at or before frame `n`: this is much faster than frame `n` itself. Without known
    /// key frames, it decodes frame `n`.
    pub fn decode_key(&mut self, n: usize) -> Result<Decode> {
        let at = self.source.recording.first + n;
        let keys = &self.source.keys;
        let key = keys[..keys.partition_point(|&key| key <= at)].last();
        match key.and_then(|key| key.checked_sub(self.source.recording.first)) {
            Some(key) => {
                let options = ["-skip_frame", "nokey"].map(String::from);
                self.decode_with(key, 1, None, &options)
            }
            None => self.decode(n, 1),
        }
    }

    /// The sound from frame `first` to the end.
    pub fn sound(&self, first: usize) -> Vec<SoundPart> {
        let ranges = self.ranges(first, usize::MAX).into_iter();
        ranges
            .map(|(part, range)| SoundPart {
                input: part.input.clone(),
                range: audio_range(&part.probe, range),
                seconds: range.count as f64 / part.probe.fps,
            })
            .collect()
    }

    /// The parts that have the `count` frames from frame `first`, and the frames in each part.
    fn ranges(&self, first: usize, count: usize) -> Vec<(&Part, FrameRange)> {
        let source = &self.source;
        let range = FrameRange {
            first: source.recording.first + first,
            count: count.min(source.recording.rotations.len() - first),
            repeat_last: 0,
        };
        let mut before = 0;
        let mut ranges = Vec::new();
        for part in &source.parts {
            ranges.extend(range_of_part(range, before, part.frames).map(|range| (part, range)));
            before += part.frames;
        }
        ranges
    }

    fn decode_with(
        &mut self,
        first: usize,
        count: usize,
        hwaccel: Option<&str>,
        args: &[String],
    ) -> Result<Decode> {
        let (source, lens) = (&self.source, self.lens_size());
        let options = DecoderArgs {
            scaled_lens_size: Some(lens),
            hwaccel: hwaccel.map(String::from),
            threads: Some(4),
            args: args.to_vec(),
            ..Default::default()
        };
        let frames = first..first + count.min(source.recording.rotations.len() - first);
        let (mut commands, mut n) = (Vec::new(), first);
        for run in (source.recording).decoder_args(&files_of(&source.parts), frames, &options)? {
            let mut command = program("ffmpeg");
            command.args(run.args);
            commands.push((command, n));
            n += run.frame_count;
        }
        Ok(Decode {
            commands,
            first,
            // Two lens pictures, and the colours with half the size.
            frame_bytes: 3 * lens * lens,
        })
    }

    /// Makes the picture of frame `n`.
    pub fn picture(&mut self, n: usize, frame: Vec<u8>) -> Result<Picture> {
        if let Some(view) = &self.live {
            let (probe, lens) = (&self.source.parts[0].probe, self.lens_size());
            return Ok(Picture {
                width: lens,
                height: 2 * lens,
                yuv: true,
                live: Some(Live {
                    view: view.clone(),
                    n,
                    band: probe.lens_height as f32 / probe.lens_size as f32,
                }),
                data: frame,
            });
        }
        let video = self.stitcher()?;
        let data = video.frame(n, &frame)?;
        Ok(Picture {
            width: video.frames().width(),
            height: video.frames().height(),
            yuv: true,
            live: None,
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_photo_is_not_wider_than_the_limit() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/synthetic_x5.insp"
        );
        // The photo has 64 pixels.
        let widths = [64, 63].map(|limit| {
            photo(path.as_ref(), DiveCase::default(), limit)
                .unwrap()
                .0
                .width
        });
        assert_eq!(widths, [64, 32]);
    }

    #[test]
    fn finds_the_next_parts_and_the_small_copies_by_name() {
        let folder = std::env::temp_dir().join(format!("i360-viewer-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str| folder.join(name);
        for name in [
            "VID_20260101_120000_00_001.insv",
            "VID_20260101_120000_00_002.insv",
            "VID_20260101_120000_00_004.insv",
            "LRV_20260101_120000_01_001.lrv",
        ] {
            std::fs::write(file(name), "").unwrap();
        }
        let first = file("VID_20260101_120000_00_001.insv");
        let parts = parts_of(&first);
        assert_eq!(
            parts,
            [first.clone(), file("VID_20260101_120000_00_002.insv")]
        );
        let small = file("LRV_20260101_120000_01_001.lrv");
        assert_eq!(small_copies_of(&parts[..1]), Some(vec![small.clone()]));
        // One small copy is not there: no small copies.
        assert_eq!(small_copies_of(&parts), None);
        assert_eq!(small_copies_of(&[small]), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_short_file_of_the_second_lens_gives_the_common_frames_and_a_note() {
        use crate::trailer;
        let has = |tool| Command::new(tool).arg("-version").output().is_ok();
        if !has("ffmpeg") || !has("ffprobe") {
            return trailer::skipped("INSTA360_EXPECT_FFMPEG", "no ffmpeg");
        }
        let folder = std::env::temp_dir().join(format!("i360-lenses-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let lens = |name: &str, frames: &str| {
            let file = folder.join(name);
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .args(["testsrc=size=64x64:rate=30", "-frames:v", frames])
                .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-f", "mp4"])
                .arg(&file)
                .status()
                .unwrap();
            assert!(status.success());
            file
        };
        let first = lens("VID_20260101_120000_00_001.insv", "30");
        lens("VID_20260101_120000_10_001.insv", "15");
        let mut bytes = std::fs::read(&first).unwrap();
        let imu = trailer::imu_samples(3000, 1000, [-4096, 0, 0], 1_000_000);
        bytes.extend(trailer::trailer(&[
            trailer::record(0x300, &imu),
            trailer::metadata(&[
                trailer::field_bytes(5, trailer::OFFSET.as_bytes()),
                trailer::field_varint(24, 2_000_000),
            ]),
        ]));
        std::fs::write(&first, bytes).unwrap();
        let video = Video::open(&first, DiveCase::default(), 8192)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(video.end, 14.0 / 30.0);
        let notes = video.notes.join("\n");
        assert!(notes.contains("30 and 15 frames"), "{notes}");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_large_photo_gets_smaller_by_the_mean() {
        let rgb: Vec<u8> = (0..4 * 2 * 3).map(|i| i * 10).collect();
        let same = rgba(&rgb, 4, 2, 1);
        assert_eq!((same.width, same.height), (4, 2));
        assert_eq!(same.data[..8], [0, 10, 20, 255, 30, 40, 50, 255]);
        let half = rgba(&rgb, 4, 2, 2);
        assert_eq!((half.width, half.height), (2, 1));
        // Red of the first pixel: the mean of 0, 30, 120 and 150.
        assert_eq!(half.data[..4], [75, 85, 95, 255]);
    }

    #[test]
    fn the_last_frame_and_the_sound_of_a_part_stay_until_the_next_part() {
        let has = |tool| Command::new(tool).arg("-version").output().is_ok();
        if !has("ffmpeg") || !has("ffprobe") {
            crate::trailer::skipped("INSTA360_EXPECT_FFMPEG", "no ffmpeg");
            return;
        }
        use crate::trailer::{field_bytes, field_varint, imu_samples, metadata, record, trailer};
        let folder = std::env::temp_dir().join(format!("i360-gap-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let time = |n: u64| 2_000_000 + n * 1_000_000 / 30;
        // The first file has the frames 0 to 27 of 30, and its exposure table has all of them.
        let files = [(1, 0, 28), (2, 30, 20)].map(|(number, first, count)| {
            let video = folder.join("video.mp4");
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("color=size=256x256:rate=30,format=yuv420p,geq=lum=4*(N+{first}):cb=128:cr=128,setparams=range=pc,format=yuvj420p"))
                .args(["-map", "0", "-map", "0", "-frames:v", &count.to_string()])
                .args(["-c:v", "libx264", "-qp", "0", "-bf", "0", "-color_range", "pc"])
                .arg(&video)
                .status();
            assert!(status.unwrap().success());
            let mut bytes = std::fs::read(&video).unwrap();
            let exposures = (0..60).flat_map(|n| [time(n).to_le_bytes(), 0.001f64.to_le_bytes()]);
            bytes.extend(trailer(&[
                record(0x300, &imu_samples(4000, 1000, [-4096, 0, 0], 1_000_000)),
                record(0x400, &exposures.flatten().collect::<Vec<u8>>()),
                metadata(&[
                    field_bytes(5, crate::trailer::OFFSET.as_bytes()),
                    field_varint(24, time(first)),
                ]),
            ]));
            let file = folder.join(format!("VID_20260101_130000_00_00{number}.insv"));
            std::fs::write(&file, bytes).unwrap();
            file
        });
        // The lens streams have 256 pixels.
        let widths = [8192, 500].map(|limit| {
            Video::open(&files[0], DiveCase::default(), limit)
                .unwrap()
                .sharp
                .width
        });
        assert_eq!(widths, [512, 496]);
        let mut track = Video::open(&files[0], DiveCase::default(), 8192)
            .unwrap()
            .play;
        assert_eq!(track.last(), 49);
        for first in [0, 29, 40] {
            let decode = track.decode(first, usize::MAX).unwrap();
            let mut shown = Vec::new();
            for (mut command, _) in decode.commands {
                let pictures = command.output().unwrap().stdout;
                let frames = pictures.chunks(decode.frame_bytes);
                shown.extend(frames.map(|frame| (usize::from(frame[256 * 128 + 128]) + 2) / 4));
            }
            let want: Vec<usize> = (first..50)
                .map(|n| if (28..30).contains(&n) { 27 } else { n })
                .collect();
            assert_eq!(shown, want);
            let seconds: f64 = track.sound(first).iter().map(|part| part.seconds).sum();
            assert!((seconds - (50 - first) as f64 / 30.0).abs() < 1e-9);
        }
        std::fs::remove_dir_all(folder).ok();
    }
}
