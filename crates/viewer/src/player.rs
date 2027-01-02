//! The thread that does the work: it opens files, decodes, stitches and keeps the time. The window only asks.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use insta360_stitch::DiveCase;

use crate::input::{is_old_ffmpeg, OLD_FFMPEG};
use crate::media::{is_photo, photo, Decode, Picture, Video, LENGTH_TOLERANCE};
use crate::sound::{Clock, Sound};
use crate::Result;

/// The time without a new drag after which the sharp picture comes.
const PAUSE: Duration = Duration::from_millis(150);

/// What the window asks for.
#[derive(Debug, PartialEq)]
pub enum Want {
    Open(PathBuf, DiveCase),
    /// One picture. A `drag` first gives a fast one, and the sharp one when no new drag comes.
    Jump {
        time: f64,
        drag: bool,
    },
    /// `original`: from the recording, also when there is a small copy.
    Play {
        time: f64,
        original: bool,
    },
}

/// What the window shows. The window takes `picture`.
#[derive(Default)]
pub struct Shown {
    pub picture: Option<Picture>,
    /// A picture of this file came. Before that, the GPU still has the picture of the old file.
    pub seen: bool,
    pub media: Option<MediaInfo>,
    /// The time of the last picture.
    pub time: f64,
    pub playing: bool,
    /// Why there is no picture.
    pub error: Option<String>,
}

#[derive(Clone, Default)]
pub struct MediaInfo {
    /// The time of the last frame and the frame rate. `None`: a photo.
    pub video: Option<(f64, f64)>,
    pub has_small: bool,
    pub notes: Vec<String>,
    /// The user must tell if the camera was under water: the file does not have it.
    pub has_dive_case: bool,
}

#[derive(Default)]
struct Queue {
    want: Option<Want>,
    /// The worker makes the fast picture of a drag. A new drag then waits for it: else no picture shows while the mouse
    /// moves.
    dragging: bool,
    /// The worker must stop what it does.
    stop: bool,
    /// The decoder that runs.
    decoder: Option<Child>,
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
    shown: Mutex<Shown>,
    muted: Arc<AtomicBool>,
    /// Tells the window that there is something new.
    repaint: Box<dyn Fn() + Send + Sync>,
}

/// The side of the window.
pub struct Player(Arc<Shared>);

impl Player {
    /// `limit`: the largest width of a texture.
    pub fn start(limit: usize, repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let player = Player::without_worker(repaint);
        let worker = player.0.clone();
        std::thread::spawn(move || worker.work(limit));
        player
    }

    fn without_worker(repaint: impl Fn() + Send + Sync + 'static) -> Self {
        Player(Arc::new(Shared {
            queue: Default::default(),
            changed: Condvar::new(),
            shown: Default::default(),
            muted: Default::default(),
            repaint: Box::new(repaint),
        }))
    }

    /// For the tests of the window: a player that does nothing, with an open file.
    #[cfg(test)]
    pub fn idle(media: MediaInfo) -> Self {
        let player = Player::without_worker(|| {});
        player.shown().media = Some(media);
        player
    }

    /// What the window asked last.
    #[cfg(test)]
    pub fn asked(&self) -> Option<Want> {
        self.0.queue.lock().unwrap().want.take()
    }

    /// Asks for something new. It replaces what the window asked before. Without an open file, only `Open` has a result.
    pub fn ask(&self, want: Want) {
        let mut queue = self.0.queue.lock().unwrap();
        let mut shown = self.0.shown.lock().unwrap();
        if shown.media.is_none() && !matches!(want, Want::Open(..)) {
            return;
        }
        if !(queue.dragging && matches!(want, Want::Jump { drag: true, .. })) {
            queue.stop();
        }
        shown.playing = matches!(want, Want::Play { .. });
        match want {
            Want::Open(..) => *shown = Shown::default(),
            Want::Jump { time, .. } | Want::Play { time, .. } => shown.time = time,
        }
        queue.want = Some(want);
        self.0.changed.notify_all();
    }

    /// Without the sound, or with it (the default).
    pub fn mute(&self, muted: bool) {
        self.0.muted.store(muted, Ordering::Relaxed);
    }

    pub fn shown(&self) -> MutexGuard<'_, Shown> {
        self.0.shown.lock().unwrap()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let mut queue = self.0.queue.lock().unwrap();
        queue.stop();
        queue.closed = true;
        self.0.changed.notify_all();
    }
}

impl Queue {
    fn stop(&mut self) {
        self.stop = true;
        if let Some(decoder) = &mut self.decoder {
            decoder.kill().ok();
        }
    }
}

impl Shared {
    fn work(&self, limit: usize) {
        let mut video = None;
        while let Some(want) = self.next() {
            let result = match (want, &mut video) {
                (Want::Open(path, dive_case), video) => {
                    // The memory of the old one goes first.
                    *video = None;
                    self.open(path, dive_case, limit).and_then(|opened| {
                        // The video stays when its first picture fails: the play can be good.
                        *video = opened;
                        match video {
                            Some(video) => self.jump(video, 0.0, true),
                            None => Ok(()),
                        }
                    })
                }
                (Want::Jump { time, drag }, Some(video)) => self.jump(video, time, drag),
                (Want::Play { time, original }, Some(video)) => self.play(video, time, original),
                (_, None) => Ok(()),
            };
            let error = result.err().map(|error| error.to_string());
            self.show(|shown| {
                shown.playing = false;
                shown.error = error;
            });
        }
    }

