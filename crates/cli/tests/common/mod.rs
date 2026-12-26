//! Helpers of the tests that run the program with a real ffmpeg.
// Each test file uses some of them.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../../../insta360-stitch/tests/common/mod.rs"]
pub mod trailer;
use trailer::skipped;

/// Whether `tool` is on the PATH. A test that does not have its tool does not run (see `skipped`).
pub fn has(tool: &str) -> bool {
    let found = Command::new(tool)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !found {
        skipped("INSTA360_EXPECT_FFMPEG", format!("no {tool}"));
    }
    found
}

/// A synthetic .insv in a new folder `name`: two lens streams of 64x64, 6 frames, the trailer of the synthetic photo,
/// and with `audio` an audio stream: silence for the first half, then a tone.
pub fn synthetic_insv(name: &str, audio: bool) -> (PathBuf, PathBuf) {
    synthetic_insv_of(name, audio, "64x64")
}

/// As `synthetic_insv`, with lens streams of `size` (width x height).
pub fn synthetic_insv_of(name: &str, audio: bool, size: &str) -> (PathBuf, PathBuf) {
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
            &format!("testsrc=size={size}:rate=30:duration=0.2"),
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={size}:rate=30:duration=0.2"),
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
    let input = dir.join("in.insv");
    add_trailer(&lenses, &input);
    (dir, input)
}

/// Writes the video `lenses` with the trailer of the synthetic photo to `output`.
pub fn add_trailer(lenses: &Path, output: &Path) {
    let photo = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/synthetic_x5.insp"
    ))
    .unwrap();
    let tail = &photo[photo.len() - insta360_stitch::TAIL_LENGTH..];
    let length = insta360_stitch::trailer_length(tail, photo.len() as u64).unwrap() as usize;
    let mut insv = std::fs::read(lenses).unwrap();
    insv.extend_from_slice(&photo[photo.len() - length..]);
    std::fs::write(output, insv).unwrap();
}

/// Adds the bytes `fields` to the metadata of a file of `add_trailer`. The metadata is the last record: its length is
/// before the 72 bytes at the end of the file.
pub fn add_metadata(file: &Path, fields: &[u8]) {
    let mut insv = std::fs::read(file).unwrap();
    let end = insv.len();
    for at in [end - 76, end - 40] {
        let bytes: &mut [u8; 4] = (&mut insv[at..at + 4]).try_into().unwrap();
        *bytes = (u32::from_le_bytes(*bytes) + fields.len() as u32).to_le_bytes();
    }
    insv.splice(end - 78..end - 78, fields.iter().copied());
    std::fs::write(file, insv).unwrap();
}
