//! Runs `video` with a real ffmpeg. The test does nothing when ffmpeg is not on the PATH.

use std::path::Path;
use std::process::Command;

use serde_json::json;

mod common;
use common::{add_metadata, add_trailer, has, synthetic_insv, synthetic_insv_of, trailer};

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
fn a_small_copy_with_the_lenses_side_by_side_gives_the_picture_of_the_recording() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, _) = synthetic_insv("small-copy", false);
    // Lens 0 is red, lens 1 is blue. A recording has lens 0 in its second stream, a small copy has it on the left.
    let stitched = |name: &str, graph: &str, maps: &[&str]| {
        let lenses = dir.join("colours.mp4");
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args(["-f", "lavfi", "-i", "color=red:s=64x64:r=30:d=0.2"])
            .args(["-f", "lavfi", "-i", "color=blue:s=64x64:r=30:d=0.2"])
            .args(["-filter_complex", graph])
            .args(maps)
            .args(["-c:v", "libx264", "-qp", "0", "-pix_fmt", "yuv420p"])
            .arg(&lenses)
            .status()
            .unwrap();
        assert!(status.success());
        let (input, output) = (dir.join(name), dir.join(format!("{name}.mp4")));
        add_trailer(&lenses, &input);
        let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off"])
            .args([&input, &output])
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
        let raw = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
            .output()
            .unwrap();
        raw.stdout
    };
    let recording = stitched(
        "in.insv",
        "[1]null[b];[0]null[r]",
        &["-map", "[b]", "-map", "[r]"],
    );
    let small = stitched("in.lrv", "[0][1]hstack[v]", &["-map", "[v]"]);
    assert_eq!(recording.len(), 7 * 128 * 64 * 3);
    let difference = |a: &[u8], b: &[u8]| {
        assert_eq!(a.len(), b.len());
        let sum: u64 = (a.iter().zip(b))
            .map(|(&a, &b)| u64::from(a.abs_diff(b)))
            .sum();
        sum as f64 / a.len() as f64
    };
    let far = difference(&recording, &small);
    assert!(far < 3.0, "{far}");
    // The camera makes a small copy with the lens centres at a different place. Here the two files have the same lens
    // pictures, thus their panoramas are different.
    let pattern = "testsrc2=s=64x64:r=30:d=0.03,split";
    let recording = stitched(
        "in.insv",
        &format!("{pattern}[a][b]"),
        &["-map", "[a]", "-map", "[b]"],
    );
    let small = stitched("in.lrv", &format!("{pattern},hstack[v]"), &["-map", "[v]"]);
    let far = difference(&recording, &small);
    assert!(far > 3.0, "{far}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_recording_with_one_file_for_each_lens_gives_the_picture_of_one_file() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, _) = synthetic_insv("two-files", false);
    let ffmpeg = |args: &[&str], output: &Path| {
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args(["-f", "lavfi", "-i", "color=red:s=64x64:r=30:d=0.2"])
            .args(["-f", "lavfi", "-i", "color=blue:s=64x64:r=30:d=0.2"])
            .args(args)
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success());
    };
    let lens = dir.join("lens.mp4");
    // Lens 0 is red, lens 1 is blue. Only the file of lens 0 has a trailer.
    ffmpeg(&["-map", "1", "-map", "0"], &lens);
    let one_file = dir.join("one.insv");
    add_trailer(&lens, &one_file);
    ffmpeg(&["-map", "0"], &lens);
    let first = dir.join("VID_20230101_100000_00_001.insv");
    add_trailer(&lens, &first);
    let second = dir.join("VID_20230101_100000_10_001.insv");
    // As in real recordings, one file has a frame more.
    ffmpeg(&["-map", "1", "-frames:v", "5", "-f", "mp4"], &second);

    let stitch = |input: &Path, extra: &[&std::ffi::OsStr]| {
        let output = dir.join("out.mp4");
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off"])
            .args(extra)
            .args([input, &output])
            .output()
            .unwrap();
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        let raw = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
            .output()
            .unwrap();
        Ok(raw.stdout)
    };
    let frame = 128 * 64 * 3;
    let want = stitch(&one_file, &[]).unwrap();
    let same = |got: &[u8]| {
        // 5 frames that both files have, and the copy of the last frame.
        assert_eq!(got.len(), 6 * frame);
        let difference: u64 = (got.iter().zip(&want))
            .map(|(&a, &b)| u64::from(a.abs_diff(b)))
            .sum();
        assert!(difference / (got.len() as u64) < 3, "{difference}");
    };
    same(&stitch(&first, &[]).unwrap());
    // From the second frame: ffmpeg seeks in the two files.
    let part = stitch(&first, &["--start".as_ref(), "0.03".as_ref()]).unwrap();
    assert_eq!(part.len(), 5 * frame);

    // The file of the second lens alone: the error gives the name of the first file.
    let error = stitch(&second, &[]).unwrap_err();
    assert!(
        error.contains("VID_20230101_100000_00_001.insv") && error.contains("second lens"),
        "{error}"
    );

    // Another name: the option gives the file.
    let other = dir.join("other.insv");
    std::fs::rename(&second, &other).unwrap();
    let error = stitch(&first, &[]).unwrap_err();
    assert!(
        error.contains("VID_20230101_100000_10_001.insv")
            && error.contains("same folder")
            && error.contains("--second-lens"),
        "{error}"
    );
    same(&stitch(&first, &["--second-lens".as_ref(), other.as_ref()]).unwrap());
    // A file that has the two lenses already.
    let error = stitch(&one_file, &["--second-lens".as_ref(), other.as_ref()]).unwrap_err();
    assert!(error.contains("has the two lenses"), "{error}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_video_without_an_output_file_is_a_usage_error() {
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .arg("video")
            .args(args)
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.code(), String::from_utf8(text).unwrap())
    };
    for args in [&[][..], &["in.insv"], &["in.insv", "--no-denoise"]] {
        let (code, text) = run(args);
        assert_eq!(code, Some(2), "{text}");
        assert!(text.contains("<INPUT>... <OUTPUT>"), "{text}");
    }
    let (code, text) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(text.contains("[OPTIONS] <INPUT>... <OUTPUT>"), "{text}");
}

