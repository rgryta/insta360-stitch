//! Runs `video` with a real ffmpeg. The test does nothing when ffmpeg is not on the PATH.

use std::path::Path;
use std::process::Command;

mod common;
use common::{has, synthetic_insv};

/// The frame count of the first video stream of `path`.
fn frames(path: &Path) -> usize {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .trim_end_matches(',')
        .parse()
        .unwrap()
}

/// The samples of the first audio stream of `path`: interleaved stereo at 48 kHz.
fn audio(path: &Path) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-ac", "2", "-ar", "48000"])
        .args(["-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    out.stdout
        .as_chunks()
        .0
        .iter()
        .map(|&b| f32::from_le_bytes(b))
        .collect()
}

#[test]
fn a_video_stitches_with_ffmpeg_and_keeps_its_filters_with_a_filter_of_the_user() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("video", false);

    let stitch = |output: &Path, extra: &[&str]| {
        let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off"])
            .args(extra)
            .arg(&input)
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success());
        frames(output)
    };
    let plain = stitch(&dir.join("plain.mp4"), &[]);
    // The CLI copies the last frame (a tpad filter), as the Studio export.
    assert_eq!(plain, 7);
    // ffmpeg uses only the last -vf: the filter of the user must not remove the filter of the CLI.
    let with_filter = stitch(
        &dir.join("filter.mp4"),
        &["--encoder-arg=-vf", "--encoder-arg=null"],
    );
    assert_eq!(with_filter, plain);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_finished_video_that_cannot_move_to_the_output_is_not_deleted() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("move", false);
    // No file system takes a name of 300 characters: the move after the encode fails.
    let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off"])
        .arg(&input)
        .arg(dir.join("a".repeat(300)))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let kept = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("finished.mp4"))
        .find(|path| path.exists())
        .expect("the video is deleted");
    assert_eq!(frames(&kept), 7);
    // The video that stays has the 360 video metadata.
    let video = std::fs::read(&kept).unwrap();
    assert!(video.windows(4).any(|w| w == b"sv3d"));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains(&*kept.to_string_lossy()), "{error}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_video_to_a_link_goes_to_the_file_of_the_link() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("link", false);
    let (file, link) = (dir.join("file.mp4"), dir.join("link.mp4"));
    std::fs::write(&file, b"old").unwrap();
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off"])
        .args([&input, &link])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(link.is_symlink());
    assert_eq!(frames(&file), 7);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_damaged_recording_gives_the_good_frames_and_an_error() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("damaged", false);
    // Zeros in the second half of the frame data, as a part of a file that was not copied.
    let mut bytes = std::fs::read(&input).unwrap();
    let original = bytes.clone();
    let find = |name: &[u8]| bytes.windows(4).position(|w| w == name).unwrap();
    let (start, end) = (find(b"mdat") + 4, find(b"moov") - 4);
    bytes[(start + end) / 2..end].fill(0);
    std::fs::write(&input, bytes).unwrap();
    let output = dir.join("out.mp4");
    let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off"])
        .arg(&input)
        .arg(&output)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{error}");
    assert!(error.contains("of 6 frames"), "{error}");
    assert!((1..6).contains(&frames(&output)), "{error}");

    // The video of a damaged recording does not replace the video of an earlier run. After the second damage, which is
    // small, the decoder gives all the frames.
    let mut small = original;
    small[(start + end) / 2..][..200].fill(0);
    for (damaged, frames_left) in [(std::fs::read(&input).unwrap(), 1..6), (small, 7..8)] {
        std::fs::write(&input, damaged).unwrap();
        std::fs::write(&output, b"the video of an earlier run").unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off"])
            .arg(&input)
            .arg(&output)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{error}");
        assert_eq!(
            std::fs::read(&output).unwrap(),
            b"the video of an earlier run"
        );
        // A different version of ffmpeg can stop at the small damage. Then there is no new video.
        if frames_left.start == 1 || error.contains("of an earlier run") {
            let kept = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().path().join("finished.mp4"))
                .find(|path| path.exists())
                .expect("the new video is deleted");
            assert!(frames_left.contains(&frames(&kept)), "{error}");
            assert!(error.contains(&*kept.to_string_lossy()), "{error}");
            std::fs::remove_dir_all(kept.parent().unwrap()).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_wind_filter_gives_aac_stereo_audio_at_48_khz() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("wind", true);
    let output = dir.join("out.mp4");
    let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off", "--wind-filter"])
        .arg(&input)
        .arg(&output)
        .status()
        .unwrap();
    assert!(status.success());
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a"])
        .args(["-show_entries", "stream=codec_name,sample_rate,channels"])
        .args(["-of", "csv=p=0"])
        .arg(&output)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "aac,48000,2");

    // A time range gets the audio of that range: the second half of the clip has only the tone.
    let part = dir.join("part.mp4");
    let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off", "--wind-filter", "--start", "0.1"])
        .arg(&input)
        .arg(&part)
        .status()
        .unwrap();
    assert!(status.success());
    let samples = audio(&part);
    let seconds = samples.len() as f64 / 2.0 / 48000.0;
    assert!((0.05..0.15).contains(&seconds), "{seconds}");
    let square: f64 = samples.iter().map(|&s| f64::from(s).powi(2)).sum();
    let rms = (square / samples.len() as f64).sqrt();
    assert!(rms > 0.03, "{rms}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// ffmpeg ends without an error when it cannot read a part of the audio, and the audio of the output stops there.
#[test]
fn audio_that_ffmpeg_cannot_read_gives_an_error() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("audio-error", true);
    // The last part of the audio starts 10 bytes before the end of the file: ffmpeg cannot read all of it. The audio
    // is the first track of the synthetic file.
    let mut bytes = std::fs::read(&input).unwrap();
    let table = bytes.windows(4).position(|w| w == b"stco").unwrap();
    let chunks = u32::from_be_bytes(bytes[table + 8..table + 12].try_into().unwrap()) as usize;
    let last = table + 12 + 4 * (chunks - 1);
    let near_the_end = (bytes.len() as u32 - 10).to_be_bytes();
    bytes[last..last + 4].copy_from_slice(&near_the_end);
    std::fs::write(&input, bytes).unwrap();
    for wind_filter in [&[][..], &["--wind-filter"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off"])
            .args(wind_filter)
            .arg(&input)
            .arg(dir.join("out.mp4"))
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{wind_filter:?} {error}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

const SEAM_MODELS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/seam-model/"
);

#[test]
fn a_seam_model_makes_the_seam_flow_of_the_video() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("seam-model", false);
    // The decoded frames of a stitch with `extra` options.
    let stitch = |name: &str, extra: &[&str]| {
        let output = dir.join(name);
        let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off", "--crf", "10"])
            .args(extra)
            .arg(&input)
            .arg(&output)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(frames(&output), 7);
        let raw = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args(["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"])
            .output()
            .unwrap();
        raw.stdout
    };
    let model = format!("{SEAM_MODELS}ok.onnx");
    let plain = stitch("plain.mp4", &[]);
    let with_model = stitch("model.mp4", &["--seam-model", &model]);
    assert_eq!(plain.len(), with_model.len());
    // The network of the test gives a large flow: the pixels at the seam are different.
    let changed = plain
        .iter()
        .zip(&with_model)
        .filter(|(a, b)| a.abs_diff(**b) > 16)
        .count();
    assert!(changed > 50, "{changed} pixels");
    // The same model gives the same video.
    assert_eq!(with_model, stitch("again.mp4", &["--seam-model", &model]));
    // With the seam mix, the DIS flow replaces the network flow where DIS moves far: a different video.
    let mixed = stitch("mixed.mp4", &["--seam-model", &model, "--seam-mix"]);
    assert_ne!(mixed, with_model);
    // The network of the program: another flow than that of the test network.
    let builtin = stitch("builtin.mp4", &["--seam-model", "builtin"]);
    assert_eq!(builtin.len(), plain.len());
    assert_ne!(builtin, with_model);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_wrong_seam_model_stops_the_command_before_it_reads_the_video() {
    let dir =
        std::env::temp_dir().join(format!("insta360-stitch-bad-model-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // No input file: the error is about the model, thus the command read the model first.
    let run = |model: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--seam-model", model])
            .arg(dir.join("no-such.insv"))
            .arg(dir.join("out.mp4"))
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let error = run(&format!("{SEAM_MODELS}missing-name.onnx"));
    assert!(error.contains("cannot use the seam model"), "{error}");
    assert!(
        error.contains("the inputs must be input_0, input_1, mask_0 and mask_1"),
        "{error}"
    );
    let error = run(&dir.join("no-such.onnx").to_string_lossy());
    assert!(error.contains("cannot use the seam model"), "{error}");
    assert!(!dir.join("out.mp4").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
