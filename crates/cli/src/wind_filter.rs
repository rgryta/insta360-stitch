//! The wind filter of `video --wind-filter`: the public DeepFilterNet3 model filters the audio of the clip.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter};
use std::path::Path;
use std::process::{Command, Stdio};

use insta360_stitch::wind_filter::filter_audio;
pub use insta360_stitch::wind_filter::{CHANNELS, SAMPLE_RATE};

use crate::{ffmpeg_file, Result};

/// Filters the first audio stream of `source` (with the ffmpeg input options `range`) and writes it to `out` as raw
/// f32le stereo at 48 kHz. Returns false and writes no samples if the file `input` has no audio. `source` is `input`, or
/// the list of the parts of the recording.
pub fn filter(
    ffmpeg: &str,
    ffprobe: &str,
    input: &Path,
    source: &Path,
    range: &[String],
    out: &Path,
) -> Result<bool> {
    let Some(channels) = audio_channels(ffprobe, input)? else {
        return Ok(false);
    };
    let started = std::time::Instant::now();
    let mut decoder = decoder_command(ffmpeg, source, range, channels)
        .spawn()
        .map_err(|e| format!("cannot start {ffmpeg}: {e}"))?;
    let messages = BufReader::new(decoder.stderr.take().ok_or("no ffmpeg messages")?);
    // ffmpeg ends the audio at a part of the file that it cannot read, and gives no error: only its messages tell.
    // (With -xerror, ffmpeg 6.1 also ends the audio at a damaged packet, and gives no error.)
    let unreadable = std::thread::spawn(move || {
        let mut unreadable = false;
        for line in messages.split(b'\n').map_while(|line| line.ok()) {
            let line = String::from_utf8_lossy(&line);
            eprintln!("{}", line.trim_end());
            unreadable |= line.contains(": partial file") || line.contains("Error during demuxing");
        }
        unreadable
    });
    let samples = match decoder
        .stdout
        .take()
        .ok_or("no ffmpeg output".into())
        .and_then(|audio| Ok(filter_audio(audio, BufWriter::new(File::create(out)?))?))
    {
        Ok(samples) => samples,
        Err(error) => {
            decoder.kill().ok();
            decoder.wait().ok();
            return Err(error);
        }
    };
    let status = decoder.wait()?;
    if !status.success() {
        return Err(format!("the ffmpeg audio decoder exited with {status}").into());
    }
    if unreadable.join().unwrap_or(false) {
        return Err("ffmpeg cannot read a part of the audio of the recording".into());
    }
    if samples > 0 {
        eprintln!(
            "insta360-stitch: wind filter: {:.1} s of audio in {:.1} s",
            samples as f64 / SAMPLE_RATE as f64,
            started.elapsed().as_secs_f64()
        );
    }
    Ok(samples > 0)
}

/// The number of channels of the first audio stream, or `None` if the file has no audio.
fn audio_channels(ffprobe: &str, input: &Path) -> Result<Option<usize>> {
    let probe = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=channels",
        ])
        .args(["-of", "csv=p=0", "-i"])
        .arg(ffmpeg_file(input))
        .output()
        .map_err(|e| format!("cannot start {ffprobe}: {e}"))?;
    if !probe.status.success() {
        return Err(format!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&probe.stderr).trim()
        )
        .into());
    }
    let channels = String::from_utf8_lossy(&probe.stdout);
    let channels = channels.lines().next().unwrap_or_default().trim();
    if channels.is_empty() {
        return Ok(None);
    }
    Ok(Some(channels.trim_end_matches(',').parse().map_err(
        |_| format!("ffprobe gave no number of audio channels: {channels}"),
    )?))
}

