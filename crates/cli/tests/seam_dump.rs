//! Runs `seam-dump` with a real ffmpeg. The tests do nothing when ffmpeg is not on the PATH.
#![cfg(feature = "seam-dump")]

use std::path::Path;
use std::process::{Command, Output};

mod common;
use common::{has, synthetic_insv, synthetic_insv_of};

fn seam_dump(input: &Path, out: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_insta360-stitch"))
        .arg("seam-dump")
        .args(extra)
        .arg(input)
        .arg(out)
        .output()
        .unwrap()
}

/// The type, the shape and the count of data bytes of a .npy file (format version 1.0).
fn npy(path: &Path) -> (String, Vec<usize>, usize) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..8], b"\x93NUMPY\x01\x00", "{}", path.display());
    let length = usize::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    // NumPy aligns the data to 64 bytes.
    assert_eq!((10 + length) % 64, 0);
    let header = std::str::from_utf8(&bytes[10..10 + length]).unwrap();
    assert!(
        header.ends_with('\n') && header.contains("'fortran_order': False"),
        "{header}"
    );
    let field = |name: &str, end: char| {
        let start = header.find(name).unwrap() + name.len();
        header[start..start + header[start..].find(end).unwrap()].to_string()
    };
    let shape = field("'shape': (", ')')
        .split(',')
        .filter(|n| !n.trim().is_empty())
        .map(|n| n.trim().parse().unwrap())
        .collect();
    (field("'descr': '", '\''), shape, bytes.len() - 10 - length)
}

#[test]
fn seam_dump_writes_the_arrays_of_each_selected_frame() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("seam-dump", false);
    let out = dir.join("out");
    let result = seam_dump(
        &input,
        &out,
        &["--every", "2", "--belts-every", "2", "--flows"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let array = |name: &str| npy(&out.join(name));
    let bytes = |shape: &[usize]| shape.iter().product::<usize>();
    for (name, descr, shape, size) in [
        ("inputs.npy", "|u1", vec![3, 2, 544, 64], 1),
        ("masks.npy", "|u1", vec![2, 544, 64], 1),
        ("belt_masks.npy", "|u1", vec![2, 1080, 60], 1),
        ("belts.npy", "|u1", vec![2, 2, 3240, 180], 1),
        ("flows.npy", "<f4", vec![3, 4, 1080, 60], 4),
    ] {
        assert_eq!(
            array(name),
            (descr.to_string(), shape.clone(), size * bytes(&shape)),
            "{name}"
        );
    }
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["clip"], "in.insv");
    assert_eq!(meta["lens_size"], 64);
    assert_eq!(meta["fps"], 30.0);
    assert_eq!(meta["frames"], serde_json::json!([0, 2, 4]));
    assert_eq!(meta["belt_frames"], serde_json::json!([0, 4]));
    assert_eq!(meta["guard"], false);
    assert_eq!(meta["flow_source"], "dis");
    assert!(meta["flow_ms"].as_f64().unwrap() > 0.0);
    assert!(!dir.join("out.tmp").exists());
    // The strips of the two lenses of a frame are not equal, and the frames are not equal.
    let inputs = std::fs::read(out.join("inputs.npy")).unwrap();
    let strip = |k: usize| &inputs[128 + k * 544 * 64..][..544 * 64];
    assert_ne!(strip(0), strip(1));
    assert_ne!(strip(0), strip(2));

    // Without the options: no belts, no flows, and a folder that exists is not replaced.
    let plain = dir.join("plain");
    assert!(seam_dump(&input, &plain, &[]).status.success());
    assert!(!plain.join("belts.npy").exists() && !plain.join("flows.npy").exists());
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(plain.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["frames"], serde_json::json!([0, 5]));
    assert!(meta["flow_source"].is_null() && meta["flow_ms"].is_null());
    let again = seam_dump(&input, &plain, &[]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("exists"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn seam_dump_counts_the_frames_that_the_decoder_gave() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("seam-dump-count", false);
    let out = dir.join("out");
    let result = seam_dump(&input, &out, &["--limit", "400", "--every", "1"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let (_, shape, data) = npy(&out.join("inputs.npy"));
    assert_eq!(shape, [6, 2, 544, 64]);
    assert_eq!(data, 6 * 2 * 544 * 64);
    // A limit stops the dump, and a time range moves its start.
    let limited = dir.join("limited");
    let args = ["--limit", "2", "--every", "2", "--start", "0.1"];
    assert!(seam_dump(&input, &limited, &args).status.success());
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(limited.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["frames"], serde_json::json!([3, 5]));
    assert_eq!(npy(&limited.join("inputs.npy")).1[0], 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn seam_dump_stops_before_it_writes_when_the_clip_has_no_square_lens_streams() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    // The band streams of a Bullet Time clip are not square: the strips of the dump are for a full lens image.
    let (dir, input) = synthetic_insv_of("seam-dump-band", false, "64x32");
    let out = dir.join("out");
    let result = seam_dump(&input, &out, &["--flows"]);
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("square lens streams"), "{error}");
    assert!(!out.exists() && !dir.join("out.tmp").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A decoder for `--ffmpeg`: the real ffmpeg, but its output ends after 3 frames, as for a file that is shorter
/// than its header tells. With `status`, it then exits with that status.
#[cfg(unix)]
fn short_decoder(dir: &Path, status: Option<i32>) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let exit = status.map_or("exit $?".to_string(), |status| format!("exit {status}"));
    let lines = [
        "#!/bin/sh",
        "n=$#",
        "for a in \"$@\"; do",
        // Directly before the output: the last -frames:v counts, and the CLI gives its own.
        "  [ \"$a\" = \"pipe:1\" ] && set -- \"$@\" -frames:v 3",
        "  set -- \"$@\" \"$a\"",
        "done",
        "shift \"$n\"",
        "ffmpeg \"$@\"",
        &exit,
        "",
    ];
    let path = dir.join("short-ffmpeg");
    std::fs::write(&path, lines.join("\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn seam_dump_writes_the_true_count_when_the_decoder_ends_early() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    let (dir, input) = synthetic_insv("seam-dump-early-end", false);
    let decoder = short_decoder(&dir, None);
    let out = dir.join("out");
    let args = ["--ffmpeg", decoder.to_str().unwrap(), "--every", "1"];
    let result = seam_dump(&input, &out, &args);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    // The header of the file tells 6 frames. The arrays and the list have the 3 that came.
    let (_, shape, data) = npy(&out.join("inputs.npy"));
    assert_eq!(shape, [3, 2, 544, 64]);
    assert_eq!(data, 3 * 2 * 544 * 64);
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["frames"], serde_json::json!([0, 1, 2]));
    assert!(
        stderr.contains("the decoder gave 3 of 6 frames"),
        "{stderr}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn seam_dump_fails_when_the_decoder_fails() {
    if !has("ffmpeg") || !has("ffprobe") {
        eprintln!("no ffmpeg: the test did not run");
        return;
    }
    // The system stops a decoder for lack of memory with signal 9. A dump of the frames before that is not
    // the dump of the clip.
    let (dir, input) = synthetic_insv("seam-dump-decoder-fails", false);
    let decoder = short_decoder(&dir, Some(9));
    let out = dir.join("out");
    let result = seam_dump(&input, &out, &["--ffmpeg", decoder.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(
        stderr.contains("the ffmpeg decoder exited with"),
        "{stderr}"
    );
    assert!(!out.exists() && !dir.join("out.tmp").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
