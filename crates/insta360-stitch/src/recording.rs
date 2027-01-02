//! The camera data of a video recording, ready for a stitch frame by frame: which frame of the files each output frame
//! shows, its rotation, and the frames that Insta360 Studio keeps. The caller decodes the pictures.

use crate::bullet_time::{bullet_time_cut, bullet_time_rotations};
use crate::error::{at_path, invalid, open_file, unsupported, Error, Result};
use crate::ffmpeg::{
    colour_args, decoder_args, encoder_args, is_hevc, range_of_part, sound_list, sound_range,
    DecoderArgs, DecoderRun, EncoderArgs, EncoderInput, FrameRange, Sound, SoundFile, SourceFile,
};
use crate::mp4::{
    check_different_files, lens_streams, max_samples, sound_span, video_sample_times, LensStreams,
};
use crate::orientation::Stabilization;
use crate::trailer::{
    frame_times_us, read_imu, read_trailer, uses_exposure_table, uses_recorded_frame_times,
    DiveCase, GpsFix, Imu, Trailer,
};
use crate::video::FrameRotation;
use crate::{band_offset, Stitcher};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

/// A file of a recording. The camera splits a long recording into more files.
pub struct RecordingPart<R> {
    /// The name of the file, for the messages.
    pub name: String,
    /// The .insv or .lrv file with the trailer.
    pub file: R,
    /// The trailer of the file, from [`crate::read_trailer`].
    pub trailer: Trailer,
    /// The file with the stream of lens 1, when each lens has its own file (X3, ONE X2, ONE X).
    pub second_lens: Option<R>,
    /// The number of frames that the decoder gives for this file.
    pub frame_count: usize,
    /// The lens streams of the file. `None` if its header does not have them.
    pub streams: Option<LensStreams>,
}

impl RecordingPart<BufReader<File>> {
    /// Opens the file at `path` and reads its trailer. `second_lens` is as in the fields. `frame_count`: `None` takes the
    /// number from the header of the file.
    pub fn open(
        path: impl AsRef<Path>,
        second_lens: Option<impl AsRef<Path>>,
        frame_count: impl Into<Option<usize>>,
    ) -> Result<Self> {
        let path = path.as_ref();
        let file = BufReader::new(open_file(path)?);
        let second_lens = second_lens.map(open_file).transpose()?.map(BufReader::new);
        RecordingPart::new(path.display().to_string(), file, second_lens, frame_count)
    }
}

impl<R: Read + Seek> RecordingPart<R> {
    /// Reads the trailer and the header of `file`. The other arguments are as in [`RecordingPart::open`].
    pub fn new(
        name: String,
        mut file: R,
        mut second_lens: Option<R>,
        frame_count: impl Into<Option<usize>>,
    ) -> Result<Self> {
        let named = |error| match error {
            Error::Io(error) => at_path("read", Path::new(&name))(error),
            Error::Unsupported(why) => Error::Unsupported(format!("{name}: {why}")),
            Error::InvalidArgument(why) => Error::InvalidArgument(format!("{name}: {why}")),
        };
        let trailer = read_trailer(&mut file).map_err(named)?;
        let streams = lens_streams(&mut file, second_lens.as_mut());
        let frame_count = match frame_count.into() {
            Some(count) => count,
            None => {
                streams
                    .as_ref()
                    .map_err(|error| named(Error::Unsupported(error.to_string())))?
                    .frame_count
            }
        };
        let streams = streams.ok();
        Ok(RecordingPart {
            name,
            file,
            trailer,
            second_lens,
            frame_count,
            streams,
        })
    }
}

/// The options of [`Recording::open`]. The default is that of Insta360 Studio.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordingOptions {
    /// `None`: follow for a TimeShift, else lock.
    pub stabilization: Option<Stabilization>,
    /// Corrects the rolling shutter, if the file has its time.
    pub rolling_shutter: bool,
    /// The time range (s). The first frame is at 0. `None`: from the start or to the end, with the cut of `camera_trim`.
    pub start: Option<f64>,
    pub end: Option<f64>,
    /// Cuts an end without a time as Studio: the trim that the camera wrote, and the part of a Bullet Time clip where the
    /// camera turns.
    pub camera_trim: bool,
    /// The rotations of the Bullet Time view: the centre of the picture looks along the stick, with the world up on top.
    /// In place of `stabilization`. Only for a Bullet Time clip.
    pub bullet_time_view: bool,
    /// The lens model for a recording with a dive case. `None`: as `Trailer::dive_case` of the first file (the default is
    /// under water), and [`Recording::notes`] then tells it.
    pub dive_case: Option<DiveCase>,
}

impl Default for RecordingOptions {
    fn default() -> Self {
        RecordingOptions {
            stabilization: None,
            rolling_shutter: true,
            start: None,
            end: None,
            camera_trim: true,
            bullet_time_view: false,
            dive_case: None,
        }
    }
}

/// The camera data of a video recording of one or more files.
///
/// Output frame n is at the time n / fps from the start of the recording. A frame that the camera did not write repeats
/// the frame before it: the filter `fps` of ffmpeg does the same.
pub struct Recording {
    /// The calibration and the metadata. For more than one file, the exposures of all of them.
    pub stitcher: Stitcher,
    /// The frame rate of the output.
    pub fps: f64,
    /// The lens streams of the first file. The other files have the same picture size and frame rate. `None` if the header
    /// of the file does not have them.
    pub streams: Option<LensStreams>,
    /// The number of output frames of the whole recording.
    pub frame_count: usize,
    /// The number of output frames of each file, with those of `part_gaps`.
    pub part_frames: Vec<usize>,
    /// The number of missing frames between the end of each file and the next file. The last frame of the file repeats for
    /// this time.
    pub part_gaps: Vec<usize>,
    /// `false`: the frame times in the files are not usable. Each frame of the files is then one output frame.
    pub file_times: bool,
    /// The first frame of the range.
    pub first: usize,
    /// The rotation of each frame of the range: entry i is for output frame `first` + i.
    pub rotations: Arc<[FrameRotation]>,
    /// The first and the last frame of a Bullet Time cut.
    pub bullet_time_cut: Option<(usize, usize)>,
    /// The range goes to the end of the recording, and no option or cut asked for its end.
    pub to_end: bool,
    /// The streams of each file.
    part_streams: Vec<Option<LensStreams>>,
    /// What is not as usual with this recording, for the user. One sentence or more each, without a full stop at the end.
    pub notes: Vec<String>,
}