    /// Waits for the next wish. `None`: the window is closed.
    fn next(&self) -> Option<Want> {
        let mut queue = self.queue.lock().unwrap();
        loop {
            if queue.closed {
                return None;
            }
            if let Some(want) = queue.want.take() {
                queue.stop = false;
                queue.dragging = matches!(want, Want::Jump { drag: true, .. });
                return Some(want);
            }
            queue = self.changed.wait(queue).unwrap();
        }
    }

    /// Waits for `time`. Tells if the worker can go on.
    fn wait(&self, time: Duration) -> bool {
        let queue = self.queue.lock().unwrap();
        let (queue, _) = self
            .changed
            .wait_timeout_while(queue, time, |queue| !queue.stop && queue.want.is_none())
            .unwrap();
        !queue.stop && queue.want.is_none()
    }

    /// Changes what the window shows, if the window did not ask for something else.
    fn show(&self, change: impl FnOnce(&mut Shown)) {
        let queue = self.queue.lock().unwrap();
        if !queue.stop {
            change(&mut self.shown.lock().unwrap());
            (self.repaint)();
        }
    }

    /// `time`: that of the picture. `None` keeps the time that the window asked for.
    fn show_picture(&self, picture: Picture, time: Option<f64>) {
        self.show(|shown| {
            (shown.picture, shown.seen) = (Some(picture), true);
            shown.time = time.unwrap_or(shown.time);
            // If the sharp picture then fails, its error comes after the fast picture.
            shown.error = None;
        });
    }

    /// `None`: a photo.
    fn open(&self, path: PathBuf, dive_case: DiveCase, limit: usize) -> Result<Option<Video>> {
        if is_photo(&path) {
            let (picture, has_dive_case, notes) = photo(&path, dive_case, limit)?;
            self.show(|shown| {
                shown.media = Some(MediaInfo {
                    notes,
                    has_dive_case,
                    ..Default::default()
                })
            });
            self.show_picture(picture, None);
            return Ok(None);
        }
        let video = Video::open(&path, dive_case, limit)?;
        self.show(|shown| {
            shown.media = Some(MediaInfo {
                video: Some((video.end, video.fps)),
                has_small: video.small.is_some(),
                notes: video.notes.clone(),
                has_dive_case: video.has_dive_case,
            });
        });
        Ok(Some(video))
    }

    fn jump(&self, video: &mut Video, time: f64, drag: bool) -> Result<()> {
        if drag {
            let small = video.small.is_some();
            let track = video.small.as_mut().unwrap_or(&mut video.play);
            let n = track.frame_at(time);
            let decode = match small {
                true => track.decode(n, 1)?,
                false => track.decode_key(n)?,
            };
            let n = decode.first;
            // Without the fast picture, the sharp one comes, or its error.
            if let Ok(Some(frame)) = self.one_frame(decode) {
                // The time stays that of the mouse: the picture can be a key frame before it, and the mouse can move on.
                self.show_picture(track.picture(n, frame)?, None);
            }
            if !self.wait(PAUSE) {
                return Ok(());
            }
            self.queue.lock().unwrap().dragging = false;
        }
        let track = &mut video.sharp;
        let n = track.frame_at(time);
        let decode = track.decode(n, 1)?;
        let frame = match self.one_frame(decode) {
            // On a Mac, a hardware decoder can lose its frames, and ffmpeg then ends without an error.
            Err(_) if track.hwaccel.is_some() => self.one_frame(track.decode_software(n)?)?,
            frame => frame?,
        };
        if let Some(frame) = frame {
            self.show_picture(track.picture(n, frame)?, Some(track.time_of(n)));
        }
        Ok(())
    }

    fn play(&self, video: &mut Video, time: f64, original: bool) -> Result<()> {
        let end = video.end;
        let small = video.small.as_mut().filter(|_| !original);
        let track = small.unwrap_or(&mut video.play);
        let decode = track.decode(track.frame_at(time), usize::MAX)?;
        let (first, step) = (decode.first, track.time_of(1));
        self.show(|shown| shown.error = None);
        let (mut next, mut skipped) = (first, 0);
        let clock = Clock::default();
        let sound = Sound::start(track.sound(first), clock.clone(), self.muted.clone());
        let message = self.frames(decode, |n, frame| {
            next = n + 1;
            let time = track.time_of(n);
            let due = track.time_of(n - first);
            let late = clock.now().map_or(0.0, |now| now - due);
            // The PC is too slow: the time stays correct, and the picture jumps. But a picture shows now and then, and the
            // last one always.
            if late > step && skipped < 5 && n < track.last() {
                skipped += 1;
                return Ok(true);
            }
            if late > 1.0 {
                // Also the decoder is too slow. The video then plays more slowly, and the sound has gaps.
                clock.set(due);
            }
            let picture = track.picture(n, frame)?;
            skipped = 0;
            let early = clock.now().map_or(0.0, |now| due - now);
            let go_on = self.wait(Duration::from_secs_f64(early.max(0.0)));
            // A small copy can have some frames more than the recording.
            self.show_picture(picture, Some(time.min(end)));
            if clock.now().is_none() {
                // Not 0: after damage at the start, the first picture is a later one.
                clock.set(due);
            }
            Ok(go_on)
        })?;
        if self.queue.lock().unwrap().stop {
            return Ok(());
        }
        drop(sound);
        // A small copy can also have some frames less.
        if end - track.time_of(next) > LENGTH_TOLERANCE {
            return Err(format!("The play cannot go on from here. {message}").into());
        }
        self.show(|shown| shown.playing = false);
        self.jump(video, end, false)
    }

