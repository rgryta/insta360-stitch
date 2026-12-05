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

#[test]
fn a_video_stitches_with_ffmpeg_and_keeps_its_filters_with_a_filter_of_the_user() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let dir = std::env::temp_dir().join(format!("insta360-stitch-video-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Two lens streams of 64x64, 6 frames, and the trailer of the synthetic photo.
    let lenses = dir.join("lenses.mp4");
    let status = Command::new("ffmpeg")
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
        ])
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
