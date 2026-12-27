//! The sound of a play: ffmpeg decodes it, the sound device plays it, and the pictures follow the device.

use std::io::Read;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::input::{audio_channels, audio_decoder_command};

/// The largest difference (s) between the sound and the clock that moves the clock. With more, the sound moves.
const DRIFT: f64 = 0.25;
/// The number of stereo samples in one chunk, and the number of chunks that wait: more than 1 s.
const CHUNK: usize = 4096;
const CHUNKS: usize = 16;

/// The time (s) of the play: 0 is its first picture. It goes on by itself, and the sound device corrects it.
#[derive(Clone, Default)]
pub struct Clock(Arc<Mutex<Option<(Instant, f64)>>>);

impl Clock {
    /// `None`: the first picture did not show yet.
    pub fn now(&self) -> Option<f64> {
        let (at, time) = (*self.0.lock().unwrap())?;
        Some(time + at.elapsed().as_secs_f64())
    }

    pub fn set(&self, time: f64) {
        *self.0.lock().unwrap() = Some((Instant::now(), time));
    }
}

/// The audio of one file of a recording.
pub struct SoundPart {
    pub input: PathBuf,
    /// The ffmpeg input options that go to the start.
    pub range: Vec<String>,
    pub seconds: f64,
}

/// The sound stops when this is dropped.
pub struct Sound(#[allow(dead_code)] cpal::Stream);

impl Sound {
    /// `None`: there is no usable sound device. The play then has no sound.
    pub fn start(parts: Vec<SoundPart>, clock: Clock, muted: Arc<AtomicBool>) -> Option<Sound> {
        let device = cpal::default_host().default_output_device()?;
        let config = device.default_output_config().ok()?;
        // cpal takes f32 first: a device with a different format does not have f32.
        // shortcut: such a device has no sound, convert the samples when a user has one.
        if config.sample_format() != cpal::SampleFormat::F32 {
            return None;
        }
        let (rate, channels) = (config.sample_rate(), usize::from(config.channels()));
        let (send, chunks) = sync_channel(CHUNKS);
        let mut feed = Feed::new(chunks, rate, clock, muted);
        let fill = move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
            let time = info.timestamp();
            let latency = time.playback.saturating_duration_since(time.callback);
            feed.fill(out, channels, latency.as_secs_f64());
        };
        // After an error, for example a device that is gone, the clock goes on by itself.
        let stream = device.build_output_stream(config.into(), fill, |_| {}, None);
        let stream = stream.ok()?;
        stream.play().ok()?;
        std::thread::spawn(move || decode(parts, rate, send));
        Some(Sound(stream))
    }
}

/// Gives the samples to the device.
struct Feed {
    chunks: Receiver<Vec<f32>>,
    chunk: Vec<f32>,
    at: usize,
    /// The stereo samples that are played or dropped.
    done: u64,
    rate: f64,
    clock: Clock,
    muted: Arc<AtomicBool>,
}

impl Feed {
    fn new(chunks: Receiver<Vec<f32>>, rate: u32, clock: Clock, muted: Arc<AtomicBool>) -> Self {
        Feed {
            chunks,
            chunk: Vec::new(),
            at: 0,
            done: 0,
            rate: rate.into(),
            clock,
            muted,
        }
    }

    /// `latency`: the time (s) until the first sample of `out` is heard.
    fn fill(&mut self, out: &mut [f32], channels: usize, latency: f64) {
        out.fill(0.0);
        let Some(now) = self.clock.now() else {
            return;
        };
        if let Some(time) = self.fill_at(now, out, channels, latency) {
            self.clock.set(time);
        }
    }

    /// `now`: the time of the clock. Gives the time that the clock gets, if there is sound.
    fn fill_at(&mut self, now: f64, out: &mut [f32], channels: usize, latency: f64) -> Option<f64> {
        let ahead = |done: u64| done as f64 / self.rate - (now + latency);
        // The picture is late: the sound waits for it.
        if ahead(self.done) > DRIFT {
            return None;
        }
        if ahead(self.done) < -DRIFT {
            let late = (-ahead(self.done) * self.rate) as u64;
            let dropped = (0..late).take_while(|_| self.next().is_some()).count();
            if (dropped as u64) < late {
                return None;
            }
        }
        let time = self.done as f64 / self.rate - latency;
        let mut heard = None;
        for out in out.chunks_exact_mut(channels) {
            let Some([left, right]) = self.next() else {
                break;
            };
            heard = Some(time);
            match out {
                _ if self.muted.load(Ordering::Relaxed) => {}
                [one] => *one = (left + right) / 2.0,
                [first, second, ..] => (*first, *second) = (left, right),
                [] => {}
            }
        }
        heard
    }

