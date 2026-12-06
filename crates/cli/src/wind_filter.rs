//! The wind filter of `video --wind-filter`: the public DeepFilterNet3 model filters the audio of the clip.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::process::{Command, Stdio};

use insta360_stitch::wind_filter::filter_audio;
pub use insta360_stitch::wind_filter::{CHANNELS, SAMPLE_RATE};

use crate::{ffmpeg_file, Result};

/// Filters the first audio stream of `input` (cut with the `-ss`/`-t` options of `range`) and writes it to `out` as
/// raw f32le stereo at 48 kHz. Returns false and writes no samples if the file has no audio.
pub fn filter(
    ffmpeg: &str,
    ffprobe: &str,
    input: &Path,
    range: &[String],
    out: &Path,
) -> Result<bool> {
    let probe = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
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
    if probe.stdout.trim_ascii().is_empty() {
        return Ok(false);
    }
    let started = std::time::Instant::now();
    let mut decoder = Command::new(ffmpeg)
        .args(["-v", "error", "-nostdin"])
        .args(range)
        .arg("-i")
        .arg(ffmpeg_file(input))
        // A raw stream has no timestamps: aresample fills a gap of the source audio with silence, thus the audio
        // after it stays in sync with the video.
        .args([
            "-map",
            "0:a:0",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ac",
        ])
        .arg(CHANNELS.to_string())
        .arg("-ar")
        .arg(SAMPLE_RATE.to_string())
        .args(["-f", "f32le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {ffmpeg}: {e}"))?;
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
    if samples > 0 {
        eprintln!(
            "insta360-stitch: wind filter: {:.1} s of audio in {:.1} s",
            samples as f64 / SAMPLE_RATE as f64,
            started.elapsed().as_secs_f64()
        );
    }
    Ok(samples > 0)
}