/// A recording of an older camera in a new folder: the file of lens 0 with a tone, and the file of lens 1, with the
/// names of the camera and the extension `.mp4`. `frames`: the frames of each file, at 30 fps.
fn two_lens_files(name: &str, frames: [u32; 2]) -> (std::path::PathBuf, [std::path::PathBuf; 2]) {
    let (dir, _) = synthetic_insv(name, false);
    let lens = |frames: u32, sound: &[&str], output: &Path| {
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!(
                "testsrc=s=64x64:r=30:d={}",
                f64::from(frames) / 30.0
            ))
            .args(sound)
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success());
    };
    let files = ["00", "10"].map(|lens| dir.join(format!("VID_20230101_100000_{lens}_001.mp4")));
    let source = format!("sine=sample_rate=48000:d={}", f64::from(frames[0]) / 30.0);
    let plain = dir.join("lens.mp4");
    lens(frames[0], &["-f", "lavfi", "-i", &source], &plain);
    add_trailer(&plain, &files[0]);
    lens(frames[1], &[], &files[1]);
    (dir, files)
}

/// The exit code and the messages of `video` with the arguments `args`.
fn video(args: &[&Path]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off", "--no-denoise"])
        .args(["--no-seam-flow", "--no-color-fusion"])
        .args(args)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code(), text)
}