    /// The first frame of a decoder. `None`: the window asked for something else.
    fn one_frame(&self, decode: Decode) -> Result<Option<Vec<u8>>> {
        let mut first = None;
        let message = self.frames(decode, |_, frame| {
            first = Some(frame);
            Ok(false)
        })?;
        let stopped = self.queue.lock().unwrap().stop;
        match first {
            None if !stopped => {
                Err(format!("ffmpeg gives no picture at this time of the video. {message}").into())
            }
            first => Ok(first.filter(|_| !stopped)),
        }
    }

    /// Runs the decoders. `each` gets the frames in order with their numbers, until it gives `false`, or the window asks
    /// for something else. Gives the last message of ffmpeg.
    fn frames(
        &self,
        decode: Decode,
        mut each: impl FnMut(usize, Vec<u8>) -> Result<bool>,
    ) -> Result<String> {
        let mut message = String::new();
        // A damaged file can give fewer frames than its tables say. The next file still starts at its number.
        for (mut command, mut n) in decode.commands {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut decoder = command
                .spawn()
                .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
            let mut output = decoder.stdout.take().expect("the output is a pipe");
            let messages = BufReader::new(decoder.stderr.take().expect("it is a pipe"));
            let last = std::thread::spawn(move || last_message(messages));
            {
                let mut queue = self.queue.lock().unwrap();
                queue.decoder = Some(decoder);
                if queue.stop {
                    queue.stop();
                }
            }
            let mut go_on = Ok(true);
            while let Ok(true) = go_on {
                let mut frame = vec![0; decode.frame_bytes];
                if output.read_exact(&mut frame).is_err() {
                    break;
                }
                go_on = each(n, frame);
                n += 1;
            }
            // Another program can have started the real ffmpeg. The kill does not stop it, but the closed pipe does.
            // shortcut: a stop then still waits for the next frame, use a job object or a process group if that is too slow.
            drop(output);
            let decoder = self.queue.lock().unwrap().decoder.take();
            if let Some(mut decoder) = decoder {
                decoder.kill().ok();
                decoder.wait().ok();
            }
            message = last.join().ok().flatten().unwrap_or(message);
            if !go_on? || self.queue.lock().unwrap().stop {
                break;
            }
        }
        Ok(message)
    }
}