impl Recording {
    /// Reads the frame times and the motion data of the files. `fps`: the frame rate of the video streams. `None` takes it
    /// from the header of the first file.
    ///
    /// A rotation with the rolling shutter correction needs 840 bytes: 90 MB for each hour at 30 fps.
    pub fn open<R: Read + Seek>(
        parts: &mut [RecordingPart<R>],
        fps: impl Into<Option<f64>>,
        options: &RecordingOptions,
    ) -> Result<Recording> {
        let Some(first) = parts.first() else {
            return invalid("a recording needs at least one file");
        };
        let streams = first.streams.clone();
        let Some(fps) = fps.into().or(streams.as_ref().map(LensStreams::fps)) else {
            return unsupported(format!(
                "{} does not have its frame rate in its header",
                first.name
            ));
        };
        let pictures = |part: &RecordingPart<R>| {
            let streams = part.streams.as_ref()?;
            Some((
                streams.size,
                streams.height,
                streams.side_by_side,
                streams.rate,
            ))
        };
        let of_first = pictures(first);
        if let Some(part) = (parts.iter())
            .find(|part| of_first.is_some() && pictures(part).is_some_and(|p| Some(p) != of_first))
        {
            return invalid(format!(
                "{} is not the next part of the recording: it has a different picture size or frame rate",
                part.name
            ));
        }
        // The work for a follow view and for a Bullet Time view grows with the frame rate. The cameras record up to 240 fps.
        if !(fps > 0.0 && fps <= 1000.0) {
            return invalid(format!("{fps} is not a frame rate"));
        }
        // The largest number of frames in all the files.
        let mut most = 0;
        for part in parts.iter_mut() {
            if part.frame_count == 0 {
                return invalid(format!("{} cannot have 0 frames", part.name));
            }
            let frames = max_samples(part.file.seek(SeekFrom::End(0))?) as usize;
            if part.frame_count > frames {
                return invalid(format!(
                    "{} is too small for {} frames",
                    part.name, part.frame_count
                ));
            }
            most += frames;
        }
        let mut stitcher = Stitcher::new(parts[0].trailer.clone());
        if let Some(why) = stitcher.unsupported_reason() {
            return unsupported(why);
        }
        if options.bullet_time_view && !stitcher.trailer.is_bullet_time() {
            return invalid("the Bullet Time view is only for a Bullet Time clip");
        }
        let mut notes = Vec::new();

        // The times of the frames of each file.
        let mut same_times = Ok(());
        let mut times = Some(Vec::with_capacity(parts.len()));
        for part in parts.iter_mut() {
            let times_of = |file: &mut R, stream| video_sample_times(file, stream).ok().flatten();
            let first = times_of(&mut part.file, 0);
            let second = match &mut part.second_lens {
                Some(file) => times_of(file, 0),
                None => times_of(&mut part.file, 1),
            };
            same_times = same_times.and(lens_times_agree(first.as_deref(), second.as_deref()));
            // The files can differ by a frame, or by some lost frames. From half a second, it is not the same recording.
            if let (Some(_), Some(a), Some(b)) = (&part.second_lens, &first, &second) {
                if a.len().abs_diff(b.len()) as f64 >= 0.5 * fps {
                    notes.push(format!(
                        "the files of the two lenses do not have the same length: {} and its second file have {} and {} \
                         frames. One of them is of another recording, or it is not complete",
                        part.name,
                        a.len(),
                        b.len()
                    ));
                }
            }
            if let Some(times) = first.as_ref().filter(|t| t.len() < part.frame_count) {
                same_times = Err(format!(
                    "{} has the times of {} frames, not of {}",
                    part.name,
                    times.len(),
                    part.frame_count
                ));
            }
            let first = first.and_then(|times| Some(times.get(..part.frame_count)?.to_vec()));
            times = times.zip(first).map(|(mut all, times)| {
                all.push(times);
                all
            });
        }
        let planned = match &times {
            Some(times) => same_times.and_then(|()| possible_times(times, fps, most)),
            None => same_times,
        };
        let mut joined = join_parts(parts, times.as_deref().filter(|_| planned.is_ok()), fps)?;
        let planned = planned.and_then(|()| match &joined.video_times {
            Some(times) => timeline(times, fps, most),
            None => Ok(None),
        });
        let file_times = planned.is_ok();
        let timeline = match planned {
            Ok(timeline) => timeline,
            Err(why) => {
                notes.push(format!(
                    "{why}. Each frame of the recording is one output frame"
                ));
                joined = join_parts(parts, None, fps)?;
                None
            }
        };
        let Joined {
            trailer,
            video_times,
            entries,
            part_frames,
            part_gaps,
        } = joined;
        stitcher.trailer = trailer;
        match options.dive_case {
            Some(place) => stitcher.trailer.dive_case = place,
            None if stitcher.trailer.has_dive_case() => {
                let place = match stitcher.trailer.dive_case {
                    DiveCase::Underwater => "under water",
                    DiveCase::AboveWater => "above water",
                };
                notes.push(format!(
                    "the camera was in a dive case. The stitch uses the lens model for {place}: the file does not tell \
                     where the camera was"
                ));
            }
            None => {}
        }
        let trailer = &stitcher.trailer;
        let timeline = timeline.as_deref();
        let file_frames = entries.len();
        let frame_count = timeline.map_or(file_frames, <[usize]>::len);
        if timeline.is_some() {
            notes.push(format!(
                "the recording has {file_frames} frames in the time of {frame_count}. The frame before each gap is repeated"
            ));
        }

        // The camera data has one entry for each frame of the files, or also entries of missing frames.
        let one_for_each = entries.iter().enumerate().all(|(n, &entry)| n == entry);
        let camera_frames = match entries.iter().max() {
            Some(&last) if !one_for_each => usable_entries(trailer, last + 1, frame_count),
            _ => file_frames,
        };
        let camera_timeline: Option<Vec<usize>> = match timeline {
            Some(timeline) => Some(timeline.iter().map(|&frame| entries[frame]).collect()),
            None => (!one_for_each).then(|| entries.clone()),
        };
        let camera_timeline = camera_timeline.as_deref();

        let trim_ms = if options.camera_trim {
            trailer.trim_ms
        } else {
            [0, 0]
        };
        let asked = (options.start, options.end);
        let (start, end) = camera_trim(fps, frame_count, trim_ms, asked.0, asked.1);
        // Studio cuts a Bullet Time clip to the part where the camera turns (see `bullet_time_cut`).
        let cut_bullet_time =
            options.camera_trim && trailer.is_bullet_time() && (start.is_none() || end.is_none());

        let view = options.bullet_time_view;
        let mode = match view {
            true => Stabilization::Off,
            false => stabilization_for(options.stabilization, trailer.is_time_shift()),
        };
        let rolling = options.rolling_shutter;
        let mut files: Vec<_> = parts
            .iter_mut()
            .map(|part| (&mut part.file, &part.trailer))
            .collect();
        // Lock, follow and the rolling shutter correction need the full IMU stream. Off uses the IMU window of the
        // trailer for its orientation.
        let imu = match (mode, rolling) {
            // The Bullet Time view needs the level of each frame.
            _ if view => read_imu(&mut files)?,
            (Stabilization::Off, false) if !cut_bullet_time => Imu::default(),
            // Without IMU data, the video has no stabilization (`stabilize` adds a note), no rolling shutter correction
            // and no Bullet Time cut. A read error stays an error.
            _ => imu_or_empty(read_imu(&mut files))?,
        };
        let (mode, rotations) = stabilize(mode, &mut notes, |mode| {
            stitcher.frame_motions(&imu, camera_frames, fps, mode, rolling)
        })?;
        let mut rotations = on_timeline(rotations, camera_timeline);
        let levels = match view || cut_bullet_time {
            true => {
                match stitcher.frame_rotations(&imu, camera_frames, fps, Stabilization::Lock) {
                    // The cut is a default, not a request: without the level of the frames, the clip is not cut.
                    Err(Error::Unsupported(why)) if !view => {
                        notes.push(format!("{why}. The Bullet Time clip is not cut"));
                        Vec::new()
                    }
                    levels => levels?,
                }
            }
            false => Vec::new(),
        };
        let levels = on_timeline(levels, camera_timeline);
        if view {
            bullet_time_rotations(&mut rotations, &levels, fps);
        }
        let cut = cut_bullet_time
            .then(|| gyro_span(trailer))
            .flatten()
            .and_then(|span| bullet_time_cut(&levels, fps, span));
        drop(levels);

        // The cut fills only the ends that have no time.
        let time = |frame: usize| frame as f64 / fps;
        let start = start.or(cut.map(|cut| time(cut.0)));
        let end = end.or(cut.map(|cut| time(cut.1)));
        let trimmed = (start.is_some(), end.is_some()) != (asked.0.is_some(), asked.1.is_some());
        let (first, count) =
            frame_range(fps, frame_count, start, end).map_err(|error| match error {
                Error::InvalidArgument(why) if trimmed => {
                    Error::InvalidArgument(format!("{why}. The camera trim of the file applies"))
                }
                error => error,
            })?;
        // The last frame of a file also stays when the range starts in the gap after it.
        let ends_a_file = |frame: usize| {
            let mut before = 0;
            parts.iter().any(|part| {
                before += part.frame_count;
                before == frame + 1
            })
        };
        if let Some(timeline) = timeline.filter(|timeline| !ends_a_file(timeline[first])) {
            start_after_gap(&mut rotations, timeline, first);
        }
        let rotations = rotations_of_range(rotations, (first, count));

        if mode != Stabilization::Off && !uses_recorded_frame_times(trailer, camera_frames) {
            notes.push(
                "the file does not have the time of all frames, the frame times use the frame rate"
                    .into(),
            );
        }
        let stabilized = mode != Stabilization::Off || view;
        let rows_corrected =
            (rotations.first()).is_some_and(|rotation| !rotation.rows[0].is_empty());
        if stabilized || rows_corrected {
            // A timelapse has the attitude of the camera in place of the IMU stream.
            let attitude = trailer.attitude.iter().flatten();
            let attitude_times: Vec<f64> = attitude.map(|sample| sample.time_us).collect();
            let motion_times = if imu.is_empty() {
                &attitude_times
            } else {
                &imu.ts
            };
            let times = frame_times_us(trailer, camera_frames, fps);
            let times = on_timeline(times, camera_timeline);
            let missing = frames_without_motion(&times, motion_times, (first, count));
            if let Some(frame) = missing.first() {
                let lost = match stabilized {
                    true => "The video is not stabilized there",
                    false => "The rolling shutter is not corrected there",
                };
                notes.push(format!("the motion data has no samples at {} of the {count} frames, the first is frame {frame}. {lost}", missing.len()));
            }
        }
        // A TimeShift or timelapse has its own capture time for each frame, thus a step in the video is normal there.
        if mode != Stabilization::Off && trailer.frame_times.is_none() {
            let camera_times = frame_times_us(trailer, camera_frames, fps);
            let camera_times = on_timeline(camera_times, Some(&entries));
            let end = first + count;
            let end = timeline.map_or(end, |timeline| timeline[end - 1] + 1);
            if let Some(frame) = video_times
                .as_deref()
                .and_then(|video| first_unmatched_frame(video, &camera_times, fps, end))
            {
                notes.push(format!("the time step before frame {frame} of the video is not in the camera frame times (a dropped frame?). The stabilization from this frame can be one frame early or late"));
            }
        }
        Ok(Recording {
            stitcher,
            fps,
            streams,
            frame_count,
            part_frames,
            part_gaps,
            file_times,
            first,
            rotations: rotations.into(),
            bullet_time_cut: cut,
            to_end: end.is_none(),
            part_streams: parts.iter().map(|part| part.streams.clone()).collect(),
            notes,
        })
    }