    /// The next stereo sample. `None`: the decoder is late, or this is the end.
    fn next(&mut self) -> Option<[f32; 2]> {
        if self.at == self.chunk.len() {
            self.chunk = self.chunks.try_recv().ok()?;
            self.at = 0;
        }
        let sample = [self.chunk[self.at], self.chunk[self.at + 1]];
        self.at += 2;
        self.done += 1;
        Some(sample)
    }
}

/// Decodes the parts, one after the other. Each one gets exactly its length. It ends when the receiver is gone.
fn decode(parts: Vec<SoundPart>, rate: u32, send: SyncSender<Vec<f32>>) {
    for part in parts {
        // No audio, or a file that ffprobe cannot read: the play goes on without sound.
        let Ok(Some(channels)) = audio_channels("ffprobe", &part.input) else {
            return;
        };
        let rate = rate as usize;
        let mut command = audio_decoder_command("ffmpeg", &part.input, &part.range, channels, rate);
        let Ok(mut decoder) = command.stderr(Stdio::null()).spawn() else {
            return;
        };
        let mut output = decoder.stdout.take().expect("the output is a pipe");
        let mut left = (part.seconds * rate as f64).round() as usize;
        while left > 0 {
            // 8 bytes: two f32. After the end of the audio, the zeros stay.
            let mut bytes = vec![0; 8 * left.min(CHUNK)];
            let mut at = 0;
            while let Ok(n @ 1..) = output.read(&mut bytes[at..]) {
                at += n;
            }
            let samples = bytes.as_chunks().0.iter().map(|&b| f32::from_le_bytes(b));
            if send.send(samples.collect()).is_err() {
                break;
            }
            left -= bytes.len() / 8;
        }
        decoder.kill().ok();
        decoder.wait().ok();
        if left > 0 {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000;

    /// 3 s of sound: sample n has the value n on the left side, and -n on the right side.
    fn feed(clock: &Clock) -> Feed {
        let (send, chunks) = sync_channel(100);
        for chunk in 0..30 {
            let samples = (100 * chunk..100 * (chunk + 1)).flat_map(|n| [n as f32, -n as f32]);
            send.send(samples.collect()).unwrap();
        }
        Feed::new(chunks, RATE, clock.clone(), Default::default())
    }

    #[test]
    fn the_sound_starts_with_the_first_picture_and_moves_the_clock() {
        let clock = Clock::default();
        let mut feed = feed(&clock);
        let mut out = [9.0; 200];
        feed.fill(&mut out, 2, 0.0);
        assert_eq!((out, clock.now()), ([0.0; 200], None));
        // The clock of the play is not at the start of the sound: the sound moves it there.
        clock.set(-0.2);
        feed.fill(&mut out, 2, 0.0);
        assert!(clock.now().unwrap() >= 0.0);
        assert_ne!(out, [0.0; 200]);
        // The other checks give the time to the sound: thus a slow computer does not change them.
        let mut feed = self::feed(&clock);
        assert_eq!(feed.fill_at(0.0, &mut out, 2, 0.0), Some(0.0));
        assert_eq!(out[..4], [0.0, 0.0, 1.0, -1.0]);
        // These samples are heard 0.04 s later: the picture waits for them.
        let time = feed.fill_at(0.2, &mut out, 2, 0.04);
        assert_eq!(time, Some(0.1 - 0.04));
        assert_eq!(out[..4], [100.0, -100.0, 101.0, -101.0]);
    }

    #[test]
    fn the_sound_waits_for_a_slow_picture_and_drops_what_is_too_late() {
        let mut feed = feed(&Clock::default());
        let mut out = [0.0; 1000];
        assert_eq!(feed.fill_at(0.0, &mut out, 2, 0.0), Some(0.0));
        let mut out = [0.0; 1000];
        assert_eq!(feed.fill_at(0.0, &mut out, 2, 0.0), None);
        assert_eq!(out, [0.0; 1000]);
        assert_eq!(feed.fill_at(0.5, &mut out[..2], 2, 0.0), Some(0.5));
        assert_eq!(out[0], 500.0);
        let time = feed.fill_at(2.0, &mut out[..2], 2, 0.0).unwrap();
        assert!((time - 2.0).abs() < 0.002, "{time}");
        assert!((out[0] - 2000.0).abs() < 2.0, "{}", out[0]);
        // The first picture can be later than the start of the play: the sound also starts there.
        let mut feed = self::feed(&Clock::default());
        assert_eq!(feed.fill_at(1.0, &mut out[..2], 2, 0.0), Some(1.0));
        assert_eq!(out[0], 1000.0);
    }

    #[test]
    fn the_clock_goes_on_after_the_end_of_the_sound_and_when_the_decoder_is_late() {
        let clock = Clock::default();
        let (send, chunks) = sync_channel(1);
        let mut feed = Feed::new(chunks, RATE, clock.clone(), Default::default());
        let mut out = [0.0; 20];
        // `None`: nothing moves the clock.
        assert_eq!(feed.fill_at(1.0, &mut out, 2, 0.0), None);
        // Not sufficient to come to 1 s.
        send.send(vec![1.0; 200]).unwrap();
        assert_eq!(feed.fill_at(1.0, &mut out, 2, 0.0), None);
        assert_eq!(out, [0.0; 20]);
        drop(send);
        assert_eq!(feed.fill_at(1.0, &mut out, 2, 0.0), None);
        clock.set(1.0);
        feed.fill(&mut out, 2, 0.0);
        assert!(clock.now().unwrap() >= 1.0);
    }

    #[test]
    fn mute_and_the_number_of_channels() {
        let clock = Clock::default();
        let mut feed = feed(&clock);
        let mut out = [9.0; 4];
        clock.set(0.0);
        feed.fill(&mut out, 4, 0.0);
        feed.fill(&mut out, 4, 0.0);
        assert_eq!(out, [1.0, -1.0, 0.0, 0.0]);
        // One loudspeaker gets the mean of the two sides.
        feed.fill(&mut out, 1, 0.0);
        assert_eq!(out, [0.0; 4]);
        // The time goes on without sound.
        feed.muted.store(true, Ordering::Relaxed);
        feed.fill(&mut out, 2, 0.0);
        assert_eq!(out, [0.0; 4]);
        feed.muted.store(false, Ordering::Relaxed);
        feed.fill(&mut out, 2, 0.0);
        assert_eq!(out, [8.0, -8.0, 9.0, -9.0]);
    }

    #[test]
    fn each_part_gives_exactly_its_length() {
        let run = |args: &[&str], file: &PathBuf| {
            let mut command = std::process::Command::new("ffmpeg");
            command.args(["-v", "error", "-y"]).args(args).arg(file);
            command.status().is_ok_and(|status| status.success())
        };
        if !["ffmpeg", "ffprobe"]
            .map(|tool| std::process::Command::new(tool).arg("-version").output())
            .iter()
            .all(|output| output.is_ok())
        {
            crate::trailer::skipped("INSTA360_EXPECT_FFMPEG", "no ffmpeg");
            return;
        }
        let folder = std::env::temp_dir().join(format!("i360-sound-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (tone, silent) = (folder.join("tone.wav"), folder.join("no-audio.mp4"));
        // 1 s with a level of 0.5 from 0.6 s on.
        let level = "aevalsrc='if(gte(t,0.6),0.5,0)|0':sample_rate=48000:duration=1";
        assert!(run(&["-f", "lavfi", "-i", level], &tone));
        let video = "color=size=64x64:duration=0.1";
        assert!(run(&["-f", "lavfi", "-i", video], &silent));
        let part = |input: &PathBuf, start: f64, seconds: f64| SoundPart {
            input: input.clone(),
            range: vec!["-ss".into(), start.to_string()],
            seconds,
        };
        let samples = |parts| {
            let (send, chunks) = sync_channel(1000);
            decode(parts, 44100, send);
            chunks.iter().flatten().collect::<Vec<f32>>()
        };
        // The first part is longer than its file, and the second one is shorter.
        let out = samples(vec![part(&tone, 0.5, 1.0), part(&tone, 0.0, 0.7)]);
        assert_eq!(out.len(), 2 * (44100 + 30870));
        let loud = |second: f64| out[2 * (second * 44100.0) as usize];
        for (second, want) in [
            (0.05, 0.0),
            (0.15, 0.5),
            (0.45, 0.5),
            (0.55, 0.0),
            (1.55, 0.0),
            (1.65, 0.5),
        ] {
            assert!((loud(second) - want).abs() < 0.01, "{second}");
        }
        assert!(samples(vec![part(&silent, 0.0, 1.0)]).is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
