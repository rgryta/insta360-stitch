//! Runs `video` on recordings with a missing frame, lenses that are out of step, or damage. The output frame n must show
//! the picture at the time n / fps, with the rotation of that picture. The test does nothing when ffmpeg is not on the
//! PATH.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;
use common::trailer::skipped;
use common::{has, trailer};

const FRAMES: usize = 60;
const SIZE: usize = 256;
const OUT: usize = 2 * SIZE * SIZE;

fn no_ffmpeg() -> bool {
    !has("ffmpeg") || !has("ffprobe")
}

/// A recording of 2 s at 30 fps with audio, a key frame each 10 frames and a camera that turns with 90 degrees/s. Each
/// lens stream goes through its own filter (`lenses`: first and second video stream), with the times in 1/30000 s.
/// `kept`: the frames that have an entry in the exposure table.
fn recording(name: &str, lenses: [&str; 2], kept: impl Fn(usize) -> bool) -> (PathBuf, PathBuf) {
    recording_of(&["libx264", "-qp", "0"], name, lenses, kept, &[])
}

/// As `recording`, with the video encoder and its options, and with more fields in the metadata (`fields`).
fn recording_of(
    encoder: &[&str],
    name: &str,
    lenses: [&str; 2],
    kept: impl Fn(usize) -> bool,
    fields: &[Vec<u8>],
) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("insta360-clock-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mp4 = dir.join("lenses.mp4");
    let mut ffmpeg = Command::new("ffmpeg");
    // copyts: else ffmpeg moves the first time of each input to 0.
    ffmpeg.args(["-v", "error", "-y", "-copyts"]);
    for lens in lenses {
        let source = format!(
            "testsrc2=size={SIZE}x{SIZE}:rate=30:duration=2,settb=1/30000,{lens},scale=out_range=pc,format=yuvj420p"
        );
        ffmpeg.args(["-f", "lavfi", "-i", &source]);
    }
    let status = ffmpeg
        // A tone that starts at 1 s.
        .args(["-f", "lavfi", "-i"])
        .arg("aevalsrc='gte(t,1)*sin(2764*t)/2':sample_rate=48000:duration=2")
        .args(["-map", "0:v", "-map", "1:v", "-map", "2:a"])
        .args(["-fps_mode", "passthrough", "-enc_time_base:v", "1:30000"])
        .arg("-c:v")
        .args(encoder)
        .args(["-bf", "0", "-g", "10"])
        // The last sample is shorter than half a frame.
        .args(["-bsf:v", "setts=duration=if(gte(N\\,58)\\,100\\,1000)"])
        .args([
            "-color_range",
            "pc",
            "-video_track_timescale",
            "30000",
            "-c:a",
            "aac",
        ])
        .arg(&mp4)
        .status()
        .unwrap();
    assert!(status.success());

    let input = dir.join("in.insv");
    add_camera_data(
        &mp4,
        &input,
        0..10_000,
        (0..FRAMES).filter(|&n| kept(n)),
        0,
        fields,
    );
    (dir, input)
}

/// The GPS position of `add_camera_data` in the metadata of a video.
const PLACE: &str = "location=-33.8568+151.2153/";

/// Writes the video `mp4` with a trailer to `input`: the motion samples `samples` of the recording (one each ms from 1 s),
/// the exposures of the frames `exposed`, and the number of the first frame in this file.
fn add_camera_data(
    mp4: &Path,
    input: &Path,
    samples: std::ops::Range<usize>,
    exposed: impl Iterator<Item = usize>,
    first: usize,
    fields: &[Vec<u8>],
) {
    let start = 1_000_000 + samples.start as u64 * 1000;
    let mut imu = trailer::imu_samples(samples.len(), 1000, [-4096, 0, 0], start);
    for sample in imu.chunks_mut(20) {
        // The gyroscope: 90 degrees/s in a range of 2000 degrees/s.
        sample[14..16].copy_from_slice(&(32768u16 + 1475).to_le_bytes());
    }
    let time = |n: usize| 6_000_000 + (n as f64 * 1e6 / 30.0).round() as u64;
    let exposures: Vec<u8> = exposed
        .flat_map(|n| [time(n).to_le_bytes(), 0.001f64.to_le_bytes()].concat())
        .collect();
    // One valid GPS position: 33.8568 degrees south, 151.2153 degrees east.
    let mut gps = 1_787_280_787u64.to_le_bytes().to_vec();
    gps.extend(*b"\0\0A");
    gps.extend(33.8568f64.to_le_bytes());
    gps.push(b'S');
    gps.extend(151.2153f64.to_le_bytes());
    gps.push(b'E');
    gps.extend([0u8; 24]);
    let mut insv = std::fs::read(mp4).unwrap();
    insv.extend(trailer::trailer(&[
        trailer::record(0x300, &imu),
        trailer::record(0x400, &exposures),
        trailer::record(0x700, &gps),
        trailer::metadata(
            &[
                &[
                    trailer::field_bytes(5, trailer::OFFSET.as_bytes()),
                    trailer::field_varint(24, time(first)),
                ],
                fields,
            ]
            .concat(),
        ),
    ]));
    std::fs::write(input, insv).unwrap();
}

/// Splits a `recording` as the camera does, at the frame 30: the picture and the sound continue in the next file, and
/// the motion data and the exposures of the two files overlap.
fn split(input: &Path) -> [PathBuf; 2] {
    let file = |name: &str| input.with_file_name(name);
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(file("lenses.mp4"))
        // Else ffmpeg does not copy the date.
        .args(["-map", "0", "-map_metadata", "0", "-c", "copy"])
        .args([
            "-f",
            "segment",
            "-segment_times",
            "1",
            "-reset_timestamps",
            "1",
        ])
        .arg(file("part%d.mp4"))
        .status()
        .unwrap();
    assert!(status.success());
    let parts = [1, 2].map(|n| file(&format!("VID_20260101_100000_00_00{n}.insv")));
    add_camera_data(&file("part0.mp4"), &parts[0], 0..6503, 0..40, 0, &[]);
    add_camera_data(&file("part1.mp4"), &parts[1], 5201..10_000, 25..60, 30, &[]);
    parts
}

/// Writes zeros over the packets `packets` of the video stream `stream`: over all of it, or (`inside`) over its second
/// half, which the decoder reports with a different message.
fn damage(input: &Path, stream: usize, packets: std::ops::Range<usize>, inside: bool) {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", &format!("v:{stream}")])
        .args(["-show_entries", "packet=pos,size", "-of", "compact=p=0"])
        .arg(input)
        .output()
        .unwrap();
    let mut bytes = std::fs::read(input).unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    for line in &lines[packets] {
        let field = |key: &str| -> usize {
            let value = line.split('|').find_map(|kv| kv.strip_prefix(key));
            value.unwrap().trim().parse().unwrap()
        };
        let (at, size) = (field("pos="), field("size="));
        let part = if inside { size / 2..size } else { 0..size };
        bytes[at..][part].fill(0);
    }
    std::fs::write(input, bytes).unwrap();
}

/// The error text (`None`: exit code 0) and the grey pictures of the output.
fn stitch(input: &Path, extra: &[&str]) -> (Option<String>, Vec<Vec<u8>>) {
    let plain = ["--no-denoise", "--no-seam-flow", "--no-color-fusion"];
    stitch_with(input, &[&plain, extra].concat())
}