    /// The arguments of ffmpeg (5.1 or later) that give the frames `frames` of the range to the stitcher, for example
    /// `0..recording.rotations.len()`. A recording of more than one file needs one run after the other. `files`: the paths of
    /// the files in the order of the parts, each with that of its second lens.
    ///
    /// If `frames` does not start at 0, call [`crate::VideoStitcher::seek`] with its start before the first `push`: else each
    /// frame gets the rotation of another frame.
    pub fn decoder_args(
        &self,
        files: &[(&Path, Option<&Path>)],
        frames: Range<usize>,
        options: &DecoderArgs,
    ) -> Result<Vec<DecoderRun>> {
        let range = self.ffmpeg_range(files, frames)?;
        let (mut runs, mut before) = (Vec::new(), 0);
        for (n, &(input, second_lens)) in files.iter().enumerate() {
            let part_frames = self.part_frames[n];
            if let Some(range) = range_of_part(range, before, part_frames) {
                let streams = self.streams_of(n)?;
                if let Some(size) = options.scaled_lens_size {
                    if size == 0 || size % 2 == 1 || size > streams.size {
                        return invalid(format!(
                            "{size} is not a size for lens pictures of {} pixels",
                            streams.size
                        ));
                    }
                }
                let file = SourceFile {
                    input,
                    second_lens,
                    streams,
                    file_times: self.file_times,
                    band: band_offset(&self.stitcher.trailer, streams.size, streams.height)?,
                };
                runs.push(DecoderRun {
                    frame_count: range.count,
                    args: decoder_args(
                        &file,
                        options,
                        range.of_file(part_frames - self.part_gaps[n]),
                    ),
                });
            }
            before += part_frames;
        }
        Ok(runs)
    }