#[test]
fn the_video_does_not_replace_a_file_of_a_recording() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, [first, second]) = two_lens_files("own-files", [6, 6]);
    // Other parts of the recording and their second lenses, and a recording with another name.
    let file = |name: &str| dir.join(name);
    let mut outputs = vec![second.clone(), file("holiday.mp4")];
    std::fs::copy(&first, &outputs[1]).unwrap();
    for part in [0, 2, 3] {
        for (lens, source) in [("00", &first), ("10", &second)] {
            outputs.push(file(&format!("VID_20230101_100000_{lens}_00{part}.mp4")));
            std::fs::copy(source, outputs.last().unwrap()).unwrap();
        }
    }
    for output in &outputs {
        let before = std::fs::read(output).unwrap();
        let (code, text) = video(&[&first, output]);
        let name = output.display();
        assert!(std::fs::read(output).unwrap() == before, "{name}: {text}");
        assert_eq!(code, Some(1), "{name}: {text}");
        assert!(text.contains("recording"), "{name}: {text}");
    }
    let (code, text) = video(&["--second-lens".as_ref(), &second, &first, &second]);
    assert_eq!(code, Some(1), "{text}");
    // A name that does not show the second lens: only the option tells what the file is.
    let renamed = file("renamed.mp4");
    std::fs::copy(&second, &renamed).unwrap();
    let before = std::fs::read(&renamed).unwrap();
    let (code, text) = video(&["--second-lens".as_ref(), &renamed, &first, &renamed]);
    assert_eq!(code, Some(1), "{text}");
    assert!(std::fs::read(&renamed).unwrap() == before, "{text}");

    // Another video is replaced, also one of this program.
    let output = file("out.mp4");
    std::fs::copy(&second, &output).unwrap();
    // One word too many: the old video is then an input, and the error gives its name.
    let (code, text) = video(&[
        &first,
        &output,
        "--end".as_ref(),
        "0.1".as_ref(),
        "0.2".as_ref(),
    ]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains(&*output.to_string_lossy()), "{text}");
    for options in [&[][..], &["--studio-encode"], &[]] {
        let options = options.iter().map(Path::new);
        let args: Vec<&Path> = options.chain([&*first, &*output]).collect();
        let before = std::fs::read(&output).unwrap();
        let (code, text) = video(&args);
        assert_eq!((code, frames(&output)), (Some(0), 7), "{text}");
        assert!(std::fs::read(&output).unwrap() != before);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_for_the_other_command_gives_the_name_of_that_command() {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/");
    for (command, input, other) in [
        ("photo", "synthetic_bullet_time.insv", "video"),
        ("video", "synthetic_x5.insp", "photo"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args([command, &format!("{fixtures}{input}")])
            .arg(std::env::temp_dir().join("insta360-not-written"))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{text}");
        let want = format!("is a {other}: use the command `{other}`");
        assert!(text.contains(input) && text.contains(&want), "{text}");
    }
}

#[test]
fn a_video_does_not_replace_the_seam_model() {
    let dir = std::env::temp_dir().join(format!("insta360-stitch-model-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let model = dir.join("own.onnx");
    std::fs::write(&model, b"the model of the user").unwrap();
    let input = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/synthetic_bullet_time.insv"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", input])
        .arg(&model)
        .arg("--seam-model")
        .arg(&model)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("different file than the seam model"),
        "{text}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_photo_a_track_and_a_preview_do_not_replace_a_recording() {
    let dir = std::env::temp_dir().join(format!("insta360-stitch-keep-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/synthetic_x5.insp"
    );
    // Photos of the camera with another name, one of them with damaged metadata, and a file of the second lens.
    let photo = std::fs::read(input).unwrap();
    let mut damaged = photo.clone();
    let end = damaged.len();
    damaged[end - 98..end - 78].fill(0);
    let recordings = [
        ("VID_1_00_001.jpg", &photo[..]),
        ("damaged.jpg", &damaged),
        ("VID_1_10_001.jpg", b"the pictures of lens 1"),
    ];
    for (name, bytes) in recordings {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    let run = |command: &str, output: &Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args([command, "--gpu", "off", input])
            .arg(output)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code(), text)
    };
    for command in ["photo", "gpx", "preview"] {
        for (name, bytes) in recordings {
            let (code, text) = run(command, &dir.join(name));
            assert!(std::fs::read(dir.join(name)).unwrap() == bytes, "{name}");
            assert_eq!(code, Some(1), "{command} {name}: {text}");
            assert!(text.contains("is a recording of the camera"), "{text}");
        }
    }
    // A file that the program cannot read can be a recording.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let path = dir.join("locked.jpg");
        let mut options = std::fs::File::options();
        let _locked = (options.write(true).create(true).share_mode(0).open(&path)).unwrap();
        let (code, text) = run("preview", &path);
        assert_eq!(code, Some(1), "{text}");
        assert!(text.contains("cannot open"), "{text}");
    }
    // A photo of this program is replaced, also with the name of a second lens when there is no first one.
    let output = dir.join("VID_2_10_001.jpg");
    for _ in 0..2 {
        let (code, text) = run("photo", &output);
        assert_eq!(code, Some(0), "{text}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_wrong_file_for_the_second_lens_is_refused() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    // The second file is 14 frames shorter: a damaged recording. The video has the frames that both files have.
    let (dir, [first, second]) = two_lens_files("near-lens", [30, 16]);
    let output = dir.join("out.mp4");
    let (code, text) = video(&[&first, &output]);
    assert_eq!(code, Some(0), "{text}");
    assert!((16..=17).contains(&frames(&output)), "{text}");
    std::fs::remove_file(&output).unwrap();

    let option = Path::new("--second-lens");
    let (code, text) = video(&[&first, &output, option, &first]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("is the input"), "{text}");

    // Another recording: half a second shorter. The program refuses it with the option and when it finds it.
    let (other, [_, short]) = two_lens_files("short-lens", [1, 15]);
    let refused = |args: &[&Path]| {
        let (code, text) = video(args);
        assert_eq!(code, Some(1), "{text}");
        assert!(text.contains("30 frames"), "{text}");
        assert!(text.contains("15 frames"), "{text}");
        assert!(text.contains("--end 0.433"), "{text}");
        assert!(!output.exists());
    };
    refused(&[&first, &output, option, &short]);
    std::fs::rename(&short, &second).unwrap();
    refused(&[&first, &output]);
    // One file of the recording is not complete: with --end, the person gets the picture and the sound before its end.
    refused(&[&first, &output, "--end".as_ref(), "0.5".as_ref()]);
    let (code, text) = video(&[&first, &output, "--end".as_ref(), "0.433".as_ref()]);
    assert_eq!((code, frames(&output)), (Some(0), 14), "{text}");
    let seconds = audio(&output).len() as f64 / 2.0 / 48000.0;
    assert!((0.4..0.55).contains(&seconds), "{seconds}");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&other).unwrap();
}

#[test]
fn a_finished_video_that_cannot_move_to_the_output_is_not_deleted() {
    if !has("ffmpeg") || !has("ffprobe") {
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

#[test]
fn a_closed_pipe_for_the_messages_does_not_stop_a_video() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, input) = synthetic_insv("closed-pipe", false);
    let folder = dir.join("out");
    std::fs::create_dir(&folder).unwrap();
    // As `2>&1 | head -1` after its first line: nobody reads the pipe.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off"])
        .arg(&input)
        .arg(folder.join("out.mp4"))
        .stderr(writer)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0));
    assert_eq!(frames(&folder.join("out.mp4")), 7);
    // The work folder is gone.
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);

    // The JSON of `info` is lost: this is an error, with a message.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .arg("info")
        .arg(&input)
        .stdout(writer)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.starts_with("insta360-stitch: "), "{error}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The v3 calibration of an X4 (lens type 71).