/// The decoder of the audio (a stream of `channels` channels): raw f32le stereo at 48 kHz.
///
/// 4 channels are the "360° audio" of the camera: channel 0 has the sound from all directions, the other channels have
/// the directions. ffmpeg reads them as 4 loudspeakers and gives channel 0 only to the left side. Thus the
/// filter gets channel 0 on the two sides.
fn decoder_command(ffmpeg: &str, input: &Path, range: &[String], channels: usize) -> Command {
    let mut command = Command::new(ffmpeg);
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
        .arg("-ac")
        .arg(CHANNELS.to_string())
        .arg("-ar")
        .arg(SAMPLE_RATE.to_string())
        .args(["-f", "f32le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
pub mod common;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_gap_in_the_audio_does_not_move_the_sound_after_it() {
        if !common::has("ffmpeg") {
            return;
        }
        // A click each second. The recording has no AAC packets from 3.41 s to 3.50 s.
        let folder = std::env::temp_dir().join(format!("insta360-gap-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str| folder.join(name);
        let ffmpeg = |args: &[&str], output: &Path| {
            Command::new("ffmpeg")
                .args(["-v", "error", "-y"])
                .args(args)
                .arg(output)
                .status()
        };
        let clicks = "aevalsrc='if(lt(mod(t,1),0.002),0.8,0)':s=48000:d=6";
        let whole = file("whole.mp4");
        let made = ffmpeg(&["-f", "lavfi", "-i", clicks, "-c:a", "aac"], &whole);
        assert!(made.unwrap().success());
        let gap = file("gap.mp4");
        let drop = "noise=drop='between(n,160,163)'";
        let input = whole.to_str().unwrap();
        let made = ffmpeg(&["-i", input, "-c", "copy", "-bsf:a", drop], &gap);
        assert!(made.unwrap().success());
        let click = |input: &Path| {
            let out = decoder_command("ffmpeg", input, &[], CHANNELS)
                .output()
                .unwrap();
            assert!(out.status.success());
            let samples = out
                .stdout
                .as_chunks()
                .0
                .iter()
                .map(|&s| f32::from_le_bytes(s));
            let from = (3.8 * SAMPLE_RATE as f64) as usize * CHANNELS;
            let after = samples.skip(from).position(|s| s.abs() > 0.2).unwrap();
            (from + after) as f64 / (CHANNELS * SAMPLE_RATE) as f64
        };
        let (want, got) = (click(&whole), click(&gap));
        assert!((want - got).abs() < 0.01, "{got} s, not {want} s");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_360_audio_gives_its_omni_channel_to_both_sides() {
        if !common::has("ffmpeg") {
            return;
        }
        let folder = std::env::temp_dir().join(format!("insta360-quad-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        // One tone for each channel. Channel 0 is the omni channel.
        let tones = "aevalsrc=0.1*sin(2*PI*500*t)|0.1*sin(2*PI*1000*t)|0.1*sin(2*PI*2000*t)|0.1*sin(2*PI*4000*t)";
        let decode = |layout: &str| {
            let file = folder.join(format!("{layout}.mp4"));
            let source = match layout {
                "4.0" => format!("{tones}:c=4.0:s=48000:d=1"),
                _ => format!(
                    "{}:c=stereo:s=48000:d=1",
                    tones.rsplitn(3, '|').last().unwrap()
                ),
            };
            let made = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", &source])
                .args(["-c:a", "aac", "-b:a", "384k"])
                .arg(&file)
                .status();
            assert!(made.unwrap().success());
            let channels = audio_channels("ffprobe", &file).unwrap().unwrap();
            let out = decoder_command("ffmpeg", &file, &[], channels)
                .output()
                .unwrap();
            assert!(out.status.success());
            let samples: Vec<f64> = out
                .stdout
                .as_chunks()
                .0
                .iter()
                .map(|&s| f64::from(f32::from_le_bytes(s)))
                .collect();
            // The level of each tone in the left and the right channel, from 0.25 s to 0.75 s.
            [0, 1].map(|side| {
                [500.0, 1000.0, 2000.0, 4000.0].map(|tone| {
                    let (mut re, mut im) = (0.0, 0.0);
                    for i in 12_000..36_000 {
                        let angle = std::f64::consts::TAU * tone * i as f64 / 48_000.0;
                        let sample = samples[CHANNELS * i + side];
                        re += sample * angle.cos();
                        im += sample * angle.sin();
                    }
                    (re.hypot(im) / 12_000.0 * 100.0).round() / 100.0
                })
            })
        };
        assert_eq!(decode("4.0"), [[0.1, 0.0, 0.0, 0.0]; 2]);
        assert_eq!(
            decode("stereo"),
            [[0.1, 0.0, 0.0, 0.0], [0.0, 0.1, 0.0, 0.0]]
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