    /// The arguments of ffmpeg (5.1 or later) that make a video from the stitched frames `frames` of the range on its
    /// standard input. The video gets the sound, the date, the first GPS position and the colour tags of the
    /// recording. `files` is as in
    /// [`Recording::decoder_args`]. For the 360 degree metadata, call [`crate::write_spherical_mp4_file`] after it.
    pub fn encoder_args(
        &self,
        files: &[(&Path, Option<&Path>)],
        frames: Range<usize>,
        options: &EncoderArgs,
    ) -> Result<Vec<OsString>> {
        let range = self.ffmpeg_range(files, frames)?;
        let streams = self.streams_of(0)?;
        crate::stitch::check_width(options.width)?;
        if files.len() > 1 && options.sound_list.is_none() {
            return invalid("a recording of more than one file needs a sound list");
        }
        for &(input, second_lens) in files {
            check_different_files(input, options.output)?;
            if let Some(second_lens) = second_lens {
                check_different_files(second_lens, options.output)?;
            }
        }
        let default = match options.ten_bits {
            true => ["-c:v", "libx265", "-crf", "20", "-pix_fmt", "yuv420p10le"],
            false => ["-c:v", "libx264", "-crf", "20", "-pix_fmt", "yuv420p"],
        };
        let mut video = match options.video.is_empty() {
            true => default.map(String::from).to_vec(),
            false => options.video.clone(),
        };
        if video.iter().any(|arg| is_hevc(arg)) {
            video.splice(0..0, ["-tag:v".into(), "hvc1".into()]);
        }
        Ok(encoder_args(&EncoderInput {
            size: (options.width, options.width / 2),
            ten_bits: options.ten_bits,
            rate: streams.rate,
            colour_args: &colour_args(streams),
            input: files[0].0,
            sound_list: options.sound_list,
            sound_range: sound_range(streams.start_s, streams.fps(), self.frame_count, range),
            sound: Sound::Copy,
            place: self.gps_track(true).first().copied(),
            video: &video,
            output: options.output,
        }))
    }

    /// The text of the file for [`EncoderArgs::sound_list`]: it joins the sound of the files. It has the full paths of
    /// the files. `files` is as in [`Recording::decoder_args`].
    pub fn sound_list(&self, files: &[(&Path, Option<&Path>)]) -> Result<String> {
        self.check_files(files)?;
        let mut sounds = Vec::new();
        for (n, &(input, _)) in files.iter().enumerate() {
            let streams = self.streams_of(n)?;
            sounds.push(SoundFile {
                input,
                start_s: streams.start_s,
                fps: streams.fps(),
                frames: self.part_frames[n],
                gap: self.part_gaps[n],
                sound: sound_span(&mut BufReader::new(open_file(input)?))?,
            });
        }
        sound_list(&sounds)
    }

    fn check_files(&self, files: &[(&Path, Option<&Path>)]) -> Result<()> {
        match files.len() == self.part_frames.len() {
            true => Ok(()),
            false => invalid(format!(
                "the recording has {} files, not {}",
                self.part_frames.len(),
                files.len()
            )),
        }
    }

    fn streams_of(&self, part: usize) -> Result<&LensStreams> {
        let Some(streams) = &self.part_streams[part] else {
            return unsupported("the header of a file does not have the lens streams");
        };
        // The caller can round it, for example to 29.97, but the pictures must stay those of the rotations to the end.
        if (streams.fps() / self.fps - 1.0).abs() * self.frame_count as f64 > 0.5 {
            return invalid(format!(
                "the recording has {} frames/s, but its files have {}",
                self.fps,
                streams.fps()
            ));
        }
        Ok(streams)
    }

    /// `frames` of the range as frames of the recording.
    fn ffmpeg_range(
        &self,
        files: &[(&Path, Option<&Path>)],
        frames: Range<usize>,
    ) -> Result<FrameRange> {
        self.check_files(files)?;
        if frames.start >= frames.end || frames.end > self.rotations.len() {
            return invalid(format!(
                "the frames {} to {} are not in the range of {} frames",
                frames.start,
                frames.end,
                self.rotations.len()
            ));
        }
        Ok(FrameRange {
            first: self.first + frames.start,
            count: frames.len(),
            repeat_last: 0,
        })
    }