const X4_V3: &str = "2_1.948170_4613.170_4612.890_2983.650_2988.600_0.223_-0.157_90.838_0.000000_0.000000_0.000000_0.39621112_1.26527703_-3.94960976_0.00057770_-0.00047401_11904_5952_71_1.948170_4625.440_4624.590_8931.390_2990.310_-0.163_-0.110_89.791_-0.000801_-0.000053_-0.027068_0.39317223_1.25054753_-3.93709254_-0.00028935_-0.00107658_11904_5952_71_199424";

/// The trailer of an X4 file with the offset state `accessory`.
fn x4_trailer(accessory: u64) -> Vec<u8> {
    let imu = trailer::imu_samples(1000, 1000, [0, 0, -1024], 1_000_000);
    let fields = [
        trailer::field_bytes(2, b"Insta360 X4"),
        trailer::field_bytes(5, trailer::OFFSET.replace("_1137", "_1095").as_bytes()),
        trailer::field_varint(24, 1_000_000),
        trailer::field_bytes(54, X4_V3.as_bytes()),
        trailer::field_varint(68, accessory),
    ];
    let records = [trailer::record(0x300, &imu), trailer::metadata(&fields)];
    trailer::trailer(&records)
}

#[test]
fn a_video_uses_the_lens_model_of_the_dive_case_option() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, _) = synthetic_insv("dive-video", false);
    let input = dir.join("dive.insv");
    let mut insv = std::fs::read(dir.join("lenses.mp4")).unwrap();
    insv.extend_from_slice(&x4_trailer(3));
    std::fs::write(&input, insv).unwrap();
    let stitch = |name: &str, args: &[&str]| {
        let output = dir.join(name);
        let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .arg("video")
            .args([&input, &output])
            .args(["--no-denoise", "--gpu", "off"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read(output).unwrap()
    };
    let default = stitch("default.mp4", &[]);
    let under = stitch("under.mp4", &["--dive-case", "underwater"]);
    let above = stitch("above.mp4", &["--dive-case", "above-water"]);
    assert!(default == under);
    assert!(default != above);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_photo_uses_the_lens_model_of_the_dive_case_option() {
    let dir = std::env::temp_dir().join(format!("insta360-dive-photo-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fixture = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
    let tail = &fixture[fixture.len() - insta360_stitch::TAIL_LENGTH..];
    let trailer = insta360_stitch::trailer_length(tail, fixture.len() as u64).unwrap() as usize;
    let mut photo = fixture[..fixture.len() - trailer].to_vec();
    photo.extend(x4_trailer(3));
    let photos = ["1.insp", "2.insp", "3.insp"].map(|name| dir.join(name));
    for path in &photos {
        std::fs::write(path, &photo).unwrap();
    }
    let output = dir.join("out.jpg");
    let stitch = |args: &[&str], bracket: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"));
        command.arg("photo").args([&photos[0], &output]);
        command.args(["--gpu", "off"]).args(args);
        if bracket {
            for photo in &photos[1..] {
                command.arg("--bracket").arg(photo);
            }
        }
        assert!(command.status().unwrap().success());
        std::fs::read(&output).unwrap()
    };
    for bracket in [false, true] {
        let default = stitch(&[], bracket);
        assert!(default == stitch(&["--dive-case", "underwater"], bracket));
        assert!(default != stitch(&["--dive-case", "above-water"], bracket));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_dive_case_gives_a_warning_that_names_the_option() {
    let path = std::env::temp_dir().join(format!("insta360-dive-{}.insp", std::process::id()));
    let out = path.with_extension("jpg");
    // The file has no picture: the command stops after the warning.
    let stitch = |accessory: u64, args: &[&str]| {
        let imu = trailer::imu_samples(2, 1000, [0, 0, -1024], 1_000_000);
        let fields = [
            trailer::field_bytes(2, b"Insta360 X4"),
            trailer::field_bytes(5, trailer::OFFSET.replace("_1137", "_1095").as_bytes()),
            trailer::field_bytes(54, X4_V3.as_bytes()),
            trailer::field_varint(68, accessory),
        ];
        let records = [trailer::record(0x300, &imu), trailer::metadata(&fields)];
        std::fs::write(&path, trailer::trailer(&records)).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .arg("photo")
            .args([&path, &out])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let default = stitch(3, &[]);
    assert!(default.contains("--dive-case above-water"), "{default}");
    for place in ["underwater", "above-water"] {
        let given = stitch(3, &["--dive-case", place]);
        assert!(!given.contains("warning"), "{given}");
    }
    let none = stitch(0, &["--dive-case", "underwater"]);
    assert!(none.contains("--dive-case has no effect"), "{none}");
    let plain = stitch(0, &[]);
    assert!(!plain.contains("warning"), "{plain}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn info_gives_the_names_of_the_recording_mode_and_the_accessory() {
    let path = std::env::temp_dir().join(format!("insta360-info-{}.insp", std::process::id()));
    let info = |mode: u64, accessory: u64| {
        let fields = [
            trailer::field_bytes(5, trailer::OFFSET.as_bytes()),
            trailer::field_bytes(26, &trailer::field_varint(1, mode)),
            trailer::field_varint(68, accessory),
        ];
        std::fs::write(&path, trailer::trailer(&[trailer::metadata(&fields)])).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .arg("info")
            .arg(&path)
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        json!(["recordingMode", "subMediaType", "accessory", "offsetState"].map(|key| &json[key]))
    };
    assert_eq!(info(4, 2), json!(["PHOTO_HDR", 4, "DivingWater", 2]));
    assert_eq!(info(3, 0), json!(["PHOTO_NORMAL", 3, null, 0]));
    std::fs::remove_file(&path).unwrap();
}

/// The JSON that the program writes for `args`.
fn json_of(args: &[&Path]) -> serde_json::Value {
    let program = env!("CARGO_BIN_EXE_insta360-stitch");
    let out = Command::new(program).args(args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn info_gives_the_start_the_position_and_the_streams_of_a_video() {
    let marks = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/synthetic_marks.insp"
    );
    let marks = json_of(&[Path::new("info"), Path::new(marks)]);
    assert_eq!(marks["startTimeMs"], json!(1_787_280_787_000u64));
    let position = &marks["position"];
    assert_eq!(position["latitude"], json!(-33.501953125), "{position}");
    assert_eq!(position["longitude"], json!(151.25), "{position}");
    // A photo has no lens streams.
    assert_eq!(
        (&marks["streams"], &marks["hdr"]),
        (&json!(null), &json!(false))
    );
    if !has("ffmpeg") {
        return;
    }
    let (dir, [lens0, lens1]) = two_lens_files("info", [30, 30]);
    let info = json_of(&[Path::new("info"), &lens0]);
    let want = json!({
        "width": 64, "height": 64, "fps": 30.0, "frameCount": 30, "seconds": 1.0, "tenBits": false,
    });
    assert_eq!(info["streams"], want);
    assert_eq!(
        (&info["startTimeMs"], &info["position"]),
        (&json!(null), &json!(null))
    );
    // Without the file of the other lens, the size of a lens is not known.
    std::fs::remove_file(lens1).unwrap();
    assert_eq!(
        json_of(&[Path::new("info"), &lens0])["streams"],
        json!(null)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn list_gives_the_files_of_each_recording_of_a_folder() {
    let dir = std::env::temp_dir().join(format!("insta360-list-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("other")).unwrap();
    let file = |name: &str| dir.join(name).display().to_string();
    for name in [
        "VID_20260101_100000_00_001.insv",
        "VID_20260101_100000_00_002.insv",
        "LRV_20260101_100000_01_001.lrv",
        "VID_20260101_120000_00_003.insv",
        "VID_20260101_120000_10_003.insv",
        "notes.txt",
    ] {
        std::fs::write(dir.join(name), "").unwrap();
    }
    let entry = |path: &str, second_lens: Option<&str>, small_copy: Option<&str>| json!({ "path": file(path), "secondLens": second_lens.map(file), "smallCopy": small_copy.map(file) });
    let want = json!([
        [
            entry(
                "VID_20260101_100000_00_001.insv",
                None,
                Some("LRV_20260101_100000_01_001.lrv")
            ),
            entry("VID_20260101_100000_00_002.insv", None, None),
        ],
        [entry(
            "VID_20260101_120000_00_003.insv",
            Some("VID_20260101_120000_10_003.insv"),
            None
        )],
    ]);
    assert_eq!(json_of(&[Path::new("list"), &dir]), want);
    assert_eq!(json_of(&[Path::new("list"), &dir.join("other")]), json!([]));
    let missing = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .arg("list")
        .arg(dir.join("not-there"))
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&missing.stderr);
    assert_eq!(missing.status.code(), Some(1));
    assert!(error.contains("not-there"), "{error}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_video_to_a_link_goes_to_the_file_of_the_link() {
    if !has("ffmpeg") || !has("ffprobe") {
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

/// The position in the file after the last key frame. The encoders of different systems make frames of different sizes.
fn end_of_the_key_frames(path: &Path) -> usize {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v"])
        .args(["-show_entries", "packet=size,pos,flags", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let key_frames = text.lines().filter(|line| line.contains('K'));
    let end =
        |line: &str| -> usize { line.split(',').map_while(|n| n.parse::<usize>().ok()).sum() };
    key_frames.map(end).max().unwrap()
}

#[test]
fn a_damaged_recording_gives_the_good_frames_and_an_error() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, input) = synthetic_insv("damaged", false);
    // Zeros after the key frames of the two lenses, as a part of a file that was not copied. The first frame is good, and
    // the other five are damaged: more than two thirds.
    let mut bytes = std::fs::read(&input).unwrap();
    let original = bytes.clone();
    let start = end_of_the_key_frames(&input);
    let end = bytes.windows(4).position(|w| w == b"moov").unwrap() - 4;
    bytes[start..end].fill(0);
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
    small[start..][..200].fill(0);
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

// ffmpeg ends with the status 69 when more than two thirds of the frames are damaged, and the good frames are then lost.
// Some versions (for example 8.0.1) do this only if a lens has no good frame: this test sees it in those versions too.
#[test]
fn the_share_of_damaged_frames_does_not_stop_the_decoder() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, input) = synthetic_insv("damaged-start", false);
    let mut bytes = std::fs::read(&input).unwrap();
    let find = |name: &[u8]| bytes.windows(4).position(|w| w == name).unwrap();
    let (start, end) = (find(b"mdat") + 4, find(b"moov") - 4);
    bytes[start..(start + end) / 2].fill(0);
    std::fs::write(&input, bytes).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off"])
        .arg(&input)
        .arg(dir.join("out.mp4"))
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{error}");
    assert!(error.contains("the decoder gave no frames"), "{error}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_wind_filter_gives_aac_stereo_audio_at_48_khz() {
    if !has("ffmpeg") || !has("ffprobe") {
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

#[test]
fn a_narrow_video_reads_the_scaled_lenses_at_the_correct_positions() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, input) = synthetic_insv_of("narrow", false, "256x256");
    let output = dir.join("out.mp4");
    let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", "off", "--width", "256", "--crf", "0"])
        .args(["--no-denoise", "--no-seam-flow", "--no-color-fusion"])
        .args(["--no-rolling-shutter", "--stabilization", "off"])
        .arg(&input)
        .arg(&output)
        .status()
        .unwrap();
    assert!(status.success());
    let frame = |input: &Path, filter: &str| {
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(input)
            .args(["-filter_complex", filter, "-map", "[v]", "-frames:v", "1"])
            .args(["-f", "rawvideo", "-pix_fmt", "yuvj420p", "pipe:1"])
            .output()
            .unwrap();
        assert!(out.status.success());
        out.stdout
    };
    let got = frame(&output, "[0:v]null[v]");
    let lenses = frame(
        &input,
        // The clip has a limited range: the program changes it to full range.
        "[0:v:1][0:v:0]vstack=inputs=2,scale=128:256:flags=area:in_h_chr_pos=0:out_h_chr_pos=0:in_range=tv:out_range=pc,format=yuv420p12le,format=yuvj420p[v]",
    );
    let part = insta360_stitch::RecordingPart::open(&input, None::<&str>, None).unwrap();
    let options = insta360_stitch::RecordingOptions {
        stabilization: Some(insta360_stitch::Stabilization::Off),
        ..Default::default()
    };
    let recording = insta360_stitch::Recording::open(&mut [part], None, &options).unwrap();
    let options = insta360_stitch::FrameOptions {
        width: Some(256),
        scaled_lens_size: Some(128),
        ..Default::default()
    };
    let frames = recording.stitcher.frame_stitcher(256, &options).unwrap();
    let options = insta360_stitch::VideoStitcherOptions {
        seam_flow: false,
        color_fusion: false,
        gpu: insta360_stitch::GpuMode::Off,
    };
    let mut stitch = insta360_stitch::VideoStitcher::new(frames, recording.rotations, &options);
    let want = stitch.frame(0, &lenses).unwrap();
    assert_eq!(got.len(), want.len());
    // The encoder is lossless. With the model of a lens of 128 pixels, the mean difference is 1.7 levels.
    let difference: u32 = got
        .iter()
        .zip(&want)
        .map(|(&a, &b)| u32::from(a.abs_diff(b)))
        .sum();
    assert!(difference < got.len() as u32 / 100, "{difference}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_video_with_ten_bits_keeps_the_levels_of_the_recording() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, _) = synthetic_insv("ten-bit", false);
    // As the X6: 10 bits with a limited range. A smooth ramp from dark to bright, with 876 levels.
    let ramp = "color=size=256x256:rate=30:duration=0.2,format=yuv420p10le,geq=lum=64+X*3.4+mod(Y\\,4):cb=512:cr=512";
    let lenses = dir.join("ramp.mp4");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", ramp])
        .args(["-map", "0", "-map", "0", "-c:v", "libx264", "-qp", "0"])
        .args(["-pix_fmt", "yuv420p10le", "-color_range", "tv"])
        .arg(&lenses)
        .status()
        .unwrap();
    assert!(status.success());
    let (input, output) = (dir.join("in.insv"), dir.join("out.mp4"));
    add_trailer(&lenses, &input);
    // The levels of the first frame, in steps of 10 bits.
    let luma = |extra: &[&str]| -> Vec<u16> {
        let status = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args([
                "video",
                "--gpu",
                "off",
                "--preset",
                "ultrafast",
                "--crf",
                "4",
            ])
            .args(extra)
            .args([&input, &output])
            .status()
            .unwrap();
        assert!(status.success());
        let raw = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args(["-frames:v", "1", "-f", "rawvideo"])
            .args(["-vf", "scale=in_range=pc:out_range=pc,format=yuv420p10le"])
            .args(["-pix_fmt", "yuv420p10le", "pipe:1"])
            .output()
            .unwrap();
        assert_eq!(raw.stdout.len(), 512 * 256 * 3);
        (raw.stdout[..512 * 256 * 2].as_chunks::<2>().0.iter())
            .map(|&b| u16::from_le_bytes(b))
            .collect()
    };
    let count = |luma: &[u16]| luma.iter().collect::<std::collections::BTreeSet<_>>().len();
    let eight = luma(&[]);
    assert!(count(&eight) <= 256, "{}", count(&eight));
    let ten = luma(&["--ten-bit"]);
    assert!(count(&ten) > 600, "{}", count(&ten));
    let difference: u64 = (eight.iter().zip(&ten))
        .map(|(&a, &b)| u64::from(a.abs_diff(b)))
        .sum();
    // One level of 8 bits is 4 steps.
    assert!(difference < 4 * ten.len() as u64, "{difference}");
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v", "-show_entries"])
        .args([
            "stream=codec_name,profile,pix_fmt,color_range",
            "-of",
            "csv=p=0",
        ])
        .arg(&output)
        .output()
        .unwrap();
    let probe = String::from_utf8_lossy(&probe.stdout);
    assert_eq!(
        probe.trim().trim_end_matches(','),
        "hevc,Main 10,yuv420p10le,pc"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_fringe_filter_removes_blue_rims_when_the_camera_asks_for_it() {
    if !has("ffmpeg") || !has("ffprobe") {
        return;
    }
    let (dir, _) = synthetic_insv("defringe", false);
    // White lamps on a dark frame, each with a thin blue rim.
    let far = "hypot(mod(X\\,48)-24\\,mod(Y\\,48)-24)";
    let half = "hypot(mod(2*X\\,48)-24\\,mod(2*Y\\,48)-24)";
    let rim = format!("between({half}\\,8\\,11)");
    let lamps = format!("color=size=256x256:rate=30:duration=0.2,format=yuv420p,geq=lum=if(lt({far}\\,8)\\,235\\,50):cb=128+57*{rim}:cr=128+7*{rim}");
    let lenses = dir.join("lamps.mp4");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", &lamps])
        .args(["-map", "0", "-map", "0", "-c:v", "libx264", "-qp", "0"])
        .args(["-pix_fmt", "yuv420p"])
        .arg(&lenses)
        .status()
        .unwrap();
    assert!(status.success());
    let (input, output) = (dir.join("in.insv"), dir.join("out.mp4"));
    add_trailer(&lenses, &input);
    // The share of the U samples that are clearly blue, and the messages of the program.
    let blue = |extra: &[&str]| {
        let run = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off", "--no-denoise", "--crf", "4"])
            .args(["--preset", "ultrafast"])
            .args(extra)
            .args([&input, &output])
            .output()
            .unwrap();
        let messages = String::from_utf8_lossy(&run.stderr).into_owned();
        assert!(run.status.success(), "{messages}");
        let raw = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args(["-frames:v", "1", "-vf", "extractplanes=u", "-f", "rawvideo"])
            .args(["-pix_fmt", "gray", "pipe:1"])
            .output()
            .unwrap();
        assert_eq!(raw.stdout.len(), 256 * 128);
        // The rows near the equator: the stitch makes the rims near the poles wide, and the filter keeps wide areas.
        let rows = &raw.stdout[256 * 48..256 * 80];
        let blue = rows.iter().filter(|&&u| u > 150).count();
        (blue as f32 / rows.len() as f32, messages)
    };
    let (off, _) = blue(&[]);
    assert!(off > 0.05, "{off}");
    // The recording does not ask for the filter: no change, and a message.
    let (same, messages) = blue(&["--defringe"]);
    assert_eq!(same, off);
    assert!(messages.contains("no fringe filter"), "{messages}");
    // ExtraMetadata field 156 (key e0 09) = 2: the app must remove the fringes.
    add_metadata(&input, &[0xe0, 0x09, 2]);
    let (default, _) = blue(&[]);
    assert_eq!(default, off);
    for ten_bit in [&["--defringe"][..], &["--defringe", "--ten-bit"]] {
        let (on, _) = blue(ten_bit);
        assert!(on < 0.8 * off, "{ten_bit:?}: {off} -> {on}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