/// As `stitch`, but only with the options `options`: the denoise, the seam flow and the colour fusion stay on.
fn stitch_with(input: &Path, options: &[&str]) -> (Option<String>, Vec<Vec<u8>>) {
    let (run, frames) = stitch_on("off", input, options);
    let error = (!run.status.success()).then(|| String::from_utf8_lossy(&run.stderr).into_owned());
    (error, frames)
}

/// The run of the program with `--gpu` `gpu`, and the grey pictures of the output.
fn stitch_on(gpu: &str, input: &Path, options: &[&str]) -> (Output, Vec<Vec<u8>>) {
    let output = input.with_file_name("out.mp4");
    let run = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", "--gpu", gpu, "--crf", "0"])
        .args(["--preset", "ultrafast"])
        .args(options)
        .arg(input)
        .arg(&output)
        .output()
        .unwrap();
    let raw = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&output)
        .args(["-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo"])
        .args(["-pix_fmt", "gray", "pipe:1"])
        .output()
        .unwrap();
    (run, raw.stdout.chunks(OUT).map(<[u8]>::to_vec).collect())
}

/// The time in the last output of `stitch` where the tone starts.
fn tone_start(input: &Path) -> f64 {
    tone_start_with(input, &[])
}

/// As `tone_start`, with input options of ffmpeg.
fn tone_start_with(input: &Path, options: &[&str]) -> f64 {
    let raw = Command::new("ffmpeg")
        .args(["-v", "error"])
        .args(options)
        .arg("-i")
        .arg(input.with_file_name("out.mp4"))
        // Raw sound has no times: this fills a hole in the sound.
        .args(["-map", "0:a", "-af", "aresample=async=1:min_hard_comp=0.01"])
        .args(["-ac", "1", "-f", "s16le", "pipe:1"])
        .output()
        .unwrap();
    let mut samples = raw.stdout.as_chunks().0.iter();
    let first = samples.position(|&s| i16::from_le_bytes(s).unsigned_abs() > 3000);
    first.expect("no tone") as f64 / 48000.0
}

/// Without the copy of the last frame that a Studio export can have.
fn whole(input: &Path) -> (Option<String>, Vec<Vec<u8>>) {
    stitch(input, &["--end", "1.967"])
}

#[test]
fn a_lens_stream_that_is_one_tick_late_does_not_double_the_frames() {
    if no_ffmpeg() {
        return;
    }
    let late = "setpts='N*1000+gte(N,10)'";
    let (dir, input) = recording("late", ["setpts=N*1000", late], |_| true);
    let (good_dir, good) = recording("in-step", ["setpts=N*1000"; 2], |_| true);
    let (error, frames) = whole(&input);
    assert_eq!((error, frames.len()), (None, FRAMES));
    assert!(frames == whole(&good).1);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&good_dir).unwrap();
}