    /// The highlight marks of the user in all the files, in ms of the output from the start of the recording (output frame n
    /// is at n / fps, also when the range starts later). [`Trailer::highlights_ms`] gives the time of the recording instead: a
    /// TimeShift or a timelapse is much shorter in the output.
    pub fn highlights_ms(&self) -> Vec<f64> {
        let trailer = &self.stitcher.trailer;
        let end = self.frame_count as f64 * 1000.0 / self.fps;
        let mut marks = match &trailer.frame_times {
            None => trailer.highlights_ms(),
            Some(times) => (trailer.highlights.iter())
                .filter_map(|&mark| {
                    let next = times.partition_point(|&time| time <= mark);
                    let before = next.checked_sub(1)?;
                    let part = match times.get(next) {
                        Some(after) => (mark - times[before]) / (after - times[before]),
                        None => 0.0,
                    };
                    Some((before as f64 + part) * 1000.0 / self.fps)
                })
                .collect(),
        };
        marks.retain(|&mark| mark <= end);
        marks
    }

    /// The GPS track of all the files, see [`Trailer::gps_track`].
    pub fn gps_track(&self, smooth: bool) -> Vec<GpsFix> {
        self.stitcher.trailer.gps_track(smooth)
    }

    /// The GPS track of all the files as a GPX file, see [`Trailer::gpx`].
    pub fn gpx(&self, smooth: bool) -> Result<Option<String>> {
        self.stitcher.trailer.gpx(smooth)
    }
}

/// The files of a recording as one.
struct Joined {
    trailer: Trailer,
    /// The time (s) of each frame of the files. `None`: each frame of the files is one output frame.
    video_times: Option<Vec<f64>>,
    /// The entry of the camera data for each frame of the files. Entry 0 is that of the first frame.
    entries: Vec<usize>,
    part_frames: Vec<usize>,
    part_gaps: Vec<usize>,
}

/// Joins the camera data of the files and puts their frames on one clock. A file starts one frame after the end of the
/// file before, or later: at its place in the exposure table, when the table has frames that the file before does not
/// have. `times`: the times of the frames of each file (s).
fn join_parts<R>(
    parts: &[RecordingPart<R>],
    times: Option<&[Vec<f64>]>,
    fps: f64,
) -> Result<Joined> {
    let mut trailer = parts[0].trailer.clone();
    let mut video_times = times.map(|_| Vec::new());
    let mut entries = Vec::new();
    let (mut part_frames, mut part_gaps) = (Vec::<usize>::new(), Vec::new());
    // The number of entries to the end of the file before.
    let mut end = 0usize;
    for (n, part) in parts.iter().enumerate() {
        let mut start = end;
        if n > 0 {
            // A table that has the frames of the files, but ends before `end`, shows that a time in the files is wrong.
            let has = |count| uses_exposure_table(&trailer, count);
            let before = match has(entries.len()) && !has(end) {
                true => entries.len(),
                false => end,
            };
            // The join drops the table when the next file has none.
            let place = trailer.exposures_before(&part.trailer);
            let joined = trailer.join_next_part(&part.trailer, before, fps);
            let cannot = |why: &dyn std::fmt::Display| format!("cannot join {}: {why}", part.name);
            joined.map_err(|error| match &error {
                Error::Unsupported(_) => Error::Unsupported(cannot(&error)),
                _ => Error::InvalidArgument(cannot(&error)),
            })?;
            let joined_place = trailer.exposures_before(&part.trailer);
            start = joined_place.or(place).unwrap_or(end);
            if times.is_some() {
                part_gaps[n - 1] = start.saturating_sub(end);
                part_frames[n - 1] += part_gaps[n - 1];
            }
        }
        let times = times.map(|times| times[n].as_slice());
        let frames = times.map_or(part.frame_count, |times| place_after(times, fps));
        let own = times.and_then(|times| entries_of_frames(&part.trailer, times, fps));
        end = match &own {
            Some(own) => start + own.last().map_or(0, |last| last + 1),
            None => start + frames,
        };
        let own = own.unwrap_or_else(|| (0..part.frame_count).collect());
        entries.extend(own.iter().map(|entry| start + entry));
        let before: usize = part_frames.iter().sum();
        if let (Some(all), Some(times)) = (&mut video_times, times) {
            all.extend(times.iter().map(|time| before as f64 / fps + time));
        }
        part_frames.push(frames);
        part_gaps.push(0);
    }
    // Without a table for all the frames, the frame rate gives the times: the entries are then the places of the frames.
    let count = entries.iter().max().map_or(0, |last| last + 1);
    if let (false, Some(times)) = (uses_exposure_table(&trailer, count), &video_times) {
        entries = entries_of_frames(&trailer, times, fps).unwrap_or(entries);
    }
    Ok(Joined {
        trailer,
        video_times,
        entries,
        part_frames,
        part_gaps,
    })
}

/// The requested stabilization, else the default of Insta360 Studio: follow for a TimeShift recording, else lock.
fn stabilization_for(requested: Option<Stabilization>, time_shift: bool) -> Stabilization {
    match requested {
        Some(mode) => mode,
        None if time_shift => Stabilization::Follow,
        None => Stabilization::Lock,
    }
}

/// The IMU data, or no data if the file has none (the "unsupported" error). Other errors stay.
fn imu_or_empty(imu: Result<Imu>) -> Result<Imu> {
    match imu {
        Err(Error::Unsupported(_)) => Ok(Imu::default()),
        imu => imu,
    }
}

/// Gives the frame rotations of `mode`. Lock and follow need orientations from the IMU stream. Without them,
/// the video uses off, with a note.
fn stabilize<T>(
    mode: Stabilization,
    notes: &mut Vec<String>,
    rotations: impl Fn(Stabilization) -> Result<Vec<T>>,
) -> Result<(Stabilization, Vec<T>)> {
    match rotations(mode) {
        Err(Error::Unsupported(why)) if mode != Stabilization::Off => {
            notes.push(format!("{why}. The video is not stabilized"));
            Ok((Stabilization::Off, rotations(Stabilization::Off)?))
        }
        rotations => Ok((mode, rotations?)),
    }
}

/// The number of output frames to the end of the last frame of a file. `video_s`: the times of its frames (s).
fn place_after(video_s: &[f64], fps: f64) -> usize {
    (video_s.last()).map_or(0, |&last| ((last * fps).round() as usize).saturating_add(1))
}

