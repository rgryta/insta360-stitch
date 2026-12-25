//! The wind filter of `video --wind-filter`: the public DeepFilterNet3 model filters the audio of the clip.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter};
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
    let mut decoder = decoder_command(ffmpeg, input, range)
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

/// The decoder of the audio: raw f32le stereo at 48 kHz.
fn decoder_command(ffmpeg: &str, input: &Path, range: &[String]) -> Command {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-v", "error", "-nostdin"])
        .args(range)
        .arg("-i")
        .arg(ffmpeg_file(input))
        // A raw stream has no timestamps: aresample fills a gap of the source audio with silence, thus the audio
        // after it stays in sync with the video. The default does that only from 0.1 s.
        .args([
            "-map",
            "0:a:0",
            "-af",
            "aresample=async=1:min_hard_comp=0.01:first_pts=0",
            "-ac",
        ])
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
mod tests {
    use super::*;

    #[test]
    fn a_short_gap_in_the_audio_does_not_move_the_sound_after_it() {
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
        if !made.is_ok_and(|status| status.success()) {
            eprintln!("no ffmpeg: the test did not run");
            std::fs::remove_dir_all(&folder).unwrap();
            return;
        }
        let gap = file("gap.mp4");
        let drop = "noise=drop='between(n,160,163)'";
        let input = whole.to_str().unwrap();
        let made = ffmpeg(&["-i", input, "-c", "copy", "-bsf:a", drop], &gap);
        assert!(made.unwrap().success());
        let click = |input: &Path| {
            let out = decoder_command("ffmpeg", input, &[]).output().unwrap();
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
}
