//! Runs `video` with a real ffmpeg. The test does nothing when ffmpeg is not on the PATH.

use std::path::Path;
use std::process::Command;

fn has(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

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

/// A synthetic .insv in a new folder `name`: two lens streams of 64x64, 6 frames, the trailer of the synthetic photo,
/// and with `audio` an audio stream: silence for the first half, then a tone.
fn synthetic_insv(name: &str, audio: bool) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("insta360-stitch-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let lenses = dir.join("lenses.mp4");
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg
        .args(["-v", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=64x64:rate=30:duration=0.2",
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x64:rate=30:duration=0.2",
        ]);
    if audio {
        ffmpeg
            .args(["-f", "lavfi", "-i"])
            .arg("sine=sample_rate=48000:duration=0.2,volume=volume=0:enable='lt(t,0.1)'")
            .args(["-map", "2", "-c:a", "aac"]);
    }
    let status = ffmpeg
        .args([
            "-map", "0", "-map", "1", "-c:v", "libx264", "-pix_fmt", "yuv420p",
        ])
        .arg(&lenses)
        .status()
        .unwrap();
    assert!(status.success());
    let photo = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/synthetic_x5.insp"
    ))
    .unwrap();
    let tail = &photo[photo.len() - insta360_stitch::TAIL_LENGTH..];
    let length = insta360_stitch::trailer_length(tail, photo.len() as u64).unwrap() as usize;
    let mut insv = std::fs::read(&lenses).unwrap();
    insv.extend_from_slice(&photo[photo.len() - length..]);
    let input = dir.join("in.insv");
    std::fs::write(&input, insv).unwrap();
    (dir, input)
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