#[test]
fn a_missing_frame_does_not_move_the_picture_or_the_rotation_of_the_other_frames() {
    if no_ffmpeg() {
        return;
    }
    let all = "setpts=N*1000";
    let gap = "setpts=N*1000,select='not(eq(n,10))'";
    let (good_dir, good) = recording("no-gap", [all, all], |_| true);
    let (dir, input) = recording("gap", [gap, gap], |n| n != 10);
    let (_, want) = whole(&good);
    let (error, frames) = whole(&input);
    assert_eq!((error, frames.len()), (None, FRAMES));
    let same = |n: usize| frames[n] == want[n];
    assert!((0..10).chain(11..FRAMES).all(same));
    // The frame before the gap stays, with its own rotation.
    assert!(frames[10] == want[9]);
    let (error, cut) = stitch(&input, &["--start", "1.334", "--end", "1.5"]);
    assert_eq!((error, cut.len()), (None, 6));
    assert!(cut[..] == want[40..46]);
    std::fs::remove_dir_all(&dir).unwrap();
    // The camera made the frame but did not write it: the exposure table has all the frames.
    let gap = "setpts=N*1000,select='not(eq(n,10))'";
    let (dir, input) = recording("gap-in-video", [gap, gap], |_| true);
    let (error, frames) = whole(&input);
    assert_eq!((error, frames.len()), (None, FRAMES));
    let same = |n: usize| frames[n] == want[n];
    assert!((0..10).chain(11..FRAMES).all(same));
    assert!(frames[10] == want[9]);
    std::fs::remove_dir_all(&dir).unwrap();
    // Two gaps, and the exposure table has the frame of only one of them.
    let gaps = "setpts=N*1000,select='not(eq(n,10)+eq(n,30))'";
    for not_in_table in [10, 30] {
        let (dir, input) = recording("two-gaps", [gaps, gaps], |n| n != not_in_table);
        let (error, frames) = whole(&input);
        assert_eq!((error, frames.len()), (None, FRAMES));
        for (n, frame) in frames.iter().enumerate() {
            let shown = if [10, 30].contains(&n) { n - 1 } else { n };
            assert!(*frame == want[shown], "without {not_in_table}: frame {n}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
    // A range that starts in a gap: its first picture is the one after the gap, with the rotation of that picture.
    let gap = "setpts=N*1000,select='not(between(n,10,12))'";
    let (dir, input) = recording("range-in-gap", [gap, gap], |n| !(10..13).contains(&n));
    let (error, cut) = stitch(&input, &["--start", "0.3667", "--end", "0.5"]);
    assert_eq!((error, cut.len()), (None, 5));
    assert!(cut[0] == want[13] && cut[1] == want[13] && cut[2..] == want[13..16]);
    std::fs::remove_dir_all(&dir).unwrap();
    // More missing frames than frames.
    let gap = "setpts='N*1000+gte(N,40)*90000'";
    let (dir, input) = recording("long-gap", [gap, gap], |_| true);
    let (error, frames) = stitch(&input, &["--end", "4.967"]);
    assert_eq!((error, frames.len()), (None, 150));
    assert!(frames[..40] == want[..40] && (40..130).all(|n| frames[n] == want[39]));
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&good_dir).unwrap();
}

#[test]
fn a_wrong_frame_time_does_not_stop_a_short_clip() {
    if no_ffmpeg() {
        return;
    }
    let (good_dir, good) = recording("right-times", ["setpts=N*1000"; 2], |_| true);
    let (_, want) = whole(&good);
    // The time step before frame 5 is 20 s too long: a time of 660 frames, but the file has 60 frames.
    let wrong = "setpts='N*1000+gte(N,5)*600000'";
    let (dir, input) = recording("wrong-time", [wrong, wrong], |_| true);
    let (error, frames) = stitch(&input, &[]);
    assert_eq!((error, frames.len()), (None, FRAMES));
    assert!(frames == want);
    assert!((tone_start(&input) - 1.0).abs() < 0.03);
    let (error, cut) = stitch(&input, &["--start", "0.1", "--end", "0.5"]);
    assert_eq!((error, cut.len()), (None, 13));
    assert!(cut[..] == want[3..16]);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&good_dir).unwrap();
}

#[test]
fn a_wrong_frame_time_in_one_lens_stream_does_not_stop_the_picture_of_that_lens() {
    if no_ffmpeg() {
        return;
    }
    let right = "setpts=N*1000";
    let (good_dir, good) = recording("right-lenses", [right; 2], |_| true);
    let (_, want) = whole(&good);
    // The time step before frame 5 is too long, in the first or in the second stream. With 2 s more, a gap is possible.
    for (name, extra, first) in [
        ("a", 600_000, true),
        ("b", 600_000, false),
        ("c", 60_000, false),
    ] {
        let wrong = format!("setpts='N*1000+gte(N,5)*{extra}'");
        let lenses = if first {
            [&wrong, right]
        } else {
            [right, &wrong]
        };
        let (dir, input) = recording(&format!("wrong-lens-{name}"), lenses, |_| true);
        let (error, frames) = stitch(&input, &[]);
        assert_eq!((error, frames.len()), (None, FRAMES), "{name}");
        assert!(frames == want, "{name}");
        if first {
            // The same with one file for each lens. The first stream is lens 1.
            let lens = |stream: &str, name: &str| {
                let status = Command::new("ffmpeg")
                    .args(["-v", "error", "-y", "-copyts", "-i"])
                    .arg(dir.join("lenses.mp4"))
                    .args(["-map", stream, "-c", "copy", "-f", "mp4"])
                    .args(["-video_track_timescale", "30000"])
                    .arg(dir.join(name))
                    .status()
                    .unwrap();
                assert!(status.success());
                dir.join(name)
            };
            let input = dir.join("VID_20260101_100000_00_001.insv");
            let lens_0 = lens("0:v:1", "lens_0.mp4");
            add_camera_data(&lens_0, &input, 0..10_000, 0..FRAMES, 0, &[]);
            lens("0:v:0", "VID_20260101_100000_10_001.insv");
            let (error, frames) = stitch(&input, &[]);
            assert_eq!((error, frames.len()), (None, FRAMES), "two files");
            assert!(frames == want, "two files");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::remove_dir_all(&good_dir).unwrap();
}

#[test]
fn a_video_that_starts_after_the_audio_keeps_its_first_picture_and_its_length() {
    if no_ffmpeg() {
        return;
    }
    let (good_dir, good) = recording("from-0", ["setpts=N*1000"; 2], |_| true);
    let (dir, input) = recording("offset", ["setpts=N*1000+2000"; 2], |_| true);
    let first_time = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=start_time", "-of", "csv=p=0"])
        .arg(&input)
        .output()
        .unwrap();
    let first_time = String::from_utf8_lossy(&first_time.stdout);
    assert!(first_time.starts_with("0.066"), "{first_time}");
    assert!(whole(&input) == whole(&good));
    // The tone comes 2 frames earlier in the output, as the pictures.
    let tone = 1.0 - 2.0 / 30.0;
    assert!((tone_start(&input) - tone).abs() < 0.03);
    let part = ["--start", "0.667", "--end", "1.5"];
    assert!(stitch(&input, &part) == stitch(&good, &part));
    assert!((tone_start(&input) - (tone - 20.0 / 30.0)).abs() < 0.03);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&good_dir).unwrap();
}

#[test]
fn the_audio_before_the_start_is_not_in_the_file() {
    if no_ffmpeg() {
        return;
    }
    // The key frame before the start is at 0.333 s.
    let (dir, input) = recording("audio-start", ["setpts=N*1000"; 2], |_| true);
    stitch(&input, &["--start", "0.6", "--end", "1.9"]);
    // Without the edit list, which only hides the audio.
    for options in [&[][..], &["-ignore_editlist", "1"]] {
        let tone = tone_start_with(&input, options);
        assert!((tone - 0.4).abs() < 0.03, "{options:?}: {tone} s");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_video_has_the_position_of_the_recording() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("place", ["setpts=N*1000"; 2], |_| true);
    let [first, second] = split(&input);
    let place = |input: &Path, extra: &[&str]| {
        let (error, _) = stitch(input, &[&["--end", "1.1"], extra].concat());
        assert_eq!(error, None);
        let tags = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "format_tags"])
            .arg(input.with_file_name("out.mp4"))
            .output()
            .unwrap();
        String::from_utf8(tags.stdout).unwrap()
    };
    let tags = place(&input, &[]);
    assert!(tags.contains(PLACE), "{tags}");
    let tags = place(&second, &[first.to_str().unwrap()]);
    assert!(tags.contains(PLACE), "{tags}");
    // docs/cli.md: this makes a video without the position.
    let without = ["--encoder-arg=-metadata", "--encoder-arg=location="];
    let tags = place(&input, &without);
    assert!(!tags.contains("location"), "{tags}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The block of docs/library.md in the language `language` that has `text`.
fn documented_block(language: &str, text: &str) -> String {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/library.md");
    let docs = std::fs::read_to_string(docs).unwrap();
    let start = format!("```{language}\n");
    let mut blocks = (docs.split(&*start).skip(1)).filter_map(|block| block.split("```").next());
    let block = blocks.find(|block| block.contains(text)).unwrap();
    block
        .lines()
        .map(|line| format!("{}\n", line.trim_start()))
        .collect()
}

/// The arguments of the ffmpeg command in docs/library.md that has `text`.
fn documented(text: &str) -> Vec<String> {
    let command = documented_block("sh", text).replace("\\\n", " ");
    let (mut words, mut quoted) = (vec![String::new()], false);
    for c in command.trim().chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' if !quoted => words.push(String::new()),
            _ => words.last_mut().unwrap().push(c),
        }
    }
    words.retain(|word| !word.is_empty());
    assert_eq!(words.remove(0), "ffmpeg");
    words
}

#[test]
fn the_commands_of_the_documentation_give_the_frames_the_sound_and_the_date_of_the_range() {
    if no_ffmpeg() {
        return;
    }
    let date = "creation_time=2026-01-01T10:00:00";
    let metadata = format!("{date}Z");
    let encoder = ["libx264", "-qp", "0", "-metadata", &metadata];
    let (dir, input) = recording_of(&encoder, "docs", ["setpts=N*1000"; 2], |_| true, &[]);
    let output = dir.join("out.mp4");
    let run = |args: Vec<String>, values: &[(&str, &str)], frames: &[u8]| {
        let args = args.into_iter().map(|arg| {
            let arg = values
                .iter()
                .fold(arg, |arg, (name, value)| arg.replace(name, value));
            arg.replace("VID_20260101_100000_00_001.insv", input.to_str().unwrap())
                .replace("video.mp4", output.to_str().unwrap())
                .replace("30000/1001", "30")
        });
        let frames_file = dir.join("frames");
        std::fs::write(&frames_file, frames).unwrap();
        let out = Command::new("ffmpeg")
            .arg("-y")
            .args(args)
            .stdin(std::fs::File::open(&frames_file).unwrap())
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && error.is_empty(), "{error}");
        out.stdout
    };
    let frame = 3 * SIZE * SIZE;
    let decode = || documented("pipe:1");
    // From the start of the recording, the command has no seek.
    let seek = decode().iter().position(|arg| arg == "-ss").unwrap();
    let mut from_start = decode();
    from_start.drain(seek..seek + 2);
    let all = run(from_start, &[("COUNT", "60")], &[]);
    assert_eq!(all.len(), FRAMES * frame);
    let part = run(decode(), &[("SEEK", "0.591667"), ("COUNT", "39")], &[]);
    assert!(part == all[18 * frame..57 * frame]);

    let values = [
        ("START", "0.6"),
        ("LENGTH", "1.3"),
        ("7680x3840", "256x512"),
    ];
    run(documented("pipe:0"), &values, &part);
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format_tags:stream=nb_frames",
        ])
        .arg(&output)
        .output()
        .unwrap();
    let probe = String::from_utf8_lossy(&probe.stdout);
    assert!(
        probe.contains(date) && probe.contains("nb_frames=39"),
        "{probe}"
    );
    for options in [&[][..], &["-ignore_editlist", "1"]] {
        let tone = tone_start_with(&input, options);
        assert!((tone - 0.4).abs() < 0.03, "{options:?}: {tone} s");
    }

    // A split recording: the tone is in the second file.
    split(&input);
    let list = documented_block("text", "ffconcat")
        .replace("1801.8", "1")
        .replace("612.5", "1");
    std::fs::write(dir.join("parts.txt"), list).unwrap();
    let mut args = documented("pipe:0");
    let start = args.iter().position(|arg| arg == "-ss").unwrap();
    let first = std::mem::replace(
        &mut args[start + 5],
        dir.join("parts.txt").to_str().unwrap().into(),
    );
    args.splice(start + 6..start + 6, ["-i".into(), first]);
    let concat = "-f concat -safe 0 -auto_convert 0".split(' ');
    args.splice(start..start, concat.map(String::from));
    let metadata = args.iter().position(|arg| arg == "-map_metadata").unwrap();
    args[metadata + 1] = "2".into();
    run(args, &values, &part);
    let tone = tone_start_with(&input, &["-ignore_editlist", "1"]);
    assert!((tone - 0.4).abs() < 0.03, "two files: {tone} s");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_header_of_a_file_gives_the_size_the_rate_the_range_and_the_colour_of_its_streams() {
    use insta360_stitch::ffmpeg::sound_span;
    use insta360_stitch::{lens_streams, LensStreams};
    if no_ffmpeg() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("insta360-header-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str, size: &str, options: &[&str]| {
        let file = dir.join(name);
        let source = format!("testsrc2=s={size}:r=30000/1001:d=0.2,setparams=color_primaries=bt709:color_trc=smpte170m:colorspace=smpte170m");
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", &source])
            .args(["-f", "lavfi", "-i", "sine=d=0.5:r=48000"])
            .args(options)
            .args(["-map", "1:a", "-c:a", "aac", "-shortest", "-f", "mp4"])
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::File::open(file).unwrap()
    };
    let two = ["-map", "0:v", "-map", "0:v"];
    let streams = LensStreams {
        size: 128,
        height: 128,
        side_by_side: false,
        rate: [30000, 1001],
        frame_count: 6,
        full_range: true,
        ten_bits: false,
        colour: [1, 6, 6],
        start_s: 0.0,
    };
    // Each preset of an encoder has more or fewer fields before the range.
    let x265 = |range, preset| {
        [
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=0",
            "-color_range",
            range,
            "-preset",
            preset,
        ]
    };
    let x264 = |range, preset| {
        [
            "-c:v",
            "libx264",
            "-g",
            "5",
            "-keyint_min",
            "5",
            "-color_range",
            range,
            "-preset",
            preset,
        ]
    };
    for (name, codec, format, range) in [
        ("264", &x264("pc", "ultrafast")[..], "yuv420p", "pc"),
        ("264tv", &x264("tv", "slow"), "yuv420p", "tv"),
        ("264ten", &x264("pc", "medium"), "yuv420p10le", "pc"),
        ("265", &x265("pc", "medium"), "yuv420p", "pc"),
        ("265tv", &x265("tv", "ultrafast"), "yuv420p", "tv"),
        ("265ten", &x265("tv", "slow"), "yuv420p10le", "tv"),
    ] {
        let options = [&two[..], codec, &["-pix_fmt", format]].concat();
        let mut file = make(name, "128x128", &options);
        let want = LensStreams {
            full_range: range == "pc",
            ten_bits: format == "yuv420p10le",
            ..streams.clone()
        };
        assert_eq!(lens_streams(&mut file, None).unwrap(), want, "{name}");
        let sound = sound_span(&mut file).unwrap().unwrap();
        assert!(
            sound.start_s == 0.0 && (sound.seconds - 0.2).abs() < 0.05,
            "{sound:?}"
        );
    }

    let one = ["-map", "0:v", "-c:v", "libx264", "-color_range", "pc"];
    let mut both = make("both", "256x128", &one);
    let side_by_side = LensStreams {
        side_by_side: true,
        ..streams.clone()
    };
    assert_eq!(lens_streams(&mut both, None).unwrap(), side_by_side);
    assert!(side_by_side.is_small_copy() && !streams.is_small_copy());
    // One lens in each file.
    let (mut lens0, mut lens1) = (
        make("lens0", "128x128", &one),
        make("lens1", "128x128", &one),
    );
    assert_eq!(lens_streams(&mut lens0, Some(&mut lens1)).unwrap(), streams);
    for (size, second) in [
        ("128x128", None),
        ("128x128", Some("64x64")),
        ("100x128", None),
    ] {
        let mut file = make("bad", size, &one);
        let mut second = second.map(|size| make("bad2", size, &one));
        assert!(lens_streams(&mut file, second.as_mut()).is_err(), "{size}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_ffmpeg_arguments_of_the_library_give_the_frames_the_sound_and_the_date_of_the_range() {
    use insta360_stitch::ffmpeg::{DecoderArgs, EncoderArgs};
    use insta360_stitch::{Recording, RecordingOptions, RecordingPart};
    if no_ffmpeg() {
        return;
    }
    let date = "creation_time=2026-01-01T10:00:00";
    let metadata = format!("{date}Z");
    let encoder = ["libx264", "-qp", "0", "-metadata", &metadata];
    let (dir, input) = recording_of(&encoder, "arguments", ["setpts=N*1000"; 2], |_| true, &[]);
    let run = |args: &[std::ffi::OsString], frames: &[u8]| {
        let frames_file = dir.join("frames");
        std::fs::write(&frames_file, frames).unwrap();
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(args);
        ffmpeg.stdin(std::fs::File::open(&frames_file).unwrap());
        let out = ffmpeg.output().unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && error.is_empty(), "{error}");
        out.stdout
    };
    let open = |paths: &[&Path], options: &RecordingOptions| {
        let part = |path: &&Path| RecordingPart::open(path, None::<&str>, None).unwrap();
        let mut parts: Vec<_> = paths.iter().map(part).collect();
        Recording::open(&mut parts, None, options).unwrap()
    };
    let range = RecordingOptions {
        start: Some(0.6),
        end: Some(1.9),
        ..Default::default()
    };
    let decoder = DecoderArgs::default();
    let output = dir.join("out.mp4");
    let list = dir.join("sound.txt");
    let frame = 3 * SIZE * SIZE;
    let whole = open(&[&input], &Default::default());
    let runs = whole.decoder_args(&[(&input, None)], 0..FRAMES, &decoder);
    let all = run(&runs.unwrap()[0].args, &[]);
    assert_eq!(all.len(), FRAMES * frame);

    // Another frame rate than that of the file: the pictures would not be those of the rotations.
    let at_rate = |fps: f64| {
        let mut parts = [RecordingPart::open(&input, None::<&str>, None).unwrap()];
        let recording = Recording::open(&mut parts, fps, &Default::default()).unwrap();
        recording.decoder_args(&[(&input, None)], 0..10, &decoder)
    };
    assert!(at_rate(30.0).is_ok());
    assert!(at_rate(29.0).is_err());

    // A second file with a clock of 1000 ticks/s has the same frame rate.
    let parts = split(&input);
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(dir.join("part1.mp4"))
        .args(["-map", "0", "-c", "copy", "-video_track_timescale", "1000"])
        .arg(dir.join("clock.mp4"))
        .status();
    assert!(status.unwrap().success());
    let second = dir.join("clock.insv");
    add_camera_data(
        &dir.join("clock.mp4"),
        &second,
        5201..10_000,
        25..60,
        30,
        &[],
    );
    let joined = open(&[&parts[0], &second], &Default::default());
    assert_eq!((joined.fps, joined.rotations.len()), (30.0, FRAMES));

    // One file, and the same recording as two files of 30 frames.
    let parts = split(&input);
    for paths in [&[input.as_path()][..], &[&parts[0], &parts[1]]] {
        let files: Vec<(&Path, Option<&Path>)> = paths.iter().map(|&path| (path, None)).collect();
        let recording = open(paths, &range);
        let (first, count) = (recording.first, recording.rotations.len());
        assert_eq!((first, count), (18, 40));
        let decode = |frames: std::ops::Range<usize>| {
            let mut pictures = Vec::new();
            for decoder in recording.decoder_args(&files, frames, &decoder).unwrap() {
                let part = run(&decoder.args, &[]);
                assert_eq!(part.len(), decoder.frame_count * frame);
                pictures.extend(part);
            }
            pictures
        };
        let part = decode(0..count);
        assert!(part == all[18 * frame..58 * frame], "{paths:?}");
        // A seek of a player: over the end of the first file, and only in the second one.
        assert!(decode(10..14) == all[28 * frame..32 * frame], "{paths:?}");
        assert!(decode(20..21) == all[38 * frame..39 * frame], "{paths:?}");
        for frames in [0..count + 1, 3..3] {
            assert!(recording.decoder_args(&files, frames, &decoder).is_err());
        }

        std::fs::write(&list, recording.sound_list(&files).unwrap()).unwrap();
        let mut options = EncoderArgs {
            width: 2 * SIZE,
            ten_bits: false,
            video: Vec::new(),
            sound_list: (paths.len() > 1).then_some(&list),
            output: &output,
        };
        // Two lens pictures have as many bytes as a frame of this output.
        run(
            &recording.encoder_args(&files, 0..count, &options).unwrap(),
            &part,
        );
        let entries = "format_tags:stream=nb_frames,color_range,r_frame_rate";
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", entries])
            .arg(&output)
            .output()
            .unwrap();
        let probe = String::from_utf8_lossy(&probe.stdout);
        for text in [
            date,
            PLACE,
            "nb_frames=40",
            "color_range=pc",
            "r_frame_rate=30/1",
        ] {
            assert!(probe.contains(text), "{paths:?}: no {text} in {probe}");
        }
        let tone = tone_start_with(&input, &["-ignore_editlist", "1"]);
        assert!((tone - 0.4).abs() < 0.03, "{paths:?}: {tone} s");

        options.sound_list = None;
        let without_list = recording.encoder_args(&files, 0..count, &options);
        assert_eq!(without_list.is_err(), paths.len() > 1);
        options.output = paths[0];
        assert!(recording.encoder_args(&files, 0..count, &options).is_err());
        (options.output, options.sound_list) = (Path::new("other.mp4"), Some(paths[0]));
        assert!(recording.encoder_args(&files, 0..count, &options).is_ok());
        for width in [0, 1022, 16388] {
            options.width = width;
            assert!(recording.encoder_args(&files, 0..count, &options).is_err());
        }
        assert!(recording.decoder_args(&[], 0..count, &decoder).is_err());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn damage_inside_the_frames_of_an_hevc_recording_is_an_error() {
    if no_ffmpeg() {
        return;
    }
    // The X5 records HEVC.
    let encoders = Command::new("ffmpeg").arg("-encoders").output().unwrap();
    if !String::from_utf8_lossy(&encoders.stdout).contains("libx265") {
        skipped("INSTA360_EXPECT_FFMPEG", "no libx265 in ffmpeg");
        return;
    }
    // The X5 has more than one slice in a frame. In a frame of one slice, ffmpeg does not always find the damage.
    let encoder = [
        "libx265",
        "-x265-params",
        "lossless=1:open-gop=0:slices=4:ctu=16:log-level=error",
    ];
    let lenses = ["setpts=N*1000"; 2];
    let (dir, input) = recording_of(&encoder, "hevc", lenses, |_| true, &[]);
    let (error, want) = whole(&input);
    assert_eq!((error, want.len()), (None, FRAMES));
    damage(&input, 0, 23..28, true);
    let (error, frames) = whole(&input);
    let error = error.expect("exit code 0");
    assert!(error.contains("damaged after frame"), "{error}");
    assert_eq!(frames.len(), FRAMES, "{error}");
    for n in (0..23).chain(30..FRAMES) {
        assert!(frames[n] == want[n], "frame {n}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn damage_is_an_error_and_the_other_frames_stay_correct() {
    if no_ffmpeg() {
        return;
    }
    let lenses = ["setpts=N*1000"; 2];
    let (good_dir, good) = recording("good", lenses, |_| true);
    let (_, want) = whole(&good);
    assert_eq!(want.len(), FRAMES);
    // The damage of one or two lenses, from the first frame or in the middle: 5 packets, thus at most 10 frames.
    for (name, streams, first, inside) in [
        ("one", &[0][..], 23, false),
        ("other", &[1], 23, false),
        ("both", &[0, 1], 23, false),
        ("start", &[0], 0, false),
        ("inside", &[0], 23, true),
    ] {
        let (dir, input) = recording(name, lenses, |_| true);
        for &stream in streams {
            damage(&input, stream, first..first + 5, inside);
        }
        let (error, frames) = whole(&input);
        let error = error.unwrap_or_else(|| panic!("{name}: exit code 0"));
        assert!(error.contains("damaged after frame"), "{name}: {error}");
        assert_eq!(frames.len(), FRAMES, "{name}: {error}");
        let group = first / 10 * 10;
        for n in (0..first).chain(group + 10..FRAMES) {
            assert!(frames[n] == want[n], "{name}: frame {n}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::remove_dir_all(&good_dir).unwrap();
}

#[test]
fn the_error_of_a_time_range_gives_the_frame_of_the_recording() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("range", ["setpts=N*1000"; 2], |_| true);
    damage(&input, 0, 33..38, false);
    let (error, frames) = stitch(&input, &["--start", "0.5", "--end", "1.9"]);
    let error = error.expect("exit code 0");
    let frame: usize = error
        .split("damaged after frame ")
        .nth(1)
        .and_then(|text| text.split_whitespace().next()?.parse().ok())
        .unwrap_or_else(|| panic!("{error}"));
    // The first damaged frame is 33. The decoder works ahead, thus the error gives an earlier frame of the recording:
    // the range starts at frame 15.
    assert!((15..=33).contains(&frame), "{error}");
    assert_eq!(frames.len(), 43);
    // The damage is not in this range.
    let (error, frames) = stitch(&input, &["--end", "0.5"]);
    assert_eq!((error, frames.len()), (None, 16));
    // The audio has the length of the video.
    stitch(&input, &["--end", "1.967"]);
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=duration"])
        .args(["-of", "csv=p=0"])
        .arg(input.with_file_name("out.mp4"))
        .output()
        .unwrap();
    let durations: Vec<f64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().trim_end_matches(',').parse().unwrap())
        .collect();
    assert_eq!(durations.len(), 2, "{durations:?}");
    assert!((durations[0] - durations[1]).abs() < 0.05, "{durations:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_rolling_shutter_correction_is_on_without_its_option_and_off_with_it() {
    if no_ffmpeg() {
        return;
    }
    let lenses = ["setpts=N*1000"; 2];
    // The sensor reads its rows in 20 ms. The camera turns 1.8 degrees in this time.
    let sweep = [trailer::field_f64(25, 20.0)];
    let encoder = ["libx264", "-qp", "0"];
    let (dir, input) = recording_of(&encoder, "rolling", lenses, |_| true, &sweep);
    let (plain_dir, plain) = recording("no-rolling", lenses, |_| true);
    let (error, corrected) = whole(&input);
    assert_eq!((error, corrected.len()), (None, FRAMES));
    // Without the correction, the video is as the video of a recording that has no time for the rows.
    let (_, off) = stitch(&input, &["--end", "1.967", "--no-rolling-shutter"]);
    assert!(off == whole(&plain).1);
    assert!(corrected != off);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&plain_dir).unwrap();
}

#[test]
fn motion_data_that_ends_early_gives_a_message_and_a_video_that_is_stabilized_before_its_end() {
    if no_ffmpeg() {
        return;
    }
    let (good_dir, good) = recording("all-motion", ["setpts=N*1000"; 2], |_| true);
    let (dir, input) = recording("part-motion", ["setpts=N*1000"; 2], |_| true);
    // The sensor reads its rows in 20 ms.
    let sweep = [trailer::field_f64(25, 20.0)];
    let encoder = ["libx264", "-qp", "0"];
    let (rows_dir, rows) = recording_of(
        &encoder,
        "part-rows",
        ["setpts=N*1000"; 2],
        |_| true,
        &sweep,
    );
    // The frames are from 6 s to 8 s. The samples from 7 s are damaged (zeros).
    for input in [&input, &rows] {
        let mut bytes = std::fs::read(input).unwrap();
        let sample = [&7_000_000u64.to_le_bytes()[..], &28_672u16.to_le_bytes()].concat();
        let at = bytes.windows(10).position(|w| w == sample).unwrap();
        bytes[at..at + 4000 * 20].fill(0);
        std::fs::write(input, bytes).unwrap();
    }
    let message = |input: &Path, options: &[&str]| {
        let run = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off", "--width", "128", "--no-denoise"])
            .args(["--no-seam-flow", "--no-color-fusion"])
            .args(options)
            .arg(input)
            .arg(input.with_file_name("message.mp4"))
            .output()
            .unwrap();
        assert!(run.status.success());
        let text = String::from_utf8(run.stderr).unwrap();
        let line = text.lines().find(|line| line.contains("motion data"));
        line.map(str::to_owned)
    };
    // The last sample is at 6.999 s: frame 33 (7.0995 s) is the first one more than 0.1 s after it.
    assert_eq!(
        message(&input, &["--end", "1.967"]).unwrap(),
        "insta360-stitch: the motion data has no samples at 27 of the 60 frames, the first is frame 33. The video is not stabilized there"
    );
    // A range before the end, a video without stabilization and a good recording have no message.
    assert_eq!(message(&input, &["--end", "1"]), None);
    assert_eq!(message(&input, &["--stabilization", "off"]), None);
    assert_eq!(message(&good, &[]), None);
    // Without the stabilization, the frames lose only the correction of the rolling shutter, if the file has its time.
    let off = ["--stabilization", "off"];
    assert_eq!(
        message(&rows, &[&off[..], &["--end", "1.967"]].concat()).unwrap(),
        "insta360-stitch: the motion data has no samples at 27 of the 60 frames, the first is frame 33. The rolling shutter is not corrected there"
    );
    assert_eq!(
        message(&rows, &[&off[..], &["--no-rolling-shutter"]].concat()),
        None
    );
    std::fs::remove_dir_all(&rows_dir).unwrap();
    let ((error, frames), (_, want)) = (whole(&input), whole(&good));
    assert_eq!((error, frames.len()), (None, FRAMES));
    assert!(frames[..25] == want[..25]);
    assert!(frames[40] != want[40]);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&good_dir).unwrap();
}

#[test]
fn the_denoise_and_the_colour_fusion_are_on_without_their_options() {
    if no_ffmpeg() {
        return;
    }
    // Noise that changes with each frame, and a second lens that is darker.
    let noise = "setpts=N*1000,noise=alls=30:allf=t";
    let lenses = [
        noise,
        "setpts=N*1000,noise=alls=30:allf=t,eq=brightness=-0.2",
    ];
    let (dir, input) = recording("defaults", lenses, |_| true);
    let (error, all) = stitch_with(&input, &["--no-seam-flow"]);
    assert_eq!((error, all.len()), (None, FRAMES + 1));
    for off in ["--no-denoise", "--no-color-fusion"] {
        let (error, frames) = stitch_with(&input, &["--no-seam-flow", off]);
        assert_eq!((error, frames.len()), (None, FRAMES + 1), "{off}");
        assert!(frames != all, "{off}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Without a GPU that is not a processor, the program stitches both videos on the processor.
#[test]
fn the_video_from_the_gpu_is_near_the_video_from_the_processor() {
    if no_ffmpeg() {
        return;
    }
    // A second lens that is darker, for the colour fusion.
    let lenses = ["setpts=N*1000", "setpts=N*1000,eq=brightness=-0.2"];
    let (dir, input) = recording("gpu", lenses, |_| true);
    // The seam flow takes most of the time. The tests of the library compare its frames.
    let part = ["--end", "0.3", "--no-seam-flow"];
    let (run, on_gpu) = stitch_on("auto", &input, &part);
    let log = String::from_utf8_lossy(&run.stderr);
    if log.contains("video stitch on the GPU") {
        assert!(log.contains("denoise on the GPU"), "{log}");
        let (error, want) = stitch_with(&input, &part);
        assert_eq!((error, want.len()), (None, 10));
        assert!(run.status.success(), "{log}");
        assert_eq!(on_gpu.len(), want.len(), "{log}");
        for (n, (a, b)) in on_gpu.iter().zip(&want).enumerate() {
            // The stitch of the two is within 2 levels. The denoise can make the difference of some pixels larger.
            let far = a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 2).count();
            assert!(far * 1000 < OUT, "frame {n}: {far} pixels");
        }
    } else {
        let line = log.lines().find(|l| l.contains("video stitch on"));
        skipped("INSTA360_EXPECT_REAL_GPU", line.unwrap_or(&log));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_encoder_that_stops_in_the_middle_gives_an_error_and_keeps_the_older_video() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("encoder", ["setpts=N*1000"; 2], |_| true);
    let output = dir.join("out.mp4");
    std::fs::write(&output, b"the video of an earlier run").unwrap();
    let files = || std::fs::read_dir(&dir).unwrap().count();
    let before = files();
    // A filter that fails after 5 frames, and an ffmpeg that ends without an error after 5 frames.
    for (args, want) in [
        (
            ["-vf", "scale=w='if(gt(n,5),0/0,iw)':eval=frame"],
            "the ffmpeg encoder exited with",
        ),
        (
            ["-frames:v", "5"],
            "the ffmpeg encoder stopped before the last frame",
        ),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
            .args(["video", "--gpu", "off", "--no-denoise", "--no-seam-flow"])
            .args(args.map(|arg| format!("--encoder-arg={arg}")))
            .args([&input, &output])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(1), "{log}");
        assert!(log.contains(want), "{log}");
        assert_eq!(
            std::fs::read(&output).unwrap(),
            b"the video of an earlier run"
        );
        // The work folder is deleted.
        assert_eq!(files(), before, "{log}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_parts_of_a_split_recording_give_the_video_of_one_file() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("it's split", ["setpts=N*1000"; 2], |_| true);
    let [first, second] = split(&input);
    let first = first.to_str().unwrap();
    // The full recording, a range over the join, and a range in each part.
    for range in [
        &["--end", "1.967"][..],
        &["--start", "0.7", "--end", "1.4"],
        &["--start", "0.2", "--end", "0.5"],
        &["--start", "1.2", "--end", "1.5"],
    ] {
        let (error, want) = stitch(&input, range);
        assert_eq!(error, None);
        let tone = range[1] != "0.2" && range[1] != "1.2";
        let start = tone.then(|| tone_start(&input));
        let (error, frames) = stitch(&second, &[range, &[first]].concat());
        assert_eq!((error, frames.len()), (None, want.len()), "{range:?}");
        for (n, frame) in frames.iter().enumerate() {
            assert!(*frame == want[n], "{range:?}: frame {n}");
        }
        if let Some(start) = start {
            let of_parts = tone_start(&input);
            assert!(
                (of_parts - start).abs() < 0.03,
                "{range:?}: {of_parts} {start}"
            );
        }
    }
    // The filtered sound has no gap at the join: the tone starts there.
    let (error, _) = stitch(&second, &["--end", "1.967", "--wind-filter", first]);
    assert_eq!(error, None);
    let start = tone_start(&input);
    assert!((start - 1.0).abs() < 0.1, "{start}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_split_recording_with_a_short_lens_file_gives_the_frames_before_its_end() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("split-lens", ["setpts=N*1000"; 2], |_| true);
    split(&input);
    let file = |name: &str| dir.join(name);
    let copy = |from: &str, args: &[&str], to: &Path| {
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(["-v", "error", "-y", "-i"]).arg(file(from));
        ffmpeg.args(args).args(["-c", "copy", "-f", "mp4"]).arg(to);
        assert!(ffmpeg.status().unwrap().success());
    };
    // Each lens in its own file. The second lens of the second part has 10 of 30 frames.
    let lens = |lens: &str, n: usize| file(&format!("VID_20260101_110000_{lens}_00{n}.insv"));
    let camera_data = [(0..6503, 0..40, 0), (5201..10_000, 25..60, 30)];
    for (n, (samples, exposed, first)) in camera_data.into_iter().enumerate() {
        let part = format!("part{n}.mp4");
        copy(&part, &["-map", "0:v:1"], &file("lens.mp4"));
        let first_lens = lens("00", n + 1);
        add_camera_data(&file("lens.mp4"), &first_lens, samples, exposed, first, &[]);
        let frames = ["30", "10"][n];
        let args = ["-map", "0:v:0", "-frames:v", frames];
        copy(&part, &args, &lens("10", n + 1));
    }
    let (first, second) = (lens("00", 1), lens("00", 2));
    let first = first.to_str().unwrap();
    // An end in the first part, and the last end of the second part.
    for end in ["0.9", "1.267"] {
        let (_, want) = stitch(&input, &["--end", end]);
        let (error, frames) = stitch(&second, &["--end", end, first]);
        assert_eq!(error, None);
        assert!(frames == want, "{end}: {} frames", frames.len());
    }
    // A range that needs the frames that are not there.
    for range in [&[][..], &["--end", "1.4"], &["--start", "0.5"]] {
        let (error, _) = stitch(&second, &[range, &[first]].concat());
        let error = error.expect("exit code 0");
        assert!(error.contains("10 frames"), "{error}");
        assert!(error.contains("--end 1.267"), "{error}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_last_frame_of_a_part_repeats_over_the_frames_that_the_part_does_not_have() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("split-gap", ["setpts=N*1000"; 2], |_| true);
    let (_, want) = whole(&input);
    let [first, second] = split(&input);
    let path = first.to_str().unwrap().to_string();
    // The first file does not have its last 2 pictures (67 ms), and then also not the sound of them. At the end, one lens
    // stream is shorter than the other: a picture needs the two lenses.
    for (lenses, sound, few) in [
        ([28, 28], "0", 5),
        ([28, 28], "gte(n,44)", 2),
        ([28, 26], "0", 1),
        ([26, 28], "0", 1),
    ] {
        let end = lenses[0].min(lenses[1]);
        let short = dir.join("short.mp4");
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(dir.join("part0.mp4"))
            .args(["-map", "0", "-c", "copy"])
            .args(["-bsf:v:0", &format!("noise=drop='gte(n,{})'", lenses[0])])
            .args(["-bsf:v:1", &format!("noise=drop='gte(n,{})'", lenses[1])])
            .args(["-bsf:a", &format!("noise=drop='{sound}'")])
            .arg(&short)
            .status()
            .unwrap();
        assert!(status.success());
        add_camera_data(&short, &first, 0..6503, 0..40, 0, &[]);
        // The full recording, ranges that start and end in the gap, and a range after it.
        let ranges = [
            (&["--end", "1.967"][..], 0..60),
            (&["--start", "0.96", "--end", "1.4"], 29..43),
            (&["--start", "0.5", "--end", "0.94"], 15..29),
            (&["--start", "0.93", "--end", "0.97"], 28..30),
            (&["--start", "1.2", "--end", "1.5"], 36..46),
        ];
        for (range, places) in ranges.into_iter().take(few) {
            let (error, frames) = stitch(&second, &[range, &[&path]].concat());
            assert_eq!((error, frames.len()), (None, places.len()), "{range:?}");
            for (frame, n) in frames.iter().zip(places.clone()) {
                let shown = if (end..30).contains(&n) { end - 1 } else { n };
                assert!(*frame == want[shown], "{lenses:?}, {range:?}: frame {n}");
            }
            if places.contains(&30) {
                let tone = tone_start(&input) + places.start as f64 / 30.0;
                assert!((tone - 1.0).abs() < 0.03, "{range:?}, {sound}: {tone}");
            }
        }
    }
    let (error, _) = stitch(&second, &["--end", "1.967", "--wind-filter", &path]);
    assert_eq!(error, None);
    let tone = tone_start(&input);
    assert!((tone - 1.0).abs() < 0.03, "{tone}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_sound_of_a_part_that_is_longer_than_its_pictures_stops_at_the_next_part() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("split-long-sound", ["setpts=N*1000"; 2], |_| true);
    let [first, second] = split(&input);
    // The first file does not have its last 4 pictures. Its exposures also end there: the next file starts at this place.
    // In the second case, one lens stream has more pictures than the other.
    for lenses in [[26, 26], [26, 30]] {
        let short = dir.join("short.mp4");
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(dir.join("part0.mp4"))
            .args(["-map", "0", "-c", "copy"])
            .args(["-bsf:v:0", &format!("noise=drop='gte(n,{})'", lenses[0])])
            .args(["-bsf:v:1", &format!("noise=drop='gte(n,{})'", lenses[1])])
            .arg(&short)
            .status()
            .unwrap();
        assert!(status.success());
        add_camera_data(&short, &first, 0..6503, 0..26, 0, &[]);
        let start = dir.join("start.insv");
        add_camera_data(
            &dir.join("part1.mp4"),
            &start,
            5201..10_000,
            30..60,
            30,
            &[],
        );
        std::fs::rename(&start, &second).unwrap();
        // To the end, the length of the sound would decide if the last picture comes two times.
        let (error, frames) = stitch(&second, &["--end", "1.834", first.to_str().unwrap()]);
        assert_eq!((error, frames.len()), (None, 56), "{lenses:?}");
        let tone = tone_start(&input);
        assert!((tone - 26.0 / 30.0).abs() < 0.03, "{lenses:?}: {tone}");
        // No hole in the sound: a packet has 21 ms.
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "a:0"])
            .args(["-show_entries", "packet=pts_time", "-of", "csv=p=0"])
            .arg(input.with_file_name("out.mp4"))
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let times: Vec<f64> = text
            .lines()
            .filter_map(|line| line.trim_matches([',', ' ']).parse().ok())
            .collect();
        assert!(times.len() > 80, "{text}");
        assert!(times.windows(2).all(|t| t[1] - t[0] < 0.045), "{text}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_damaged_part_does_not_move_the_frames_of_the_next_part() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("split-damage", ["setpts=N*1000"; 2], |_| true);
    let (_, want) = whole(&input);
    for damaged in 0..2 {
        let parts = split(&input);
        damage(&parts[damaged], 0, 13..18, false);
        let (error, frames) = stitch(&parts[1], &["--end", "1.967", parts[0].to_str().unwrap()]);
        let error = error.expect("exit code 0");
        let frame: usize = error
            .split("damaged after frame ")
            .nth(1)
            .and_then(|text| text.split_whitespace().next()?.parse().ok())
            .unwrap_or_else(|| panic!("{error}"));
        assert!(
            (30 * damaged..=30 * damaged + 13).contains(&frame),
            "{error}"
        );
        assert_eq!(frames.len(), FRAMES);
        for n in (0..FRAMES).filter(|n| !(10..20).contains(&(n - n / 30 * 30)) || n / 30 != damaged)
        {
            assert!(frames[n] == want[n], "part {damaged}: frame {n}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn files_that_are_not_the_parts_of_one_recording_are_refused_and_a_part_names_the_next_one() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("not-parts", ["setpts=N*1000"; 2], |_| true);
    let [first, second] = split(&input);
    let path = |file: &Path| file.to_str().unwrap().to_string();
    // The wrong order, the same file two times, and no output file.
    for (inputs, message) in [
        ([&second, &first], "is not the next part"),
        ([&first, &first], "is not the next part"),
    ] {
        let (error, _) = stitch(inputs[1], &[&path(inputs[0])]);
        let error = error.expect("exit code 0");
        assert!(error.contains(message), "{error}");
    }
    // The next part, but with smaller pictures.
    let small = dir.join("small.mp4");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(dir.join("part1.mp4"))
        .args(["-map", "0", "-filter:v", "scale=64:64"])
        .args(["-c:v", "libx264", "-c:a", "copy"])
        .arg(&small)
        .status()
        .unwrap();
    assert!(status.success());
    let other = dir.join("small.insv");
    add_camera_data(&small, &other, 5201..10_000, 25..60, 30, &[]);
    let (error, _) = stitch(&other, &[&path(&first)]);
    let error = error.expect("exit code 0");
    assert!(error.contains("different picture size"), "{error}");
    let run = Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .args(["video", &path(&first), &path(&second)])
        .output()
        .unwrap();
    assert!(!run.status.success());
    let error = String::from_utf8_lossy(&run.stderr);
    assert!(error.contains("extension of a camera file"), "{error}");
    let (run, _) = stitch_on("off", &first, &["--no-denoise", "--end", "0.1"]);
    let text = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{text}");
    assert!(text.contains(&path(&second)), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn frames_that_are_missing_in_a_part_do_not_move_the_frames_of_the_next_part() {
    if no_ffmpeg() {
        return;
    }
    let gap = "setpts=N*1000,select='not(between(n,10,19))'";
    let (dir, input) = recording("part-gap", [gap; 2], |_| true);
    let (error, want) = whole(&input);
    assert_eq!((error, want.len()), (None, FRAMES));
    let [first, second] = split(&input);
    let (error, frames) = stitch(&second, &["--end", "1.967", first.to_str().unwrap()]);
    assert_eq!((error, frames.len()), (None, FRAMES));
    for (n, frame) in frames.iter().enumerate() {
        assert!(*frame == want[n], "frame {n}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_sound_has_no_hole_when_that_of_the_next_part_starts_later_than_its_picture() {
    if no_ffmpeg() {
        return;
    }
    let (dir, input) = recording("late-sound", ["setpts=N*1000"; 2], |_| true);
    let [first, second] = split(&input);
    let (part, late) = (dir.join("part1.mp4"), dir.join("late.mp4"));
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&part)
        .args(["-itsoffset", "0.06", "-i"])
        .arg(&part)
        .args(["-map", "0:v", "-map", "1:a", "-c", "copy"])
        .arg(&late)
        .status()
        .unwrap();
    assert!(status.success());
    add_camera_data(&late, &second, 5201..10_000, 25..60, 30, &[]);
    let (error, _) = stitch(&second, &["--end", "1.967", first.to_str().unwrap()]);
    assert_eq!(error, None);
    // A packet of AAC has 21 ms: a longer step is a hole.
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a"])
        .args(["-show_entries", "packet=pts_time", "-of", "csv=p=0"])
        .arg(input.with_file_name("out.mp4"))
        .output()
        .unwrap();
    let times: Vec<f64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| line.trim().trim_end_matches(',').parse().unwrap())
        .collect();
    let steps = times.windows(2).map(|pair| pair[1] - pair[0]);
    let longest = steps.fold(0.0, f64::max);
    assert!((0.02..0.03).contains(&longest), "{longest} s");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_video_stitcher_of_the_library_gives_the_frames_of_the_program() {
    use insta360_stitch::{GpuMode, Recording, RecordingOptions, RecordingPart};
    use insta360_stitch::{VideoStitcher, VideoStitcherOptions};
    if no_ffmpeg() {
        return;
    }
    // The sensor reads its rows in 20 ms: each lens has more rotations for a frame.
    let sweep = [trailer::field_f64(25, 20.0)];
    let encoder = ["libx264", "-qp", "0"];
    let streams = ["setpts=N*1000,hue=h=20", "setpts=N*1000"];
    let (dir, input) = recording_of(&encoder, "library", streams, |_| true, &sweep);
    let raw = |file: &Path, options: &[&str], bytes: usize| -> Vec<Vec<u8>> {
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(["-v", "error", "-i"]).arg(file).args(options);
        ffmpeg.args(["-f", "rawvideo", "-pix_fmt", "yuvj420p", "pipe:1"]);
        let bytes_of_all = ffmpeg.output().unwrap().stdout;
        bytes_of_all.chunks(bytes).map(<[u8]>::to_vec).collect()
    };
    let (run, _) = stitch_on(
        "off",
        &input,
        &["--no-denoise", "--start", "0.2", "--end", "0.4"],
    );
    assert!(run.status.success());
    let program = raw(
        &input.with_file_name("out.mp4"),
        &["-map", "0:v"],
        OUT * 3 / 2,
    );

    // The frame rate and the number of frames come from the file.
    let part = RecordingPart::open(&input, None::<&str>, None).unwrap();
    let range = RecordingOptions {
        start: Some(0.2),
        end: Some(0.4),
        ..Default::default()
    };
    let recording = Recording::open(&mut [part], None, &range).unwrap();
    let options = VideoStitcherOptions {
        gpu: GpuMode::Off,
        ..Default::default()
    };
    let frames = recording
        .stitcher
        .frame_stitcher(SIZE, &Default::default())
        .unwrap();
    let mut video = VideoStitcher::new(frames, recording.rotations, &options);
    let lenses = "[0:v:1][0:v:0]vstack,format=yuvj420p";
    let pictures = raw(
        &input,
        &["-filter_complex", lenses],
        video.frames().input_frame_bytes(),
    );
    let mut library = Vec::new();
    for picture in &pictures[recording.first..][..program.len()] {
        library.extend(video.push(picture.clone()).unwrap());
    }
    while let Some(last) = video.finish().unwrap() {
        library.push(last);
    }
    assert_eq!((recording.first, library.len()), (6, 7));
    assert!(library == program);
    std::fs::remove_dir_all(&dir).unwrap();
}