/// Refuses a wrong time in the files: it would give an output without end, or with more frames than `most`. `Recording`
/// then does not use the times.
fn possible_times(
    files: &[impl AsRef<[f64]>],
    fps: f64,
    most: usize,
) -> std::result::Result<(), String> {
    let files = files.iter().map(AsRef::as_ref);
    let frames: usize = files.clone().map(<[f64]>::len).sum();
    let count = files.fold(0usize, |all, times| {
        all.saturating_add(place_after(times, fps))
    });
    match count > most.min(10 * frames) {
        true => Err(format!(
            "the recording has {frames} frames in the time of {count}: its frame times are not usable"
        )),
        false => Ok(()),
    }
}

/// The frame of the file that ffmpeg shows in each output frame. Output frame n is at the time n / `fps`: a frame that
/// the camera did not write repeats the frame before it. `video_s`: the times of the frames of the file (s). `None` if
/// each frame of the file is one output frame. `most`: see [`possible_times`].
fn timeline(
    video_s: &[f64],
    fps: f64,
    most: usize,
) -> std::result::Result<Option<Vec<usize>>, String> {
    let place = |time: f64| (time * fps).round() as usize;
    if video_s.iter().enumerate().all(|(n, &t)| place(t) == n) {
        return Ok(None);
    }
    possible_times(&[video_s], fps, most)?;
    let count = place_after(video_s, fps);
    let mut frame = 0;
    let shown = (0..count).map(|n| {
        while video_s.get(frame + 1).is_some_and(|&t| place(t) <= n) {
            frame += 1;
        }
        frame
    });
    Ok(Some(shown.collect()))
}

/// Refuses the frame times `first` and `second` (s) of the two lens streams when one has a wrong time: that lens would
/// stop for the time of the error. With the same number of frames, the two streams end at the same time, also when each
/// of them misses other frames.
fn lens_times_agree(
    first: Option<&[f64]>,
    second: Option<&[f64]>,
) -> std::result::Result<(), String> {
    if let (Some(first), Some(second)) = (first, second) {
        let ends = first.last().zip(second.last());
        if first.len() == second.len() && ends.is_some_and(|(a, b)| (a - b).abs() > 1.0) {
            return Err(
                "the two lens streams have different frame times: they are not usable".into(),
            );
        }
    }
    Ok(())
}

/// Gives the frames at the start of a range (from frame `first`) that are in a gap the rotation of the frame after the
/// gap: ffmpeg starts at the range, thus it does not have the frame before the gap.
fn start_after_gap<T: Clone>(rotations: &mut [T], timeline: &[usize], first: usize) {
    if first > 0 && timeline[first - 1] == timeline[first] && !rotations.is_empty() {
        let next = timeline.partition_point(|&frame| frame <= timeline[first]);
        let rotation = rotations[next].clone();
        rotations[first..next].fill(rotation);
    }
}

/// The output frames of the range (`first`, `count`) that have no motion sample within 0.1 s: the motion data starts late, ends early or has a
/// gap. They get their rotation from the nearest samples. `times`: the time of each output frame (us).
/// `motion_times`: the times of the samples, in time order.
fn frames_without_motion(
    times: &[f64],
    motion_times: &[f64],
    (first, count): (usize, usize),
) -> Vec<usize> {
    let near = |time: f64| {
        let next = motion_times.partition_point(|&sample| sample < time - 100_000.0);
        (motion_times.get(next)).is_some_and(|&sample| sample <= time + 100_000.0)
    };
    (first..first + count)
        .filter(|&frame| !near(times[frame]))
        .collect()
}

/// The value of each output frame, from the entries of the camera data (see `timeline` and `entries_of_frames`).
fn on_timeline<T: Clone>(values: Vec<T>, timeline: Option<&[usize]>) -> Vec<T> {
    match timeline {
        Some(timeline) if !values.is_empty() => {
            timeline.iter().map(|&n| values[n].clone()).collect()
        }
        _ => values,
    }
}

/// The largest number of entries of the camera data up to `most` that have their times from the same source as `least`
/// entries: a recorded table, or the frame rate.
fn usable_entries(trailer: &Trailer, least: usize, most: usize) -> usize {
    let recorded = |count: usize| uses_recorded_frame_times(trailer, count);
    let counts: Vec<usize> = (least..=most.max(least)).collect();
    let usable = counts.partition_point(|&count| recorded(count) == recorded(least));
    counts[usable - 1]
}

/// The entry of the camera data for each frame of a file. The camera data can also have frames that are not in the video
/// (all or some of them, see `timeline`). `None` if the entries do not fit the frames. `video_s`: the times of the
/// frames (s).
fn entries_of_frames(trailer: &Trailer, video_s: &[f64], fps: f64) -> Option<Vec<usize>> {
    let frames = video_s.len();
    let fits = |times: &[f64]| first_unmatched_frame(video_s, times, fps, frames).is_none();
    let no_gap = (video_s.iter().enumerate()).all(|(n, &t)| (t * fps).round() as usize == n);
    // A TimeShift or timelapse has one time for each frame of the file.
    if no_gap || trailer.frame_times.is_some() || fits(&frame_times_us(trailer, frames, fps)) {
        return Some((0..frames).collect());
    }
    // The table can have fewer entries than there are output frames.
    let count = usable_entries(trailer, frames, place_after(video_s, fps));
    let times = frame_times_us(trailer, count, fps);
    // From the entry of one frame, the entry of the next frame is the one with the nearest time step.
    let mut entries = vec![0];
    for step in video_s.windows(2) {
        let last = entries[entries.len() - 1];
        let time = times[last] + (step[1] - step[0]) * 1e6;
        let nearer = |pair: &&[f64]| (pair[1] - time).abs() < (pair[0] - time).abs();
        entries.push(last + times[last..].windows(2).take_while(nearer).count());
    }
    let of_file: Vec<f64> = entries.iter().map(|&entry| times[entry]).collect();
    fits(&of_file).then_some(entries)
}

/// The first frame before `end` where the step from the frame before it in the video (`video_s`, s) and in the camera
/// times (`camera_us`, µs) differ by more than half a frame. The frames of a video take the camera times in order,
/// thus a frame that only one of them has moves the times of all frames after it by one frame. A step at or after
/// `end` (the first frame that is not stitched) does not change the stitched frames.
fn first_unmatched_frame(
    video_s: &[f64],
    camera_us: &[f64],
    fps: f64,
    end: usize,
) -> Option<usize> {
    let half = 0.5e6 / fps;
    (1..video_s.len().min(camera_us.len()).min(end)).find(|&n| {
        let video = (video_s[n] - video_s[n - 1]) * 1e6;
        ((camera_us[n] - camera_us[n - 1]) - video).abs() > half
    })
}