/// The last message of ffmpeg that has a reason. For equal messages, ffmpeg writes the message one time, and then only
/// their number. When no frame comes out, the filters (`fc`) and the output (`vost`, `out`) then also write a message.
fn last_message(messages: impl BufRead) -> Option<String> {
    let lines = messages.lines().map_while(|line| line.ok());
    let after = |line: &str| {
        ["[fc#", "[vost#", "[out#"]
            .iter()
            .any(|part| line.starts_with(part))
    };
    lines
        .filter(|line| !line.trim_start().starts_with("Last message repeated"))
        .map(|line| match is_old_ffmpeg(&line) {
            true => OLD_FFMPEG.to_owned(),
            false => line,
        })
        .reduce(|last, line| match after(&line) || last == OLD_FFMPEG {
            true => last,
            false => line,
        })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;
    use std::sync::PoisonError;
    use std::time::Instant;

    use super::*;
    use crate::trailer;

    fn has_ffmpeg() -> bool {
        let has = |tool| Command::new(tool).arg("-version").output().is_ok();
        let there = has("ffmpeg") && has("ffprobe");
        if !there {
            trailer::skipped("INSTA360_EXPECT_FFMPEG", "no ffmpeg");
        }
        there
    }

    /// Makes a file of the camera at 30 fps with a key frame each 10 frames. The grey level of frame n is 4 n. The output
    /// of a recording is 512 pixels wide, its lens pictures 256, and those of a small copy (`.lrv`) 128. `start`: the time (s) of the first frame on
    /// the clock of the camera.
    fn make(output: &Path, frames: usize, start: u64, fields: &[Vec<u8>]) {
        let (size, lenses, maps): (_, _, &[&str]) = match output.extension() {
            Some(extension) if extension == "lrv" => (128, "split,hstack", &[]),
            _ => (256, "null", &["-map", "0", "-map", "0"]),
        };
        let height = if output.ends_with("VID_20260101_130000_00_001.insv") {
            size / 2
        } else {
            size
        };
        let video = output.with_extension("mp4");
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("color=size={size}x{height}:rate=30,format=yuv420p,geq=lum=16+4*N*219/255:cb=128:cr=128,scale=out_range=pc,format=yuvj420p,{lenses}"))
            .args(maps)
            .args(["-frames:v", &frames.to_string()])
            .args(["-c:v", "libx264", "-qp", "0", "-bf", "0", "-g", "10", "-color_range", "pc"])
            .arg(&video)
            .status()
            .unwrap();
        assert!(status.success());
        let mut bytes = std::fs::read(&video).unwrap();
        let imu = trailer::imu_samples(4000, 1000, [-4096, 0, 0], (start - 1) * 1_000_000);
        let offset = trailer::field_bytes(5, trailer::OFFSET.as_bytes());
        let first = trailer::field_varint(24, start * 1_000_000);
        let metadata = trailer::metadata(&[&[offset, first], fields].concat());
        bytes.extend(trailer::trailer(&[trailer::record(0x300, &imu), metadata]));
        std::fs::write(output, bytes).unwrap();
    }

    /// Makes the frames of a file from `first` on unreadable. The tables of the file stay.
    fn damage(file: &Path, first: usize) {
        let packets = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v", "-of", "csv=p=0"])
            .args(["-show_entries", "packet=pts_time,size,pos"])
            .arg(file)
            .output()
            .unwrap();
        let mut bytes = std::fs::read(file).unwrap();
        for packet in String::from_utf8(packets.stdout).unwrap().lines() {
            let values: Vec<f64> = packet.split(',').flat_map(|value| value.parse()).collect();
            let [time, size, at] = values[..] else {
                panic!("{packet}");
            };
            if (time * 30.0).round() as usize >= first {
                bytes[at as usize..][..size as usize].fill(255);
            }
        }
        std::fs::write(file, bytes).unwrap();
    }

    fn small_copy_of(input: &Path) -> PathBuf {
        input.with_file_name("LRV_20260101_120000_01_001.lrv")
    }

    /// Makes a recording of 60 frames, and its small copy if `small`.
    ///
    /// The first value stops the other tests with a player: when some hardware decoders run at the same time on a Mac,
    /// some of them lose frames.
    fn recording(name: &str, small: bool) -> Option<(MutexGuard<'static, ()>, PathBuf, PathBuf)> {
        static ONE: Mutex<()> = Mutex::new(());
        // A test that fails does not stop the others.
        let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        if !has_ffmpeg() {
            return None;
        }
        let folder = std::env::temp_dir().join(format!("i360-play-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let input = folder.join("VID_20260101_120000_00_001.insv");
        make(&input, 60, 2, &[]);
        if small {
            make(&small_copy_of(&input), 60, 2, &[]);
        }
        Some((one, folder, input))
    }

    /// Takes the picture: its width, the frame that it shows, and the time of the window.
    fn take(shown: &mut Shown) -> Option<(usize, usize, f64)> {
        let picture = shown.picture.take()?;
        let middle = picture.width * picture.height / 2 + picture.width / 2;
        // The level of the grey can be 1 different after the stitch.
        let frame = (usize::from(picture.data[middle]) + 2) / 4;
        if let Some(live) = &picture.live {
            // The positions are those of the frame in the picture. ffmpeg can repeat a frame before damage.
            assert!((live.n + 60 - frame) % 60 <= 1, "{} {frame}", live.n);
        }
        Some((picture.width, frame, shown.time))
    }

    /// What the window shows at the moment of a new picture.
    struct Seen {
        picture: (usize, usize, f64),
        playing: bool,
        error: Option<String>,
        at: Instant,
    }

    struct Pictures(std::sync::mpsc::Receiver<Seen>);

    impl Pictures {
        fn next(&self) -> Seen {
            let next = self.0.recv_timeout(Duration::from_secs(60));
            next.expect("no picture")
        }
    }

    /// A player, and all its pictures. It loses no picture: thus a slow test sees the same as a fast one.
    fn recorded() -> (Player, Pictures) {
        let (send, pictures) = std::sync::mpsc::channel();
        let shared = Arc::new(std::sync::OnceLock::<Arc<Shared>>::new());
        let of_player = shared.clone();
        let player = Player::start(8192, move || {
            let Some(shared) = shared.get() else { return };
            let mut shown = shared.shown.lock().unwrap();
            if let Some(picture) = take(&mut shown) {
                let seen = Seen {
                    picture,
                    playing: shown.playing,
                    error: shown.error.clone(),
                    at: Instant::now(),
                };
                send.send(seen).ok();
            }
        });
        of_player.set(player.0.clone()).ok();
        (player, Pictures(pictures))
    }

    /// Waits for the next picture (see `take`).
    fn picture(player: &Player) -> (usize, usize, f64) {
        let start = Instant::now();
        loop {
            {
                let mut shown = player.shown();
                assert_eq!(shown.error, None);
                if let Some(picture) = take(&mut shown) {
                    return picture;
                }
            }
            assert!(start.elapsed().as_secs() < 60, "no picture");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Opens a file and waits until its length is known.
    fn open(player: &Player, input: PathBuf) {
        player.ask(Want::Open(input, DiveCase::default()));
        // Too early: the player does not take it, and the file still opens.
        player.ask(Want::Play {
            time: 1.0,
            original: false,
        });
        let start = Instant::now();
        while player.shown().media.is_none() {
            assert!(start.elapsed().as_secs() < 60, "the file does not open");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn error_of(player: &Player) -> String {
        let start = Instant::now();
        loop {
            if let Some(error) = player.shown().error.clone() {
                return error;
            }
            assert!(start.elapsed().as_secs() < 60, "no error");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_drag_gives_the_small_copy_and_then_the_sharp_picture_of_the_same_frame() {
        let Some((_one, folder, input)) = recording("small", true) else {
            return;
        };
        let player = Player::start(8192, || {});
        open(&player, input);
        assert_eq!(picture(&player), (128, 0, 0.0));
        assert_eq!(picture(&player), (512, 0, 0.0));
        let media = player.shown().media.clone().unwrap();
        assert_eq!(
            (media.video, media.has_small),
            (Some((59.0 / 30.0, 30.0)), true)
        );
        player.ask(Want::Jump {
            time: 1.24,
            drag: true,
        });
        // The time of the mouse stays, then the time is that of the frame.
        assert_eq!(picture(&player), (128, 37, 1.24));
        assert_eq!(picture(&player), (512, 37, 37.0 / 30.0));
        // Without a drag: only the sharp picture.
        player.ask(Want::Jump {
            time: 0.5,
            drag: false,
        });
        assert_eq!(picture(&player), (512, 15, 0.5));
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn a_drag_without_a_small_copy_gives_the_key_frame_before_and_then_the_frame() {
        let Some((_one, folder, input)) = recording("key", false) else {
            return;
        };
        let player = Player::start(8192, || {});
        open(&player, input);
        assert_eq!(picture(&player).1, 0);
        assert_eq!(picture(&player).1, 0);
        for (frame, key) in [(37, 30), (40, 40), (59, 50)] {
            let time = frame as f64 / 30.0;
            player.ask(Want::Jump { time, drag: true });
            assert_eq!(picture(&player), (256, key, time));
            assert_eq!(picture(&player), (512, frame, time));
        }
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn only_the_newest_position_counts() {
        let Some((_one, folder, input)) = recording("newest", true) else {
            return;
        };
        let player = Player::start(8192, || {});
        open(&player, input);
        for frame in 0..60 {
            let time = f64::from(frame) / 30.0;
            player.ask(Want::Jump { time, drag: true });
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut pictures: Vec<(usize, usize, f64)> = Vec::new();
        while pictures.last().is_none_or(|&(width, ..)| width != 512) {
            pictures.push(picture(&player));
        }
        // The last one is sharp. Most of the others did not come at all.
        assert_eq!(pictures.last(), Some(&(512, 59, 59.0 / 30.0)));
        assert!(pictures.len() < 30, "{pictures:?}");
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn the_play_keeps_the_time_of_the_video_and_stops_at_its_end() {
        let Some((_one, folder, input)) = recording("play", true) else {
            return;
        };
        let (player, pictures) = recorded();
        open(&player, input);
        assert_eq!(pictures.next().picture, (128, 0, 0.0));
        assert_eq!(pictures.next().picture, (512, 0, 0.0));
        for (original, width) in [(false, 128), (true, 256)] {
            player.ask(Want::Play {
                time: 1.0,
                original,
            });
            let first = pictures.next();
            assert_eq!((first.picture, first.playing), ((width, 30, 1.0), true));
            let mut last = pictures.next();
            while last.picture.1 < 59 {
                let next = pictures.next();
                let (old, new) = (last.picture, next.picture);
                assert!(new.0 == width && new.1 > old.1, "{old:?} {new:?}");
                assert_eq!(new.2, new.1 as f64 / 30.0);
                last = next;
            }
            assert!(last.playing);
            let seconds = (last.at - first.at).as_secs_f64();
            assert!(seconds > 0.9, "{seconds}");
            // Then the sharp picture of the last frame. The play is over before it: Space starts it again.
            let sharp = pictures.next();
            let want = ((512, 59, 59.0 / 30.0), false);
            assert_eq!((sharp.picture, sharp.playing), want);
        }
        // A stop during the play.
        player.ask(Want::Play {
            time: 0.0,
            original: false,
        });
        pictures.next();
        player.ask(Want::Jump {
            time: 0.5,
            drag: false,
        });
        assert!(!player.shown().playing);
        let mut last = pictures.next();
        while last.picture.0 == 128 {
            last = pictures.next();
        }
        assert_eq!(last.picture, (512, 15, 0.5));
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn the_files_before_one_that_cannot_be_joined_open() {
        let Some((_one, folder, input)) = recording("join", false) else {
            return;
        };
        let file = |n: usize| folder.join(format!("VID_20260101_120000_00_00{n}.insv"));
        // `bad`: the number of the first file that is not in the video.
        let check = |bad: usize, reason: &str| {
            let player = Player::start(8192, || {});
            open(&player, input.clone());
            let media = player.shown().media.clone().unwrap();
            let end = (60 * (bad - 1) - 1) as f64 / 30.0;
            assert_eq!(media.video, Some((end, 30.0)), "{:?}", media.notes);
            let note = media.notes.last().unwrap();
            let name = format!("before VID_20260101_120000_00_00{bad}.insv: ");
            assert!(note.contains(&name) && note.contains(reason), "{note}");
            assert_eq!(picture(&player).1, 0);
        };
        make(&file(2), 60, 4, &[]);
        std::fs::write(file(3), "not complete").unwrap();
        make(&file(4), 60, 8, &[]);
        check(3, "Invalid data");
        std::fs::write(file(2), "not complete").unwrap();
        check(2, "Invalid data");
        std::fs::remove_file(file(3)).unwrap();
        let time_shift = [trailer::field_bytes(26, &trailer::field_varint(1, 9))];
        make(&input, 60, 2, &time_shift);
        make(&file(2), 60, 4, &time_shift);
        check(2, "a TimeShift");
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn a_play_that_starts_in_damage_goes_on_at_once_with_the_next_file() {
        let Some((_one, folder, input)) = recording("damaged-start", false) else {
            return;
        };
        make(&folder.join("VID_20260101_120000_00_002.insv"), 60, 4, &[]);
        damage(&input, 10);
        let (player, pictures) = recorded();
        open(&player, input);
        assert_eq!(
            (pictures.next().picture.1, pictures.next().picture.1),
            (0, 0)
        );
        player.ask(Want::Play {
            time: 0.4,
            original: true,
        });
        let (first, second) = (pictures.next(), pictures.next());
        assert_eq!(first.picture, (256, 0, 2.0));
        // The damage is 1.6 s long.
        let seconds = (second.at - first.at).as_secs_f64();
        assert!(seconds < 1.2, "{seconds}");
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn an_error_goes_away_with_a_good_picture_and_only_then() {
        let Some((_one, folder, input)) = recording("old-error", true) else {
            return;
        };
        damage(&input, 30);
        let (player, pictures) = recorded();
        open(&player, input);
        assert_eq!(
            (pictures.next().picture.0, pictures.next().picture.0),
            (128, 512)
        );
        let jump = |time: f64, drag: bool| player.ask(Want::Jump { time, drag });
        jump(1.5, false);
        error_of(&player);
        jump(0.5, true);
        let fast = pictures.next();
        assert_eq!((fast.picture, fast.error), ((128, 15, 0.5), None));
        assert_eq!(pictures.next().picture, (512, 15, 0.5));
        // The fast picture is good, and the sharp one is not: the error stays.
        jump(1.5, true);
        assert_eq!(pictures.next().picture, (128, 45, 1.5));
        error_of(&player);
        std::thread::sleep(2 * PAUSE);
        assert!(player.shown().error.is_some());
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn after_a_damaged_end_the_next_file_plays_at_its_time() {
        let Some((_one, folder, input)) = recording("damaged-part", false) else {
            return;
        };
        make(&folder.join("VID_20260101_120000_00_002.insv"), 60, 4, &[]);
        damage(&input, 40);
        let player = Player::start(8192, || {});
        open(&player, input);
        assert_eq!((picture(&player).1, picture(&player).1), (0, 0));
        player.ask(Want::Play {
            time: 1.0,
            original: true,
        });
        let mut last = picture(&player);
        while last.2 < 119.0 / 30.0 {
            let n = (last.2 * 30.0).round() as usize;
            // ffmpeg can repeat the last good frame one time.
            assert!(last.1 == n % 60 || (39, 40) == (last.1, n), "{last:?}");
            last = picture(&player);
        }
        assert_eq!(last.1, 59);
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn a_play_that_stops_at_damage_gives_the_message_of_ffmpeg() {
        let Some((_one, folder, input)) = recording("damaged", false) else {
            return;
        };
        // More than half a second, then only the last frames.
        for first in [30, 52] {
            damage(&input, first);
            let player = Player::start(8192, || {});
            open(&player, input.clone());
            assert_eq!((picture(&player).1, picture(&player).1), (0, 0));
            player.ask(Want::Play {
                time: 0.8,
                original: true,
            });
            let error = error_of(&player);
            assert!(error.contains("Invalid data"), "{error}");
            // ffmpeg can repeat the last good frame one time.
            assert!(player.shown().time <= first as f64 / 30.0);
            make(&input, 60, 2, &[]);
        }
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn the_small_copy_plays_when_the_recording_cannot_be_decoded() {
        let Some((_one, folder, input)) = recording("only-small", true) else {
            return;
        };
        damage(&input, 0);
        let (player, pictures) = recorded();
        open(&player, input);
        assert_eq!(pictures.next().picture, (128, 0, 0.0));
        error_of(&player);
        player.ask(Want::Play {
            time: 1.0,
            original: false,
        });
        let first = pictures.next();
        assert_eq!((first.picture, first.error), ((128, 30, 1.0), None));
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn the_play_of_a_shorter_or_longer_small_copy_ends_with_the_sharp_last_frame() {
        let Some((_one, folder, input)) = recording("other-length", false) else {
            return;
        };
        for frames in [55, 65] {
            make(&small_copy_of(&input), frames, 2, &[]);
            let (player, pictures) = recorded();
            open(&player, input.clone());
            assert_eq!(
                (pictures.next().picture.0, pictures.next().picture.0),
                (128, 512)
            );
            player.ask(Want::Play {
                time: 1.5,
                original: false,
            });
            let end = 59.0 / 30.0;
            let mut last = pictures.next();
            while last.picture.0 == 128 {
                assert!(last.picture.2 <= end, "{:?}", last.picture);
                last = pictures.next();
            }
            assert_eq!((last.picture, last.playing), ((512, 59, end), false));
        }
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn the_player_gives_the_limit_of_the_window_to_the_video() {
        let Some((_one, folder, input)) = recording("limit", false) else {
            return;
        };
        let player = Player::start(256, || {});
        open(&player, input);
        assert_eq!(picture(&player), (128, 0, 0.0));
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn a_damaged_photo_has_a_note() {
        let folder = std::env::temp_dir().join(format!("i360-damaged-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let photo = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let tail = &photo[photo.len() - insta360_stitch::TAIL_LENGTH..];
        let trailer = insta360_stitch::trailer_length(tail, photo.len() as u64).unwrap() as usize;
        let (jpeg, trailer) = photo.split_at(photo.len() - trailer);
        for (name, jpeg, notes) in [
            ("good.insp", jpeg, 0),
            ("cut.insp", &jpeg[..jpeg.len() - 100], 1),
        ] {
            let path = folder.join(name);
            std::fs::write(&path, [jpeg, trailer].concat()).unwrap();
            let player = Player::start(8192, || {});
            open(&player, path);
            let media = player.shown().media.clone().unwrap();
            assert_eq!(media.notes.len(), notes, "{name}: {:?}", media.notes);
            assert!(media.notes.iter().all(|note| note.contains("damaged")));
        }
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn a_photo_in_a_dive_case_uses_the_lens_model_of_the_option() {
        let path = std::env::temp_dir().join(format!("i360-dive-{}.insp", std::process::id()));
        let photo = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let tail = &photo[photo.len() - insta360_stitch::TAIL_LENGTH..];
        let length = insta360_stitch::trailer_length(tail, photo.len() as u64).unwrap() as usize;
        let jpeg = &photo[..photo.len() - length];
        let pictures = [(3, 0), (3, 1), (0, 0), (0, 1)].map(|(state, place)| {
            let place = [DiveCase::Underwater, DiveCase::AboveWater][place];
            std::fs::write(&path, [jpeg, &x4_trailer(state)].concat()).unwrap();
            let player = Player::start(8192, || {});
            player.ask(Want::Open(path.clone(), place));
            let start = Instant::now();
            loop {
                let mut shown = player.shown();
                assert_eq!(shown.error, None);
                if let Some(picture) = shown.picture.take() {
                    assert_eq!(shown.media.as_ref().unwrap().has_dive_case, state == 3);
                    return picture.data;
                }
                drop(shown);
                assert!(start.elapsed().as_secs() < 60, "no picture");
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        assert!(pictures[0] != pictures[1]);
        assert!(pictures[2] == pictures[3]);
        std::fs::remove_file(path).ok();
    }

    /// The trailer of an X4 file with the offset state `accessory`.
    fn x4_trailer(accessory: u64) -> Vec<u8> {
        use crate::trailer::*;
        let fields = [
            field_bytes(2, b"Insta360 X4"),
            field_bytes(5, OFFSET.replace("_1137", "_1095").as_bytes()),
            field_bytes(111, OFFSET_V6.replace("_113_", "_71_").as_bytes()),
            field_varint(68, accessory),
        ];
        let imu = imu_samples(2, 1000, [0, 0, -1024], 1_000_000);
        trailer(&[record(0x300, &imu), metadata(&fields)])
    }

    #[test]
    fn a_small_copy_of_another_length_is_not_used() {
        let Some((_one, folder, input)) = recording("wrong-small", false) else {
            return;
        };
        make(&small_copy_of(&input), 90, 2, &[]);
        let player = Player::start(8192, || {});
        open(&player, input);
        assert!(!player.shown().media.clone().unwrap().has_small);
        drop(player);
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn a_jump_without_a_picture_from_the_hardware_decoder_uses_the_software_decoder() {
        let Some((_one, folder, input)) = recording("software", false) else {
            return;
        };
        let player = Player::start(8192, || {});
        let mut video = Video::open(&input, DiveCase::default(), 8192).unwrap();
        // ffmpeg stops without a picture.
        video.sharp.hwaccel = Some("not-there");
        player.0.jump(&mut video, 0.5, false).unwrap();
        assert_eq!(picture(&player), (512, 15, 0.5));
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn the_message_of_ffmpeg_is_the_reason() {
        let last = |text: &str| last_message(text.as_bytes());
        let text = "a\nthe reason\n    Last message repeated 9 times\n";
        assert_eq!(last(text).as_deref(), Some("the reason"));
        assert_eq!(last(""), None);
        // Without a frame, ffmpeg then writes that the filters and the output have nothing.
        let output = "[out#0/rawvideo @ 1] Nothing was written";
        let more = format!("{text}[vost#0:0/rawvideo @ 1] a\n[fc#0 @ 1] a\n{output}\n");
        assert_eq!(last(&more).as_deref(), Some("the reason"));
        assert_eq!(last(output).as_deref(), Some(output));
        // The last line of an old ffmpeg does not give the option.
        let old = "Unrecognized option 'fps_mode'.\nError splitting the argument list: Option not found\n";
        assert!(
            last(old).unwrap().contains("5.1 or later"),
            "{:?}",
            last(old)
        );
    }

    /// Some packages of ffmpeg for Windows have a small program that starts the real ffmpeg. A kill stops only that one.
    #[test]
    fn a_stop_does_not_wait_for_an_ffmpeg_that_another_program_started() {
        if !has_ffmpeg() {
            return;
        }
        let mut command = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        match cfg!(windows) {
            true => command.arg("/c"),
            // `true`: else some shells become the ffmpeg.
            false => command.args(["-c", "\"$@\"; true", "sh"]),
        };
        command
            .args(["ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i"])
            .args(["color=size=256x256", "-f", "rawvideo", "pipe:1"]);
        let decode = Decode {
            commands: vec![(command, 0)],
            first: 0,
            frame_bytes: 256 * 256 * 3 / 2,
        };
        let player = Player::start(8192, || {});
        let shared = player.0.clone();
        let (send, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || send.send(shared.frames(decode, |_, _| Ok(false)).is_ok()));
        assert_eq!(done.recv_timeout(Duration::from_secs(20)), Ok(true));
    }

    #[test]
    fn a_file_that_cannot_open_gives_the_reason_and_the_next_file_opens() {
        let player = Player::start(8192, || {});
        for name in ["not-there.insv", "not-there.insp"] {
            player.ask(Want::Open(name.into(), DiveCase::default()));
            let error = error_of(&player);
            assert!(error.contains("cannot open not-there"), "{error}");
            // Nothing is open: these do nothing.
            player.ask(Want::Play {
                time: 0.0,
                original: false,
            });
        }
    }

    #[test]
    fn the_key_frames_of_the_next_part_come_after_the_first_part() {
        let Some((_one, folder, input)) = recording("keys", false) else {
            return;
        };
        let part = || crate::input::Part {
            input: input.clone(),
            probe: crate::input::probe("ffprobe", &input, None).unwrap(),
            frames: 60,
        };
        let keys = crate::media::keys_of(&[part(), part()], 30.0).unwrap();
        assert_eq!(keys, (0..120).step_by(10).collect::<Vec<_>>());
        std::fs::remove_dir_all(folder).ok();
    }

    #[test]
    fn the_live_positions_are_those_of_the_pictures_from_the_decoder() {
        let Some((_one, folder, input)) = recording("live", true) else {
            return;
        };
        let near = |live: &crate::media::Live, small: bool, file: &Path| {
            let paths = [file.to_path_buf()];
            let (parts, recording) =
                crate::input::open_recording("ffprobe", &paths, None, &Default::default()).unwrap();
            let lens = parts[0].probe.lens_size;
            let (stitcher, rotations) = (&recording.stitcher, recording.rotations);
            let view = insta360_stitch::LiveView::video(stitcher, rotations, lens, small).unwrap();
            let directions = [0.3, 0.2, 1.0, 0.1, -0.3, -1.0];
            let want = view.points(7, &directions).unwrap();
            let got = live.points(&directions).unwrap();
            assert!(
                got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 1e-6),
                "{got:?} {want:?}"
            );
        };
        let mut video = Video::open(&input, DiveCase::default(), 8192).unwrap();
        let live =
            |track: &mut crate::media::Track| track.picture(7, Vec::new()).unwrap().live.unwrap();
        near(&live(&mut video.play), false, &input);
        near(
            &live(video.small.as_mut().unwrap()),
            true,
            &small_copy_of(&input),
        );
        // A Bullet Time clip: the decoder puts the lower half of the lens at the lower end of a square.
        let clip = folder.join("VID_20260101_130000_00_001.insv");
        let crop = [(1, 5376), (2, 5376), (3, 5312), (4, 2656), (6, 1328)];
        let crop = crop
            .map(|(field, value)| trailer::field_varint(field, value))
            .concat();
        make(&clip, 30, 2, &[trailer::field_bytes(27, &crop)]);
        let live = live(&mut Video::open(&clip, DiveCase::default(), 8192).unwrap().play);
        // A little below and above the horizon.
        let points = live.points(&[0.0, -0.1, 1.0, 0.0, 0.1, 1.0]).unwrap();
        // Lens 1 sees them.
        assert!(
            (0.5..0.6).contains(&points[3]) && (0.4..0.5).contains(&points[8]),
            "{points:?}"
        );
        std::fs::remove_dir_all(folder).ok();
    }
}