/// The tolerance of the time range, in seconds. Studio uses the same value.
const RANGE_TOLERANCE: f64 = 0.001;

/// The frames of the time range `start` to `end` (seconds) of a video with `fps` and `frame_count`: the numbers of
/// the first frame and of the frames. Frame n is at the time n / fps. Studio keeps every frame with a time from
/// `start` to `end`, with a tolerance of 1 ms, and it does not resample.
fn frame_range(
    fps: f64,
    frame_count: usize,
    start: Option<f64>,
    end: Option<f64>,
) -> Result<(usize, usize)> {
    if start.into_iter().chain(end).any(f64::is_nan) {
        return invalid("a time of the range is not a number");
    }
    let first = start.map_or(0.0, |start| {
        ((start - RANGE_TOLERANCE) * fps).ceil().max(0.0)
    }) as usize;
    let last = end.map_or(f64::INFINITY, |end| ((end + RANGE_TOLERANCE) * fps).floor());
    let last = last.min(frame_count as f64 - 1.0);
    if first as f64 > last {
        return invalid(format!(
            "the time range has no frame: the video has {frame_count} frames at {fps:.3} fps ({:.3} s)",
            frame_count as f64 / fps
        ));
    }
    Ok((first, last as usize - first + 1))
}

/// The time range (`start`, `end`) with the trim of the camera (`trim_ms`, see `Trailer::trim_ms`) at each end that
/// has no time. As Insta360 Studio, the first frame is (int)(start trim * fps / 1000) and the last frame is
/// (int)((duration - end trim) * fps / 1000), with the times in ms. A trim that leaves no frame does not apply.
fn camera_trim(
    fps: f64,
    frame_count: usize,
    trim_ms: [u64; 2],
    start: Option<f64>,
    end: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    let frame = |ms: f64| (ms * fps / 1000.0) as usize;
    let duration_ms = frame_count as f64 * 1000.0 / fps;
    let first = frame(trim_ms[0] as f64);
    // Studio keeps the frame at the end time too.
    let last = frame((duration_ms - trim_ms[1] as f64).max(0.0)).min(frame_count - 1);
    if first > last {
        return (start, end);
    }
    (
        start.or((trim_ms[0] > 0).then_some(first as f64 / fps)),
        end.or((trim_ms[1] > 0).then_some(last as f64 / fps)),
    )
}

/// The times (s, from the first frame) of the first motion sample at or after the first frame and of the last motion
/// sample. shortcut: the trailer keeps the samples up to 120 s after the first frame; a Bullet Time clip is shorter.
fn gyro_span(trailer: &Trailer) -> Option<(f64, f64)> {
    let (imu, first_frame) = (trailer.imu.as_ref()?, trailer.first_frame_us?);
    let first = imu.ts.iter().find(|&&t| t >= first_frame)?;
    Some((
        (first - first_frame) / 1e6,
        (imu.ts.last()? - first_frame) / 1e6,
    ))
}

/// Keeps only the rotations of the frames of the range (`first`, `count`). The rotation of the frame `first + i` is then at `i`.
fn rotations_of_range<T>(mut rotations: Vec<T>, (first, count): (usize, usize)) -> Vec<T> {
    rotations.truncate(first + count);
    rotations.drain(..first.min(rotations.len()));
    rotations.shrink_to_fit();
    rotations
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::IDENTITY;

    #[test]
    fn the_timeline_repeats_the_frame_before_a_gap() {
        let times = |places: &[f64]| -> Vec<f64> { places.iter().map(|p| p / 30.0).collect() };
        // Each frame of the file is one output frame, also when a time is one tick late.
        assert_eq!(
            timeline(&times(&[0.0, 1.0, 2.001, 3.0]), 30.0, 100).unwrap(),
            None
        );
        assert_eq!(timeline(&[], 30.0, 100).unwrap(), None);
        let gap = timeline(&times(&[0.0, 1.0, 4.0, 5.0]), 30.0, 100)
            .unwrap()
            .unwrap();
        assert_eq!(gap, [0, 1, 1, 1, 2, 3]);
        assert_eq!(on_timeline(vec!['a', 'b', 'c', 'd'], Some(&gap)).len(), 6);
        assert!(on_timeline(Vec::<u8>::new(), Some(&gap)).is_empty());
        // A wrong time in the file does not give an output without end.
        assert!(timeline(&times(&[0.0, 1000.0]), 30.0, 100).is_err());
    }

    #[test]
    fn the_time_range_keeps_the_frames_that_studio_keeps() {
        let ntsc = 30000.0 / 1001.0;
        // Studio exports of three clips: the trim of the project, the frames of the source, the frames that Studio wrote.
        assert_eq!(
            frame_range(ntsc, 2089, Some(2.96963), Some(66.7)).unwrap(),
            (89, 1911)
        );
        assert_eq!(
            frame_range(ntsc, 446, Some(2.96963), Some(11.8785)).unwrap(),
            (89, 268)
        );
        assert_eq!(
            frame_range(60000.0 / 1001.0, 233, Some(0.0), Some(3.88722)).unwrap(),
            (0, 233)
        );
        assert_eq!(
            frame_range(120000.0 / 1001.0, 392, None, Some(3.26159)).unwrap(),
            (0, 392)
        );
        // No range is the whole video; a range after the end is an error; an end before the start too.
        assert_eq!(frame_range(24.0, 80, None, None).unwrap(), (0, 80));
        assert_eq!(frame_range(24.0, 80, Some(1.0), None).unwrap(), (24, 56));
        assert!(frame_range(24.0, 80, Some(10.0), None).is_err());
        assert!(frame_range(24.0, 80, Some(2.0), Some(1.0)).is_err());
        for (start, end) in [(Some(f64::NAN), None), (None, Some(f64::NAN))] {
            let refused = frame_range(24.0, 80, start, end);
            assert!(matches!(refused, Err(Error::InvalidArgument(_))));
        }
        assert_eq!(
            frame_range(24.0, 80, None, Some(f64::INFINITY)).unwrap(),
            (0, 80)
        );
        // A frame a little before the start time (within 1 ms) is in the range.
        assert_eq!(
            frame_range(24.0, 80, Some(1.0004), Some(1.0)).unwrap(),
            (24, 1)
        );
    }

    #[test]
    fn the_camera_trim_cuts_the_frames_that_studio_cuts_by_default() {
        let range = |fps: f64, n: usize, trim: [u64; 2], start: Option<f64>, end: Option<f64>| {
            let (start, end) = camera_trim(fps, n, trim, start, end);
            frame_range(fps, n, start, end).unwrap()
        };
        // The frame counts of Studio exports of 3000/3000 ms clips: 451 frames at 25 fps give 302, 732 and 446
        // frames at 29.97 fps give 554 and 268.
        let ntsc = 30000.0 / 1001.0;
        assert_eq!(range(25.0, 451, [3000, 3000], None, None), (75, 302));
        assert_eq!(range(ntsc, 732, [3000, 3000], None, None), (89, 554));
        assert_eq!(range(ntsc, 446, [3000, 3000], None, None), (89, 268));
        assert_eq!(range(25.0, 750, [3000, 0], None, None), (75, 675));
        assert_eq!(range(25.0, 750, [0, 0], None, None), (0, 750));
        // A time that the user gives replaces the trim at that end.
        assert_eq!(range(25.0, 750, [3000, 3000], Some(1.0), None), (25, 651));
        assert_eq!(range(25.0, 750, [3000, 3000], None, Some(20.0)), (75, 426));
        // A trim that leaves no frame does not apply.
        assert_eq!(range(25.0, 100, [3000, 3000], None, None), (0, 100));
    }

    #[test]
    fn a_step_of_the_video_that_the_camera_times_do_not_have_is_found() {
        let fps = 30.0;
        let video: Vec<f64> = [0, 1, 2, 4, 5].iter().map(|&n| n as f64 / fps).collect();
        // The camera times have the same gap, with some jitter: the frames agree.
        let camera = [0.0, 33_400.0, 66_600.0, 133_300.0, 166_700.0];
        assert_eq!(first_unmatched_frame(&video, &camera, fps, 5), None);
        // The camera times have no gap: from frame 3, each frame gets the times of the frame before it.
        let camera = [0.0, 33_333.0, 66_667.0, 100_000.0, 133_333.0];
        assert_eq!(first_unmatched_frame(&video, &camera, fps, 5), Some(3));
        // A gap in the camera times only.
        let video = [0.0, 1.0 / fps, 2.0 / fps];
        assert_eq!(
            first_unmatched_frame(&video, &[0.0, 66_667.0, 100_000.0], fps, 3),
            Some(1)
        );
        // A step after the last stitched frame does not change the stitched frames.
        let video = [0.0, 1.0 / fps, 2.0 / fps, 4.0 / fps];
        let camera = [0.0, 33_333.0, 66_667.0, 100_000.0];
        assert_eq!(first_unmatched_frame(&video, &camera, fps, 3), None);
        assert_eq!(first_unmatched_frame(&video, &camera, fps, 4), Some(3));
    }

    #[test]
    fn the_stabilization_is_the_requested_one_else_follow_for_a_time_shift_else_lock() {
        assert_eq!(stabilization_for(None, false), Stabilization::Lock);
        assert_eq!(stabilization_for(None, true), Stabilization::Follow);
        for time_shift in [false, true] {
            let off = stabilization_for(Some(Stabilization::Off), time_shift);
            assert_eq!(off, Stabilization::Off);
            let lock = stabilization_for(Some(Stabilization::Lock), time_shift);
            assert_eq!(lock, Stabilization::Lock);
        }
    }

    #[test]
    fn lock_without_orientations_uses_off_and_other_errors_stop() {
        let rotations = |error: fn() -> Error| {
            move |mode| match mode {
                Stabilization::Off => Ok(vec![IDENTITY]),
                _ => Err(error()),
            }
        };
        let mut notes = Vec::new();
        let unsupported = || Error::Unsupported("too short".into());
        let invalid = || Error::InvalidArgument("bad".into());
        assert_eq!(
            stabilize(Stabilization::Lock, &mut notes, rotations(unsupported)).unwrap(),
            (Stabilization::Off, vec![IDENTITY])
        );
        assert_eq!(notes, ["too short. The video is not stabilized"]);
        assert!(stabilize(Stabilization::Follow, &mut notes, rotations(invalid)).is_err());
        let lock = stabilize(Stabilization::Lock, &mut notes, |_| Ok(vec![IDENTITY; 2])).unwrap();
        assert_eq!(lock.0, Stabilization::Lock);
    }

    #[test]
    fn frames_without_motion_data_near_their_time_are_found() {
        let second = |s: usize| s as f64 * 1e6;
        let times: Vec<f64> = (0..10).map(second).collect();
        // Samples each 50 ms from 1 s to 3 s and from 5 s to 7.95 s.
        let samples: Vec<f64> = (20..=60).chain(100..160).map(|i| i as f64 * 5e4).collect();
        let missing = |first, count| frames_without_motion(&times, &samples, (first, count));
        assert_eq!(missing(0, 10), [0, 4, 9]);
        assert_eq!(missing(5, 4), [0; 0]);
    }

    #[test]
    fn a_file_without_imu_data_gives_no_imu_data_and_other_errors_stop() {
        let none =
            imu_or_empty(Err(Error::Unsupported("no IMU record in trailer".into()))).unwrap();
        assert!(none.is_empty());
        let io = std::io::Error::other("disk");
        assert!(imu_or_empty(Err(Error::Io(io))).is_err());
    }

    #[test]
    fn only_the_rotations_of_the_range_stay() {
        let kept = rotations_of_range((0..10).collect::<Vec<u32>>(), (3, 4));
        assert_eq!(
            (kept.as_slice(), kept.capacity()),
            ([3, 4, 5, 6].as_slice(), 4)
        );
        assert_eq!(
            rotations_of_range((0..10).collect::<Vec<u32>>(), (0, 10)),
            (0..10).collect::<Vec<_>>()
        );
    }
}
