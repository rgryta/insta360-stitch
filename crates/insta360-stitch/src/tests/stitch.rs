use super::common::*;
use crate::clock::wall_clock_seconds;
use crate::lens::{blend_weight, output_direction};
use crate::math::{apply, qrotate, transpose, Vec3, IDENTITY};
use crate::orientation::{box_gravity_quats, butter2_lowpass, filtfilt2, GravityQuats};
use crate::trailer::read_imu;
use crate::*;
use std::io::Cursor;

fn degrees_between(a: &Vec3, b: &Vec3) -> f64 {
    let d = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]).clamp(-1.0, 1.0);
    d.acos().to_degrees()
}

/// A camera that turns at a constant rate. In the body frame, the gravity turns in the opposite direction.
fn turning_camera(n: usize) -> (Vec<f64>, Vec<Vec3>, Vec<Vec3>) {
    let w: Vec3 = [0.3, -0.5, 0.8];
    let angle = (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt();
    let g0: Vec3 = [0.2, -0.3, -0.93];
    let n0 = (g0[0] * g0[0] + g0[1] * g0[1] + g0[2] * g0[2]).sqrt();
    let ts: Vec<f64> = (0..n).map(|i| i as f64 * 0.001).collect();
    let acc = ts
        .iter()
        .map(|t| {
            let s = (angle * t / 2.0).sin() / angle;
            qrotate(
                &[-w[0] * s, -w[1] * s, -w[2] * s, (angle * t / 2.0).cos()],
                &[g0[0] / n0, g0[1] / n0, g0[2] / n0],
            )
        })
        .collect();
    (ts, acc, vec![w; n])
}

#[test]
fn filtfilt_keeps_a_constant_and_matches_scipy() {
    let filter = butter2_lowpass(0.02, 1000.0);
    let constant = filtfilt2(&filter, &[0.3; 5000]);
    assert!(constant.iter().all(|v| (v - 0.3).abs() < 1e-6));
    // The reference values come from scipy.signal.filtfilt(..., padtype='odd', padlen=6) on linspace(-1, 1, 5000).
    let ramp: Vec<f64> = (0..5000).map(|i| -1.0 + 2.0 * i as f64 / 4999.0).collect();
    let out = filtfilt2(&filter, &ramp);
    for (i, expected) in [(0, -0.906286), (2500, -0.898521), (4999, -0.896801)] {
        assert!((out[i] - expected).abs() < 5e-6, "{i}: {}", out[i]);
    }
}

#[test]
fn levels_a_turning_camera_to_its_measured_gravity() {
    let (ts, acc, gyr) = turning_camera(12_000);
    let GravityQuats { quats, .. } = box_gravity_quats(&ts, &acc, &gyr).unwrap();
    for k in [0, 4000, 11_999] {
        let up = qrotate(&quats[k], &[0.0, 0.0, 1.0]);
        assert!(degrees_between(&up, &[-acc[k][0], -acc[k][1], -acc[k][2]]) < 0.05);
    }
}

#[test]
fn levels_a_stream_shorter_than_the_gravity_box_with_the_mean_of_all_samples() {
    // 5 s of a still camera: the gravity moves after 1 s. As Insta360, all orientations get the mean gravity.
    let ts: Vec<f64> = (0..5000).map(|i| i as f64 * 0.001).collect();
    let acc: Vec<Vec3> = (0..5000)
        .map(|i| {
            if i < 1000 {
                [0.0, 0.0, -1.0]
            } else {
                [0.25, 0.0, -1.0]
            }
        })
        .collect();
    let GravityQuats { quats, .. } = box_gravity_quats(&ts, &acc, &[[0.0; 3]; 5000]).unwrap();
    let up = [-0.2, 0.0, 1.0];
    for k in [0, 999, 4999] {
        let want: Vec3 = std::array::from_fn(|i| up[i] / (1.04f64).sqrt());
        let got = qrotate(&quats[k], &[0.0, 0.0, 1.0]);
        assert!(degrees_between(&got, &want) < 1e-4, "{k}: {got:?}");
    }
    // The turning camera: the mean gravity in the frame of the first sample is the gravity of that frame.
    let (ts, acc, gyr) = turning_camera(5000);
    let GravityQuats { quats, .. } = box_gravity_quats(&ts, &acc, &gyr).unwrap();
    for k in [0, 4999] {
        let up = qrotate(&quats[k], &[0.0, 0.0, 1.0]);
        assert!(degrees_between(&up, &[-acc[k][0], -acc[k][1], -acc[k][2]]) < 0.05);
    }
}

#[test]
fn parses_calibration_ranges_clock_and_imu() {
    let ranges = [field_varint(1, 32), field_varint(2, 2000)].concat();
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(7, 20_260_821_105_307),
            field_varint(24, 1_000_000),
            field_varint(36, 1_794_523_050_060),
            field_bytes(65, &ranges),
        ]),
    ]);
    let t = parse_trailer(&bytes).unwrap();
    assert_eq!(t.offset[15], 1137.0);
    assert_eq!(t.local_time.as_deref(), Some("20260821105307"));
    assert_eq!(t.gps_start_ms, Some(1_794_523_050_060));
    assert_eq!(
        (t.first_frame_us, t.acc_range, t.gyro_range),
        (Some(1_000_000.0), 32.0, 2000.0)
    );
    assert_eq!(t.imu.as_ref().unwrap().ts, vec![1_000_000.0, 1_001_000.0]);

    // Two samples are not sufficient for the gravity window. The function uses the first sample and gives a proper rotation.
    let r = orientation(&t).unwrap();
    let det = r[0][0] * (r[1][1] * r[2][2] - r[1][2] * r[2][1])
        - r[0][1] * (r[1][0] * r[2][2] - r[1][2] * r[2][0])
        + r[0][2] * (r[1][0] * r[2][1] - r[1][1] * r[2][0]);
    assert!((det - 1.0).abs() < 1e-9);
    let mut without_imu = t.clone();
    without_imu.imu = None;
    assert!(matches!(
        orientation(&without_imu),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn finds_video_records_through_the_directory_table() {
    let meta = field_bytes(5, OFFSET.as_bytes());
    let imu = imu_samples(1, 1000, [0, 0, -1024], 0);
    let body = [record(0x101, &meta), record(0x300, &imu)].concat();
    let mut directory = Vec::new();
    for (id, size, offset) in [
        (0x1u16, meta.len() as u32, 0u32),
        (0x3, imu.len() as u32, meta.len() as u32 + 6),
    ] {
        directory.extend(id.to_le_bytes());
        directory.extend(size.to_le_bytes());
        directory.extend(offset.to_le_bytes());
    }
    let t = parse_trailer(&trailer(&[body, record(0x0, &directory)])).unwrap();
    assert_eq!(t.offset[15], 1137.0);
    assert_eq!(t.imu.unwrap().len(), 1);
}

#[test]
fn reads_the_nv12_preview_only_on_request() {
    let rgb = |nv12: [u8; 6]| {
        let mut header = Vec::new();
        for value in [1u32, 46, 1, 0, 2, 2] {
            header.extend(value.to_le_bytes());
        }
        header.resize(40, 0);
        let preview = [header, nv12.to_vec()].concat();
        let bytes = trailer(&[
            record(0x200, &preview),
            metadata(&[field_bytes(5, OFFSET.as_bytes())]),
        ]);
        let t = parse_trailer(&bytes).unwrap();
        assert_eq!(t.preview_size(), Some((2, 2)));
        preview_rgb(&read_preview(&mut Cursor::new(&bytes), &t).unwrap())
    };
    // A 2x2 image: black, white, mid gray, mid gray, with one neutral chroma pair.
    assert_eq!(
        rgb([16, 235, 126, 126, 128, 128]),
        vec![0, 0, 0, 255, 255, 255, 128, 128, 128, 128, 128, 128]
    );
    // The red of BT.601: the U value comes first in the chroma pair.
    assert_eq!(rgb([81, 81, 81, 81, 90, 240]), [254, 0, 0].repeat(4));
}

#[test]
fn ignores_a_preview_larger_than_8192_pixels() {
    // A consistent header and record, 8194 x 2: a crafted file could make the preview as large as itself.
    let mut header = Vec::new();
    for value in [1u32, 40 + 8194 * 2 * 3 / 2, 1, 0, 8194, 2] {
        header.extend(value.to_le_bytes());
    }
    header.resize(40, 0);
    let preview = [header, vec![128; 8194 * 2 * 3 / 2]].concat();
    let bytes = trailer(&[
        record(0x200, &preview),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    assert_eq!(parse_trailer(&bytes).unwrap().preview_size(), None);
}

#[test]
fn ignores_a_preview_with_an_odd_size() {
    // A 2x3 NV12 image has 9 bytes, but its last chroma row needs one more byte.
    let mut header = Vec::new();
    for value in [1u32, 49, 1, 0, 2, 3] {
        header.extend(value.to_le_bytes());
    }
    header.resize(40, 0);
    let preview = [header, vec![128; 9]].concat();
    let bytes = trailer(&[
        record(0x200, &preview),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    assert_eq!(parse_trailer(&bytes).unwrap().preview_size(), None);
}

#[test]
fn trusts_the_trailer_length_only_behind_the_magic() {
    let mut tail = vec![0u8; 78];
    tail[38..42].copy_from_slice(&150u32.to_le_bytes());
    assert!(matches!(
        trailer_length(&tail, 200),
        Err(Error::Unsupported(_))
    ));
    tail[46..].copy_from_slice(b"8db42d694ccc418790edff439fe026bf");
    assert_eq!(trailer_length(&tail, 200).unwrap(), 150);
    assert!(matches!(
        trailer_length(&tail, 100),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn a_file_without_a_trailer_is_unsupported_and_a_truncated_one_is_an_io_error() {
    assert!(matches!(
        parse_trailer(b"no trailer"),
        Err(Error::Unsupported(_))
    ));
    // The tail shows a trailer, but the source gives fewer bytes than the records need.
    let bytes = trailer(&[metadata(&[field_bytes(5, OFFSET.as_bytes())])]);
    struct Short(Cursor<Vec<u8>>);
    impl std::io::Read for Short {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(8); // Give a small number of bytes. Stop on large reads.
            if buf.len() > 100 {
                return Ok(0);
            }
            self.0.read(&mut buf[..n])
        }
    }
    impl std::io::Seek for Short {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.0.seek(pos)
        }
    }
    let mut padded = vec![0u8; 200];
    padded.extend(&bytes);
    assert!(matches!(
        read_trailer(&mut Short(Cursor::new(padded))),
        Err(Error::Io(_))
    ));
}

#[test]
fn refuses_a_zero_gravity_sample_instead_of_stitching_black() {
    let bytes = trailer(&[
        record(0x300, &imu_samples(1, 1000, [0, 0, 0], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    assert!(matches!(
        orientation(&parse_trailer(&bytes).unwrap()),
        Err(Error::Unsupported(_))
    ));
}

fn lens_fov(offset_state: u64) -> Result<f64> {
    let bytes = trailer(&[metadata(&[
        field_bytes(5, OFFSET.as_bytes()),
        field_varint(68, offset_state),
    ])]);
    LensModel::new(&parse_trailer(&bytes).unwrap(), 1000, IDENTITY).map(|m| m.half_fov)
}

#[test]
fn picks_the_lens_fov_from_the_lens_guard_and_refuses_unmeasured_accessories() {
    assert_eq!(lens_fov(0).unwrap(), 100.0);
    assert_eq!(lens_fov(5).unwrap(), 97.5);
    assert!(
        matches!(lens_fov(4), Err(Error::Unsupported(reason)) if reason.contains("offset state 4"))
    );
}

#[test]
fn refuses_a_calibration_that_would_stitch_black() {
    let bytes = trailer(&[metadata(&[field_bytes(
        5,
        OFFSET.replace("_10752_", "_0_").as_bytes(),
    )])]);
    assert!(matches!(
        LensModel::new(&parse_trailer(&bytes).unwrap(), 1000, IDENTITY),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn decodes_the_imu_only_up_to_two_minutes_past_the_first_frame() {
    let ranges = field_varint(1, 32);
    let meta = metadata(&[
        field_bytes(5, OFFSET.as_bytes()),
        field_varint(24, 2_000_000),
        field_bytes(65, &ranges),
    ]);
    // The samples are at 100 Hz from 1 s to 123 s. Then the camera turns on its side.
    // These last samples are after the window. Thus, they must not change the result.
    let kept = imu_samples(12_200, 10_000, [0, 0, -1024], 1_000_000);
    let past = imu_samples(800, 10_000, [1024, 0, 0], 1_000_000 + 12_200 * 10_000);
    let full = parse_trailer(&trailer(&[
        record(0x300, &[kept.clone(), past].concat()),
        meta.clone(),
    ]))
    .unwrap();
    let cut = parse_trailer(&trailer(&[record(0x300, &kept), meta])).unwrap();
    assert!(*full.imu.as_ref().unwrap().ts.last().unwrap() <= 2_000_000.0 + 120e6);
    assert_eq!(orientation(&full).unwrap(), orientation(&cut).unwrap());
}

#[test]
fn gives_each_pixel_to_the_lens_that_can_see_it() {
    assert_eq!(blend_weight(true, true, 0.25), 0.25);
    assert_eq!(blend_weight(true, false, 0.0), 1.0);
    assert_eq!(blend_weight(false, true, 1.0), 0.0);
    assert_eq!(blend_weight(false, false, 0.5), 0.0);
}

#[test]
fn a_lens_centre_far_outside_the_crop_gives_black_and_not_an_overflow() {
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    let t = parse_trailer(&bytes).unwrap();
    let (width, height) = (64, 32);
    let pixels = vec![200u8; width * height * 3];
    let source = Image {
        width,
        height,
        channels: 3,
        data: &pixels,
    };
    let mut model = LensModel::new(&t, height, orientation(&t).unwrap()).unwrap();
    // A crafted calibration can hold any finite value.
    model.lenses[0].cx = 1e25;
    stitch_photo(&source, &model).unwrap();
}

#[test]
fn a_band_matches_the_whole_image_stitch() {
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    let t = parse_trailer(&bytes).unwrap();
    let (width, height) = (64, 32);
    let pixels: Vec<u8> = (0..width * height * 3)
        .map(|i| (i * 7 % 251) as u8)
        .collect();
    let source = Image {
        width,
        height,
        channels: 3,
        data: &pixels,
    };
    let model = LensModel::new(&t, height, orientation(&t).unwrap()).unwrap();
    let whole = stitch_photo(&source, &model).unwrap();
    // A band in the middle gives the same rows as the full stitch.
    let row_len = width * 3;
    let mut band = vec![0u8; 7 * row_len];
    let seam = PhotoSeam::new(&source, &model).unwrap();
    stitch_photo_band(&source, &model, &seam, 10, &mut band).unwrap();
    assert_eq!(band, whole[10 * row_len..17 * row_len]);
    // A band that goes past the last row is an error.
    assert!(matches!(
        stitch_photo_band(&source, &model, &seam, 30, &mut band),
        Err(Error::InvalidArgument(_))
    ));
    // A buffer of the wrong size is a caller error. An empty image is not a photo.
    let short = Image {
        width,
        height,
        channels: 3,
        data: &pixels[..10],
    };
    assert!(matches!(
        stitch_photo(&short, &model),
        Err(Error::InvalidArgument(_))
    ));
    let empty = Image {
        width: 0,
        height: 0,
        channels: 3,
        data: &[],
    };
    assert!(matches!(
        stitch_photo(&empty, &model),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        stitch_photo(
            &Image {
                width: 3,
                height: 3,
                channels: 3,
                data: &[0; 27]
            },
            &model
        ),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn the_stitcher_keeps_the_seam_of_a_photo_only_for_that_photo() {
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    let (width, height) = (64, 32);
    let photo = |seed: usize| -> Vec<u8> {
        (0..width * height * 3)
            .map(|i| ((i * 7 + seed * 13) % 251) as u8)
            .collect()
    };
    let (a, b) = (photo(0), photo(1));
    fn image(data: &[u8]) -> Image<'_> {
        Image {
            width: 64,
            height: 32,
            channels: 3,
            data,
        }
    }
    let stitcher = Stitcher::new(parse_trailer(&bytes).unwrap());
    let model = stitcher.model(height).unwrap();
    let want_a = stitch_photo(&image(&a), &model).unwrap();
    let want_b = stitch_photo(&image(&b), &model).unwrap();
    let row_len = width * 3;
    // The first call makes the seam of photo a; the band uses it. Photo b must not use the seam of photo a.
    assert_eq!(stitcher.photo(&image(&a), None).unwrap(), want_a);
    assert_eq!(
        stitcher.photo(&image(&a), Some((10, 7))).unwrap(),
        want_a[10 * row_len..17 * row_len]
    );
    assert_eq!(
        stitcher.photo(&image(&b), Some((10, 7))).unwrap(),
        want_b[10 * row_len..17 * row_len]
    );
}

/// A rayon worker that waits for rayon work takes other jobs of its pool, thus also the next band of the photo. This
/// band must not wait for a seam that the same worker calculates.
#[cfg(feature = "parallel")]
#[test]
fn bands_in_a_rayon_pool_do_not_hang() {
    // Only a photo with the v6 calibration has a seam flow, which uses rayon.
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_bytes(111, OFFSET_V6.as_bytes()),
        ]),
    ]);
    let (width, height) = (64, 32);
    let data: Vec<u8> = (0..width * height * 3)
        .map(|i| ((i * 13) % 251) as u8)
        .collect();
    let (done, wait) = std::sync::mpsc::channel();
    // On its own thread: a hang is then a failure, not a test that does not end.
    std::thread::spawn(move || {
        let image = Image {
            width,
            height,
            channels: 3,
            data: &data,
        };
        let new = || Stitcher::new(parse_trailer(&bytes).unwrap());
        let start = std::time::Instant::now();
        let whole = stitch_photo(&image, &new().model(height).unwrap()).unwrap();
        let time = start.elapsed();
        // The hang needs a second worker that becomes free during the rayon work of the seam (the second half), while
        // bands wait in the queue of the pool.
        for tenths in [6, 7, 8, 9] {
            let stitcher = new();
            let mut out = vec![0; data.len()];
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(2)
                .build()
                .unwrap();
            pool.in_place_scope(|scope| {
                scope.spawn(|_| std::thread::sleep(time * tenths / 10));
                for (i, band) in out.chunks_mut(8 * width * 3).enumerate() {
                    let (stitcher, image) = (&stitcher, &image);
                    scope.spawn(move |_| stitcher.photo_into(image, i * 8, band).unwrap());
                }
            });
            done.send(out == whole).unwrap();
        }
    });
    for n in 0..4 {
        let same = wait.recv_timeout(std::time::Duration::from_secs(60));
        assert_eq!(same, Ok(true), "try {n}");
    }
}

#[test]
fn a_full_photo_does_not_use_the_seam_of_an_earlier_band() {
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    let (width, height) = (1024, 512);
    let a: Vec<u8> = (0..width * height * 3)
        .map(|i| ((i * 7) % 251) as u8)
        .collect();
    // Photo c has the bytes of a where the seam cache reads its fingerprint (one byte in each 24) and other
    // bytes elsewhere: the cache cannot tell c from a.
    let c: Vec<u8> = a
        .iter()
        .enumerate()
        .map(|(i, &v)| if i % 24 == 0 { v } else { 255 - v })
        .collect();
    let image = |data| Image {
        width,
        height,
        channels: 3,
        data,
    };
    let stitcher = Stitcher::new(parse_trailer(&bytes).unwrap());
    let want_c = stitch_photo(&image(&c), &stitcher.model(height).unwrap()).unwrap();
    stitcher.photo(&image(&a), Some((10, 7))).unwrap();
    let got = stitcher.photo(&image(&c), None).unwrap();
    // A full photo on the GPU is within 2 levels of the processor. A wrong seam gives much more.
    let tolerance = if on_gpu(&stitcher) { 2 } else { 0 };
    assert!(got.len() == want_c.len());
    assert!(got
        .iter()
        .zip(&want_c)
        .all(|(g, w)| g.abs_diff(*w) <= tolerance));
}

fn on_gpu(stitcher: &Stitcher) -> bool {
    stitcher.photo_gpu().is_some_and(|device| device.is_ok())
}

#[test]
fn a_full_photo_tells_the_gpu_or_the_reason_and_its_bands_are_the_same() {
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    let (width, height) = (512, 256);
    let data: Vec<u8> = (0..width * height * 3)
        .map(|i| ((i * 13) % 251) as u8)
        .collect();
    let image = Image {
        width,
        height,
        channels: 3,
        data: &data,
    };
    let stitcher = Stitcher::new(parse_trailer(&bytes).unwrap());
    // A band that is not all rows is stitched on the processor: it does not tell.
    stitcher.photo(&image, Some((10, 7))).unwrap();
    assert!(stitcher.photo_gpu().is_none());
    let whole = stitcher.photo(&image, None).unwrap();
    let device = stitcher.photo_gpu().expect("the GPU or the reason");
    eprintln!("photo GPU: {device:?}");
    // The bands of photo_bands (100 + 100 + 56 rows) give the bytes of the full photo, on the same device.
    let mut banded = Vec::new();
    stitcher
        .photo_bands(&image, 100, |first, band| {
            assert_eq!(first * width * 3, banded.len());
            banded.extend_from_slice(band);
            Ok::<(), crate::Error>(())
        })
        .unwrap();
    assert!(banded == whole);
    assert_eq!(stitcher.photo_gpu(), Some(device));
}

#[test]
fn a_full_photo_with_the_gpu_off_is_on_the_processor() {
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    let (width, height) = (512, 256);
    let data: Vec<u8> = (0..width * height * 3)
        .map(|i| ((i * 13) % 251) as u8)
        .collect();
    let image = Image {
        width,
        height,
        channels: 3,
        data: &data,
    };
    let off = Stitcher::new(parse_trailer(&bytes).unwrap()).with_gpu(GpuMode::Off);
    let whole = off.photo(&image, None).unwrap();
    assert_eq!(
        off.photo_gpu(),
        Some(Err("the GPU is off (gpu option)".to_string()))
    );
    // The level of another photo keeps the mode.
    let reference = parse_trailer(&bytes).unwrap();
    let levelled = Stitcher::new(parse_trailer(&bytes).unwrap())
        .with_gpu(GpuMode::Off)
        .with_level_of(&reference);
    levelled.photo(&image, None).unwrap();
    assert_eq!(
        levelled.photo_gpu(),
        Some(Err("the GPU is off (gpu option)".to_string()))
    );
    // The processor gives the same bytes as two bands, which are not all rows: thus on the processor.
    let mut bands = off.photo(&image, Some((0, 100))).unwrap();
    bands.extend(off.photo(&image, Some((100, height - 100))).unwrap());
    assert!(whole == bands);
}

#[test]
fn the_gpu_mode_is_auto_or_off() {
    assert_eq!("auto".parse::<GpuMode>().unwrap(), GpuMode::Auto);
    assert_eq!("off".parse::<GpuMode>().unwrap(), GpuMode::Off);
    assert!("on".parse::<GpuMode>().is_err());
    assert_eq!(
        "underwater".parse::<DiveCase>().unwrap(),
        DiveCase::Underwater
    );
    assert_eq!(
        "above-water".parse::<DiveCase>().unwrap(),
        DiveCase::AboveWater
    );
    assert!("above".parse::<DiveCase>().is_err());
    assert_eq!(GpuMode::default(), GpuMode::Auto);
}

#[test]
fn a_stitcher_can_take_the_level_from_the_trailer_of_another_photo() {
    let make = |gravity| {
        let bytes = trailer(&[
            record(0x300, &imu_samples(2, 1000, gravity, 1_000_000)),
            metadata(&[field_bytes(5, OFFSET.as_bytes())]),
        ]);
        parse_trailer(&bytes).unwrap()
    };
    let (height, width) = (32, 64);
    let pixels: Vec<u8> = (0..width * height * 3)
        .map(|i| (i * 7 % 251) as u8)
        .collect();
    let source = Image {
        width,
        height,
        channels: 3,
        data: &pixels,
    };
    let stitch = |stitcher: &Stitcher| stitcher.photo(&source, None).unwrap();
    let upright = stitch(&Stitcher::new(make([0, 0, -1024])));
    let tilted = stitch(&Stitcher::new(make([300, 0, -1000])));
    assert_ne!(upright, tilted);
    // The own trailer gives the calibration, the reference gives the level.
    let borrowed = Stitcher::new(make([0, 0, -1024])).with_level_of(&make([300, 0, -1000]));
    assert_eq!(borrowed.unsupported_reason(), None);
    assert_eq!(stitch(&borrowed), tilted);
    // A reference with no IMU data gives no level: the photo cannot be stitched.
    let no_imu =
        parse_trailer(&trailer(&[metadata(&[field_bytes(5, OFFSET.as_bytes())])])).unwrap();
    let refused = Stitcher::new(make([0, 0, -1024])).with_level_of(&no_imu);
    assert!(refused.unsupported_reason().is_some());
}

#[test]
fn camera_clock_gives_a_zone_only_when_it_lands_on_one() {
    let utc = wall_clock_seconds("20260821025307").unwrap();
    assert_eq!(camera_utc_offset_minutes("20260821105307", utc), Some(480));
    assert_eq!(camera_utc_offset_minutes("20260821082307", utc), Some(330)); // UTC+5:30
    assert_eq!(camera_utc_offset_minutes("20260821050207", utc), None); // 9 minutes after UTC+2
    assert_eq!(camera_utc_offset_minutes("20260820125307", utc), None); // -14:00 is not a time zone
    assert_eq!(camera_utc_offset_minutes("20260821105307", i64::MIN), None); // no overflow
    assert_eq!(wall_clock_seconds("19700101000000"), Some(0));
    assert_eq!(wall_clock_seconds("2026082"), None);
}

#[test]
fn filtfilt_gives_back_a_signal_too_short_to_extend() {
    let filter = butter2_lowpass(0.02, 1000.0);
    assert_eq!(filtfilt2(&filter, &[1.0, 2.0, 3.0]), vec![1.0, 2.0, 3.0]);
}

#[test]
fn few_widely_spaced_samples_do_not_stop_the_levelling() {
    // 4 samples 40 s apart pass the window test (10 s / 40 s + 3 < 4), but the filter needs more than 6.
    let ts = [0.0, 40.0, 80.0, 120.0];
    let acc = [[0.0, 0.0, -1.0]; 4];
    assert!(box_gravity_quats(&ts, &acc, &[[0.0; 3]; 4]).is_none());
}

#[test]
fn zero_gravity_falls_back_instead_of_turning_the_image() {
    for n in [12_000, 5000] {
        let (ts, _, gyr) = turning_camera(n);
        assert!(box_gravity_quats(&ts, &vec![[0.0; 3]; n], &gyr).is_none());
    }
}

#[test]
fn refuses_a_trailer_with_too_many_records() {
    // 300 empty records, then the metadata: a real trailer has fewer than 20 records.
    let mut records: Vec<Vec<u8>> = (0..300).map(|_| record(0x7, &[])).collect();
    records.insert(0, metadata(&[field_bytes(5, OFFSET.as_bytes())]));
    assert!(matches!(
        parse_trailer(&trailer(&records)),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn a_first_frame_far_after_the_imu_start_does_not_decode_the_full_stream() {
    // The first frame says 1 hour, but the IMU starts at 1 s. The reader limits the delay to 1 minute.
    let meta = metadata(&[
        field_bytes(5, OFFSET.as_bytes()),
        field_varint(24, 3_600_000_000),
    ]);
    let imu = imu_samples(80_000, 10_000, [0, 0, -1024], 1_000_000); // 800 s at 100 Hz
    let t = parse_trailer(&trailer(&[record(0x300, &imu), meta])).unwrap();
    assert!(*t.imu.unwrap().ts.last().unwrap() <= 1_000_000.0 + 60e6 + 120e6);
}

#[test]
fn the_stitcher_checks_all_arguments_before_it_allocates() {
    let bytes = trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]);
    let stitcher = Stitcher::new(parse_trailer(&bytes).unwrap());
    assert_eq!(stitcher.unsupported_reason(), None);
    let (width, height) = (64, 32);
    let pixels: Vec<u8> = (0..width * height * 3)
        .map(|i| (i * 7 % 251) as u8)
        .collect();
    let source = Image {
        width,
        height,
        channels: 3,
        data: &pixels,
    };
    let whole = stitcher.photo(&source, None).unwrap();
    assert_eq!(
        whole,
        stitch_photo(&source, &stitcher.model(height).unwrap()).unwrap()
    );
    let band = stitcher.photo(&source, Some((10, 7))).unwrap();
    assert_eq!(band, whole[10 * width * 3..17 * width * 3]);
    for band in [(30, 7), (usize::MAX, 2), (1, usize::MAX)] {
        assert!(matches!(
            stitcher.photo(&source, Some(band)),
            Err(Error::InvalidArgument(_))
        ));
    }
    // Dimensions that do not agree with a small buffer: an error, not an allocation of rows * width * channels.
    let huge = Image {
        width: 1 << 40,
        height: 1 << 39,
        channels: 4,
        data: &pixels[..10],
    };
    assert!(matches!(
        stitcher.photo(&huge, Some((0, 1 << 39))),
        Err(Error::InvalidArgument(_))
    ));
    // width * height * channels wraps to 0, the length of an empty buffer.
    let wraps = Image {
        width: 1 << 63,
        height: 1 << 62,
        channels: 2,
        data: &[],
    };
    assert!(matches!(
        stitcher.photo(&wraps, None),
        Err(Error::InvalidArgument(_))
    ));
    let model = stitcher.model(height).unwrap();
    let seam = PhotoSeam::new(&source, &model).unwrap();
    let mut row = vec![0; width * 3];
    assert!(matches!(
        stitch_photo_band(&source, &model, &seam, usize::MAX, &mut row),
        Err(Error::InvalidArgument(_))
    ));
}

/// Values of the model of the first calibration (files without v6), which agreed with Insta360 Studio exports.
/// Each row: (output row, output column, [u0, v0, u1, v1], weight of lens 0). NaN is outside that lens.
type LensSample = (usize, usize, [f32; 4], f32);
const LENS_SAMPLES: [LensSample; 11] = [
    (
        8,
        31,
        [20.50506, 5.4909563, 43.336323, 6.195568],
        0.40504077,
    ),
    (8, 40, [22.594786, 8.121484, 43.59655, 2.9753523], 1.0),
    (8, 64, [32.423763, 11.085268, f32::NAN, f32::NAN], 1.0),
    (
        8,
        96,
        [43.89181, 5.5107875, 20.666086, 6.3322287],
        0.40504077,
    ),
    (
        32,
        31,
        [3.2752972, 32.549328, 60.18419, 32.423157],
        0.26571906,
    ),
    (32, 90, [55.559723, 32.439644, f32::NAN, f32::NAN], 1.0),
    (
        32,
        95,
        [60.186085, 32.612736, 3.241161, 32.644382],
        0.73428094,
    ),
    (32, 110, [f32::NAN, f32::NAN, 17.178373, 32.628265], 0.0),
    (56, 20, [f32::NAN, f32::NAN, 39.99178, 55.790222], 0.0),
    (56, 32, [21.994057, 58.071304, 42.628593, 58.830456], 1.0),
    (56, 90, [41.349243, 56.723038, 21.558067, 60.42439], 1.0),
];
/// The same, with the premium lens guard (offset state 5).
const GUARD_SAMPLES: [LensSample; 3] = [
    (
        8,
        31,
        [20.229656, 4.866656, 43.602318, 5.5891066],
        0.40504077,
    ),
    (32, 90, [56.113533, 32.452812, f32::NAN, f32::NAN], 1.0),
    (56, 32, [21.753876, 58.690784, 42.87785, 59.469067], 1.0),
];

#[test]
fn the_lens_model_keeps_the_values_that_agree_with_studio() {
    // A change of the lens polynomial, the lens centers, the field of view or the seam blend changes these values.
    let cases = [(0, &LENS_SAMPLES[..]), (5, &GUARD_SAMPLES[..])];
    for (offset_state, &(y, x, want, weight)) in cases
        .iter()
        .flat_map(|(state, samples)| samples.iter().map(move |sample| (*state, sample)))
    {
        let meta = metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(68, offset_state),
        ]);
        let model =
            LensModel::new(&parse_trailer(&trailer(&[meta])).unwrap(), 64, IDENTITY).unwrap();
        let ([(u0, v0), (u1, v1)], alpha) = model.pixel(&output_direction(x, y, 128, 64));
        let got = [u0, v0, u1, v1];
        for (g, w) in got.iter().zip(want) {
            assert!(
                (w.is_nan() && g.is_nan()) || (g - w).abs() < 0.01,
                "row {y}, column {x}: {got:?} is not {want:?}"
            );
        }
        assert!(
            (alpha - weight).abs() < 1e-4,
            "row {y}, column {x}: weight {alpha}"
        );
    }
}

fn v6_trailer(v6: &str) -> Trailer {
    v6_trailer_with(v6, 0, &[])
}

/// A trailer with the v6 calibration, an offset state and more metadata fields.
fn v6_trailer_with(v6: &str, offset_state: u64, more: &[Vec<u8>]) -> Trailer {
    let mut fields = vec![
        field_bytes(5, OFFSET.as_bytes()),
        field_varint(68, offset_state),
        field_bytes(111, v6.as_bytes()),
    ];
    fields.extend_from_slice(more);
    parse_trailer(&trailer(&[metadata(&fields)])).unwrap()
}

/// `window_crop_info` (field 27): source size, image size and offset.
fn crop_field(values: [u64; 6]) -> Vec<u8> {
    let crop: Vec<u8> = (1..=6)
        .zip(values)
        .flat_map(|(k, v)| field_varint(k, v))
        .collect();
    field_bytes(27, &crop)
}

/// The crop of a video: 5312 of the 5376 calibration pixels.
fn video_crop() -> Vec<u8> {
    crop_field([5376, 5376, 5312, 5312, 0, 0])
}

#[test]
fn reads_the_v6_calibration_and_uses_the_first_calibration_without_it() {
    let t = v6_trailer(OFFSET_V6);
    let v6 = t.mei_calibration.expect("v6 calibration");
    assert_eq!(
        (v6[0][0], v6[0][3], v6[1][3], v6[1][24]),
        (2.0, 2702.45, 8069.1, 10752.0)
    );
    // Insta360 uses the rotation of v6 if the file has it, else the rotation of the first calibration.
    assert_eq!(t.lens_angles(0), [0.664, 0.009, 89.927]);
    assert_eq!(t.lens_angles(1), [-1.126, 0.323, 90.198]);
    let v1 = parse_trailer(&trailer(&[metadata(&[field_bytes(5, OFFSET.as_bytes())])])).unwrap();
    assert_eq!(v1.mei_calibration, None);
    assert_eq!(v1.lens_angles(0), [0.717, 0.092, 89.898]);
    assert_eq!(v1.lens_angles(1), [-1.108, 0.204, 90.231]);
    // A different version, a missing value or an xi that can divide by zero is not v6.
    for bad in [
        OFFSET_V6.replace("_394240", "_197632"),
        OFFSET_V6.replace("_0.00543739_", "_"),
        OFFSET_V6.replacen("2_2.000000_", "2_0.400000_", 1),
        OFFSET_V6.replacen("_4263.350_", "_0_", 1),
    ] {
        assert_eq!(v6_trailer(&bad).mei_calibration, None, "{bad}");
    }
}

#[test]
fn a_camera_with_gravity_along_a_sensor_axis_gets_an_axis_aligned_level() {
    // The motion sensor has the nominal alignment of the camera body (all angles multiples of 90 degrees).
    for gravity in [[0, -1024, 0], [1024, 0, 0], [0, 0, -1024]] {
        let bytes = trailer(&[
            record(0x300, &imu_samples(400, 1000, gravity, 1_000_000)),
            metadata(&[
                field_bytes(5, OFFSET.as_bytes()),
                field_bytes(111, OFFSET_V6.as_bytes()),
            ]),
        ]);
        let level = orientation(&parse_trailer(&bytes).unwrap()).unwrap();
        for v in level.iter().flatten() {
            assert!(
                v.abs() < 1e-9 || (v.abs() - 1.0).abs() < 1e-9,
                "{gravity:?}: {level:?}"
            );
        }
        // A turn, not a mirror: the determinant is 1.
        let [a, b, c] = level;
        let det = a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
            + a[2] * (b[0] * c[1] - b[1] * c[0]);
        assert!((det - 1.0).abs() < 1e-9, "{gravity:?}: {level:?}");
    }
}

#[test]
fn a_still_camera_gets_the_same_vertical_from_the_first_sample_and_from_the_full_motion_data() {
    // With the time of the first frame, the level comes from all the samples. They are all equal here. The two
    // levels can have a different view direction, thus the test compares only the vertical (the y axis of the output).
    for gravity in [[0, -1024, 0], [1024, 0, 0], [-1024, 0, 0], [600, -700, 300]] {
        let level = |fields: &[Vec<u8>]| {
            let bytes = trailer(&[
                record(0x300, &imu_samples(400, 1000, gravity, 1_000_000)),
                metadata(&[&[field_bytes(5, OFFSET.as_bytes())], fields].concat()),
            ]);
            orientation(&parse_trailer(&bytes).unwrap()).unwrap()
        };
        let (first, full) = (level(&[]), level(&[field_varint(24, 1_200_000)]));
        for (a, b) in first.iter().zip(&full) {
            assert!(
                (a[1] - b[1]).abs() < 1e-6,
                "{gravity:?}: {first:?} {full:?}"
            );
        }
    }
}

#[test]
fn the_lenses_use_the_v6_angles_and_the_levelling_uses_none() {
    // The first calibration with the v6 angles of the lenses.
    let v1_with_v6_angles = OFFSET
        .replace("0.717_0.092_89.898", "0.664_0.009_89.927")
        .replace("-1.108_0.204_90.231", "-1.126_0.323_90.198");
    let imu = record(
        0x300,
        &imu_samples(400, 1000, [3000, -9000, 2000], 1_000_000),
    );
    let with = |fields: Vec<Vec<u8>>| {
        let meta = metadata(&fields);
        parse_trailer(&trailer(&[imu.clone(), meta])).unwrap()
    };
    let v6 = with(vec![
        field_bytes(5, OFFSET.as_bytes()),
        field_bytes(111, OFFSET_V6.as_bytes()),
    ]);
    let same = with(vec![field_bytes(5, v1_with_v6_angles.as_bytes())]);
    let v1 = with(vec![field_bytes(5, OFFSET.as_bytes())]);
    // As Insta360 Studio, the level comes from the motion sensor only: the lens angles do not change it.
    let level = orientation(&v6).unwrap();
    assert_eq!(level, orientation(&same).unwrap());
    assert_eq!(level, orientation(&v1).unwrap());
    let model = |t: &Trailer| LensModel::new(t, 100, level).unwrap();
    let (a, b, c) = (model(&v6), model(&same), model(&v1));
    for l in 0..2 {
        assert_eq!(a.lenses[l].rotation, b.lenses[l].rotation, "lens {l}");
        assert_ne!(a.lenses[l].rotation, c.lenses[l].rotation, "lens {l}");
    }
}

#[test]
fn the_mei_distortion_uses_each_term_as_insta360() {
    let mei = Mei {
        xi: 2.0,
        fx: 1.0,
        fy: 1.0,
        distortion: [
            0.11, -0.07, 0.05, -0.03, 0.02, 0.013, -0.017, 0.019, -0.023, 0.029, -0.031, 0.037,
            -0.041,
        ],
        calibration_size: 5376.0,
    };
    let (xd, yd) = mei.distort(0.3, -0.2);
    assert!((xd - 0.315555507286).abs() < 1e-11, "{xd}");
    assert!((yd + 0.213421004857).abs() < 1e-11, "{yd}");
}

#[test]
fn the_v6_model_projects_rays_as_insta360() {
    // A lens stream of 2688 pixels: Insta360 scales by (2688 - 1) / (5376 - 1).
    let model = LensModel::new(&v6_trailer(OFFSET_V6), 2688, IDENTITY).unwrap();
    // Positions from an independent implementation of the formula, for lens rays at (angle from the axis,
    // azimuth): the lens centre, (60, 30) and (95, 200) degrees.
    let cases = [
        [
            (1350.973609, 1338.121001),
            (2019.652825, 1725.575355),
            (159.654270, 906.989322),
        ],
        [
            (1346.299479, 1336.746257),
            (2015.544788, 1723.260784),
            (155.306520, 903.152720),
        ],
    ];
    for (l, want) in cases.iter().enumerate() {
        for (&(u, v), (phi, th)) in want
            .iter()
            .zip([(0.0f64, 0.0f64), (60.0, 30.0), (95.0, 200.0)])
        {
            let (f, t) = (phi.to_radians(), th.to_radians());
            let lens_ray = [f.sin() * t.cos(), f.sin() * t.sin(), f.cos()];
            // Insta360 divides by z + xi |P|: the position does not change with the length of the ray.
            let long = model.ray(&apply(
                &transpose(&model.lenses[l].rotation),
                &lens_ray.map(|c| 3.0 * c),
            ));
            let ray = model.ray(&apply(&transpose(&model.lenses[l].rotation), &lens_ray));
            assert!((long.u[l] - ray.u[l]).abs() < 1e-9 && (long.v[l] - ray.v[l]).abs() < 1e-9);
            assert!(
                (ray.u[l] - u).abs() < 1e-5
                    && (ray.v[l] - v).abs() < 1e-5
                    && (ray.phi[l] - phi).abs() < 1e-9,
                "lens {l} at {phi}/{th}: ({}, {}) is not ({u}, {v})",
                ray.u[l],
                ray.v[l]
            );
        }
    }
    // Insta360 samples a lens up to 120 degrees from its axis with the v6 calibration.
    assert_eq!(model.half_fov, 120.0);
}

#[test]
fn the_premium_guard_changes_the_lens_to_the_guard_design_as_insta360() {
    let raw = LensModel::new(&v6_trailer(OFFSET_V6), 5376, IDENTITY).unwrap();
    let guard = LensModel::new(&v6_trailer_with(OFFSET_V6, 5, &[]), 5376, IDENTITY).unwrap();
    // The focal lengths that Insta360 (`convertOffset`, type 0x35) gives for this calibration. Insta360 writes
    // them with 3 decimals.
    for (l, focal) in [4359.799, 4359.787].into_iter().enumerate() {
        let (r, g) = (raw.lenses[l], guard.lenses[l]);
        let (rm, gm) = (r.mei.unwrap(), g.mei.unwrap());
        assert!(
            (gm.fx - focal).abs() < 1e-3 && (gm.fy - focal).abs() < 1e-3,
            "lens {l}: {gm:?}"
        );
        assert_eq!(gm.xi, 2.0);
        assert_eq!(
            gm.distortion[..5],
            [0.2701227043, 1.213889541, 1.572668844, -10.02050387, 0.0]
        );
        assert_eq!(gm.distortion[5..], rm.distortion[5..]);
        assert_eq!((g.cx, g.cy, g.rotation), (r.cx, r.cy, r.rotation));
    }
}

#[test]
fn a_bullet_time_band_is_the_lower_half_of_the_lens_in_a_padded_square() {
    // Bullet Time: 2656 of 5312 rows, offset 1328 from the centre: the lower half of each lens.
    let band = [5376, 5376, 5312, 2656, 0, 1328];
    let trailer = v6_trailer_with(OFFSET_V6, 0, &[crop_field(band)]);
    assert_eq!(band_offset(&trailer, 2880, 1440).unwrap(), Some(1440));
    assert_eq!(band_offset(&trailer, 1472, 736).unwrap(), Some(736));
    assert_eq!(band_offset(&trailer, 2880, 2880).unwrap(), None);
    // A stream that does not agree with the crop, or a band without a crop, is refused.
    assert!(band_offset(&trailer, 2880, 1200).is_err());
    assert!(band_offset(&v6_trailer(OFFSET_V6), 2880, 1440).is_err());
    // The padded square ends with the band: it has the lens model of a square crop that ends there.
    let square = |band: [u64; 6], square: [u64; 6], size: usize| {
        let model = |crop| {
            LensModel::new(
                &v6_trailer_with(OFFSET_V6, 0, &[crop_field(crop)]),
                size,
                IDENTITY,
            )
            .unwrap()
        };
        let (padded, full) = (model(band), model(square));
        for l in 0..2 {
            let (p, f) = (padded.lenses[l], full.lenses[l]);
            assert!(
                (p.cx - f.cx).abs() < 1e-9 && (p.cy - f.cy).abs() < 1e-9,
                "{p:?} {f:?}"
            );
        }
    };
    square(band, [5376, 5376, 5312, 5312, 0, 0], 2880);
    // The 240 fps clip: 5248 x 2624 at offset 1328 ends 16 rows lower than a centred square of 5248.
    let narrow = [5376, 5376, 5248, 2624, 0, 1328];
    let narrow_trailer = v6_trailer_with(OFFSET_V6, 0, &[crop_field(narrow)]);
    assert_eq!(band_offset(&narrow_trailer, 1472, 736).unwrap(), Some(736));
    square(narrow, [5376, 5376, 5248, 5248, 0, 16], 1472);
}

#[test]
fn a_video_crop_moves_the_lens_centres_as_insta360() {
    // At the image size, the crop does not scale: it moves each centre by (5376 - 5312) / 2.
    let model = LensModel::new(
        &v6_trailer_with(OFFSET_V6, 0, &[video_crop()]),
        5312,
        IDENTITY,
    )
    .unwrap();
    let raw = LensModel::new(&v6_trailer(OFFSET_V6), 5376, IDENTITY).unwrap();
    let want = [(2670.45, 2644.74), (7973.1 - 5312.0, 2641.99)];
    for (l, (cx, cy)) in want.into_iter().enumerate() {
        let lens = model.lenses[l];
        assert!(
            (lens.cx - cx).abs() < 1e-9 && (lens.cy - cy).abs() < 1e-9,
            "lens {l}: {lens:?}"
        );
        assert_eq!(lens.mei.unwrap().fx, raw.lenses[l].mei.unwrap().fx);
    }
    // An offset moves the image away from the centre (thus the lens centres the other way), a smaller source scales them, and a source with a different shape is ignored.
    let lens0 = |crop: [u64; 6]| {
        LensModel::new(
            &v6_trailer_with(OFFSET_V6, 0, &[crop_field(crop)]),
            100,
            IDENTITY,
        )
        .unwrap()
        .lenses[0]
    };
    let s = 99.0 / 5311.0;
    let moved = lens0([5376, 5376, 5312, 5312, 10, 4]);
    assert!(
        (moved.cx - (2702.45 - 32.0 - 10.0) * s).abs() < 1e-9,
        "{moved:?}"
    );
    assert!(
        (moved.cy - (2676.74 - 32.0 - 4.0) * s).abs() < 1e-9,
        "{moved:?}"
    );
    let half = lens0([2688, 2688, 2656, 2656, 0, 0]);
    let s = 99.0 / 2655.0;
    assert!(
        (half.cx - (0.5 * (2702.45 + 0.5) - 0.5 - 16.0) * s).abs() < 1e-9,
        "{half:?}"
    );
    assert!(
        (half.mei.unwrap().fx - 0.5 * 4263.35 * s).abs() < 1e-9,
        "{half:?}"
    );
    let other = lens0([5376, 2688, 5312, 5312, 0, 0]);
    assert!(
        (other.cx - 2702.45 * 99.0 / 5375.0).abs() < 1e-9,
        "{other:?}"
    );

    // The lens stream has 3840 pixels for the 5312 pixels of the crop.
    let stream = LensModel::new(
        &v6_trailer_with(OFFSET_V6, 0, &[video_crop()]),
        3840,
        IDENTITY,
    )
    .unwrap();
    let s = 3839.0 / 5311.0;
    assert!((stream.lenses[0].cx - 2670.45 * s).abs() < 1e-9);
    assert!((stream.lenses[0].mei.unwrap().fx - 4263.35 * s).abs() < 1e-9);
}

#[test]
fn gives_the_unsupported_reasons_in_order_level_lens_type_lens_guard_calibration() {
    let imu = record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000));
    let make = |offset: &str, with_imu: bool, offset_state: u64| {
        let meta = metadata(&[
            field_bytes(5, offset.as_bytes()),
            field_varint(68, offset_state),
        ]);
        let records = if with_imu {
            vec![imu.clone(), meta]
        } else {
            vec![meta]
        };
        parse_trailer(&trailer(&records)).unwrap()
    };
    let level = "no IMU record in trailer";
    let lens_type =
        "unsupported lens type 114 (only the Insta360 X6, X5, X4, X4 Air, X3, ONE X2 and ONE X are supported)";
    let guard = "unsupported lens guard or accessory (offset state 2, DivingWater)";
    let calibration = "invalid lens calibration";
    let bad_type = OFFSET.replace("_1137", "_1138");
    let bad_calibration = OFFSET.replace("_10752_", "_0_");
    let all_bad = bad_type.replace("_10752_", "_0_");
    let good = make(OFFSET, true, 0);
    assert_eq!(Stitcher::new(good.clone()).unsupported_reason(), None);
    // (trailer, own reason, reason with the level of `good`)
    let cases = [
        (make(OFFSET, false, 0), level, None),
        (make(&bad_type, true, 0), lens_type, Some(lens_type)),
        (make(OFFSET, true, 2), guard, Some(guard)),
        (
            make(&bad_calibration, true, 0),
            calibration,
            Some(calibration),
        ),
        (make(&bad_calibration, true, 2), guard, Some(guard)),
        (make(&all_bad, true, 2), lens_type, Some(lens_type)),
        (make(&all_bad, false, 2), level, Some(lens_type)),
    ];
    for (t, own, borrowed) in cases {
        let stitcher = Stitcher::new(t.clone());
        assert_eq!(stitcher.unsupported_reason(), Some(own));
        let model = stitcher.model(1000).err().map(|e| e.to_string());
        assert_eq!(model, Some(format!("unsupported: {own}")));
        let with_good_level = Stitcher::new(t.clone()).with_level_of(&good);
        assert_eq!(with_good_level.unsupported_reason(), borrowed);
        // Only the level comes from the reference.
        let lent = Stitcher::new(good.clone()).with_level_of(&t);
        let lent_reason = (own == level).then_some(level);
        assert_eq!(lent.unsupported_reason(), lent_reason);
    }
}

/// A trailer of a different camera: its name, its lens type in both calibrations, and the offset state.
fn camera_trailer(name: &str, lens_type: u32, offset_state: u64) -> Trailer {
    let imu = record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000));
    let word = format!("_{}", 1024 + lens_type);
    let v6 = OFFSET_V6.replace("_113_", &format!("_{lens_type}_"));
    let meta = metadata(&[
        field_bytes(2, name.as_bytes()),
        field_bytes(5, OFFSET.replace("_1137", &word).as_bytes()),
        field_varint(68, offset_state),
        field_bytes(111, v6.as_bytes()),
    ]);
    parse_trailer(&trailer(&[imu, meta])).unwrap()
}

#[test]
fn a_file_without_a_calibration_of_two_lenses_gives_its_other_data() {
    for offset in [
        None,
        Some("1_1482.285_1521.993_1521.620_0_0_180_3040_3040_41"),
    ] {
        let mut fields = vec![
            field_bytes(2, b"Insta360 GO 3"),
            field_varint(7, 20260821105307),
        ];
        fields.extend(offset.map(|offset| field_bytes(5, offset.as_bytes())));
        let imu = record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000));
        let t = parse_trailer(&trailer(&[imu, metadata(&fields)])).unwrap();
        assert_eq!(t.camera.as_deref(), Some("Insta360 GO 3"));
        assert_eq!(t.local_time.as_deref(), Some("20260821105307"));
        let stitcher = Stitcher::new(t);
        let why = stitcher.unsupported_reason().unwrap();
        assert!(
            why.starts_with("unsupported lens type 0 of the Insta360 GO 3"),
            "{why}"
        );
        assert!(stitcher.model(64).is_err());
    }
    // A supported camera with a damaged calibration.
    let mut t = camera_trailer("Insta360 X5", 113, 0);
    (t.offset, t.mei_calibration) = ([0.0; 16], None);
    assert!(Stitcher::new(t).unsupported_reason().is_some());
}

#[test]
fn gives_the_hdr_mode_and_the_start_time() {
    let of = |fields: &[Vec<u8>]| {
        let camera = field_bytes(2, b"Insta360 X5");
        let t = parse_trailer(&trailer(&[metadata(&[&[camera], fields].concat())])).unwrap();
        (t.is_hdr(), t.start_time_ms())
    };
    let mode = |mode| field_bytes(26, &field_varint(1, mode));
    assert_eq!(of(&[mode(0), field_varint(97, 1)]), (false, None));
    assert_eq!(of(&[mode(9), field_varint(97, 2)]), (true, None));
    // The older cameras and the photos have only the recording mode.
    assert_eq!(of(&[mode(6)]), (true, None));
    assert_eq!(of(&[mode(4)]), (true, None));
    let start = 1_787_280_787_000;
    assert_eq!(of(&[field_varint(36, start)]), (false, Some(start)));
    // The X3 and the older cameras often write a small number that is not a time of the day.
    assert_eq!(of(&[field_varint(36, 123_456)]), (false, None));
}

#[test]
fn accepts_only_the_cameras_and_guards_that_agree_with_studio() {
    let reason = |t: Trailer| Stitcher::new(t).unsupported_reason().map(str::to_owned);
    // No guard, the standard guard and the premium guard.
    for (name, lens_type) in [
        ("Insta360 X5", 113),
        ("Insta360 X4", 71),
        ("Insta360 X4 Air", 131),
        ("Insta360 X6", 193),
    ] {
        for state in [0, 4, 5] {
            let t = camera_trailer(name, lens_type, state);
            assert_eq!(reason(t), None, "{name} {state}");
        }
        // Diving housings and ND filters.
        for state in [2, 7] {
            let why = reason(camera_trailer(name, lens_type, state)).unwrap();
            assert!(
                why.starts_with("unsupported lens guard or accessory"),
                "{why}"
            );
        }
    }
    // The camera name selects between the X3 and the X4, which have the same lens type.
    assert_eq!(
        reason(camera_trailer("Insta360 ONE RS", 71, 0)).as_deref(),
        Some("unsupported lens type 71 of the Insta360 ONE RS (only the Insta360 X6, X5, X4, X4 Air, X3, ONE X2 and ONE X are supported)")
    );
    // All X4 files have the v6 calibration, thus we could not compare the first calibration with Studio.
    for state in [0, 4, 5] {
        let mut old = camera_trailer("Insta360 X4", 71, state);
        old.mei_calibration = None;
        assert_eq!(
            reason(old).as_deref(),
            Some("no v6 lens calibration (necessary for the Insta360 X4, X4 Air and X6)"),
            "{state}"
        );
    }
}

#[test]
fn accepts_the_dive_case_of_the_x4_with_a_lens_model_for_each_side_of_the_water() {
    let t = camera_trailer("Insta360 X4", 71, 3);
    assert!(t.has_dive_case());
    assert_eq!(t.dive_case, DiveCase::Underwater);
    assert_eq!(Stitcher::new(t.clone()).unsupported_reason(), None);
    let above = Trailer {
        dive_case: DiveCase::AboveWater,
        ..t.clone()
    };
    // The radius of the image of a ray, relative to the radius at 45 degrees, follows the polynomial of the dive case.
    // The last value is the radius (pixels) at 90 degrees: the calibration gives the pixels per mm.
    for (t, curve, at_90) in [
        (&t, [0.02056, 0.000135, -2.033e-6, 8.676e-9], 1226.935),
        (&above, [0.01859, 0.0002531, -4.285e-6, 1.96e-8], 1138.936),
    ] {
        let model = LensModel::new(t, 2880, IDENTITY).unwrap();
        let mei = model.lenses[0].mei.unwrap();
        let radius = |angle: f64| {
            let x = angle.to_radians().sin() / (angle.to_radians().cos() + mei.xi);
            let d = &mei.distortion;
            let x2 = x * x;
            x * (1.0 + x2 * (d[0] + x2 * (d[1] + x2 * (d[2] + x2 * (d[3] + x2 * d[4])))))
        };
        let want = |angle: f64| {
            angle * (curve[0] + angle * (curve[1] + angle * (curve[2] + angle * curve[3])))
        };
        for angle in [10.0, 30.0, 60.0, 80.0, 90.0, 95.0] {
            let (got, want) = (radius(angle) / radius(45.0), want(angle) / want(45.0));
            assert!((got - want).abs() < 0.01, "{angle}: {got} {want}");
        }
        let got = mei.fx * radius(90.0);
        assert!((got / at_90 - 1.0).abs() < 0.01, "{got} {at_90}");
    }
    // We have no dive case file of a different camera.
    for (name, lens_type) in [("Insta360 X3", 71), ("Insta360 X5", 113)] {
        let why = Stitcher::new(camera_trailer(name, lens_type, 3));
        assert!(why.unsupported_reason().is_some(), "{name}");
    }
}

/// The first calibrations of an X3, a ONE X2 and a ONE X (its name in the files is "Insta360 One2").
const OLDER_CAMERAS: [(&str, &str); 3] = [
    ("Insta360 X3", "2_2898.440_2982.220_2994.490_0.376_-0.067_90.866_2901.210_8926.540_2994.260_-0.107_0.024_89.756_11904_5952_2887"),
    ("Insta360 ONE X2", "2_1482.285_1521.993_1521.620_0.000_0.000_180.000_1482.249_4551.465_1521.741_-0.082_0.129_0.502_6080_3040_3113"),
    ("Insta360 One2", "2_1478.714_1524.114_1510.041_0.000_0.000_0.000_1484.618_4549.030_1528.669_0.058_-0.238_179.624_6080_3040_2323"),
];

fn older_trailer(camera: usize, fields: &[Vec<u8>], records: &[Vec<u8>]) -> Trailer {
    let (name, offset) = OLDER_CAMERAS[camera];
    let mut meta = vec![
        field_bytes(2, name.as_bytes()),
        field_bytes(5, offset.as_bytes()),
    ];
    meta.extend_from_slice(fields);
    parse_trailer(&trailer(&[records, &[metadata(&meta)]].concat())).unwrap()
}

#[test]
fn the_older_cameras_use_the_first_calibration_with_the_crop_of_the_video() {
    for (camera, frame, crop) in [
        (0, 5952.0, 5760.0),
        (1, 3040.0, 2880.0),
        (2, 3040.0, 2880.0),
    ] {
        let window = crop_field([frame as u64, frame as u64, crop as u64, crop as u64, 0, 0]);
        let t = older_trailer(camera, &[window], &[]);
        let model = LensModel::new(&t, 2880, IDENTITY).unwrap();
        let (o, scale) = (&t.offset, 2880.0 / crop);
        for (l, lens) in model.lenses.iter().enumerate() {
            let at = l * 6;
            let cx = o[at + 2] - l as f64 * frame;
            let want = [cx, o[at + 3]].map(|c| (c - (frame - crop) / 2.0) * scale);
            assert!(lens.mei.is_none());
            assert!((lens.radius - o[at + 1] * scale).abs() < 1e-9, "{lens:?}");
            assert!(
                (lens.cx - want[0]).abs() < 1e-9 && (lens.cy - want[1]).abs() < 1e-9,
                "{lens:?}"
            );
        }
        // We did not compare their lens guards and housings with Studio.
        let guarded = older_trailer(camera, &[field_varint(68, 5)], &[]);
        let why = LensModel::new(&guarded, 2880, IDENTITY)
            .unwrap_err()
            .to_string();
        assert!(why.contains("unsupported lens guard or accessory"), "{why}");
    }
}

/// The v3 calibration (ExtraMetadata field 54) of the X3 of [`OLDER_CAMERAS`].
const X3_V3: &str = "2_1.948170_4613.170_4612.890_2983.650_2988.600_0.223_-0.157_90.838_0.000000_0.000000_0.000000_0.39621112_1.26527703_-3.94960976_0.00057770_-0.00047401_11904_5952_71_1.948170_4625.440_4624.590_8931.390_2990.310_-0.163_-0.110_89.791_-0.000801_-0.000053_-0.027068_0.39317223_1.25054753_-3.93709254_-0.00028935_-0.00107658_11904_5952_71_199424";

#[test]
fn the_v3_calibration_comes_before_the_first_and_after_v6() {
    let mei = |fields: &[Vec<u8>]| {
        let t = older_trailer(0, fields, &[]);
        LensModel::new(&t, 5952, IDENTITY)
            .unwrap()
            .lenses
            .map(|lens| lens.mei)
    };
    let v3 = field_bytes(54, X3_V3.as_bytes());
    let [Some(first), Some(second)] = mei(std::slice::from_ref(&v3)) else {
        panic!("the model does not use v3");
    };
    assert_eq!(
        (first.xi, first.fx, first.fy),
        (1.948170, 4613.170, 4612.890)
    );
    assert_eq!(second.fx, 4625.440);
    // The three radial terms, and the two tangential terms in the other order (compared with Studio exports).
    let mut terms = [0.0; 13];
    terms[..3].copy_from_slice(&[0.39621112, 1.26527703, -3.94960976]);
    (terms[5], terms[6]) = (-0.00047401, 0.00057770);
    assert_eq!(first.distortion, terms);
    // v6 has priority, in each order of the fields.
    let v6 = field_bytes(111, OFFSET_V6.replace("_113_", "_71_").as_bytes());
    for fields in [[v3.clone(), v6.clone()], [v6, v3]] {
        assert_eq!(mei(&fields)[0].unwrap().xi, 2.0);
    }
    // A damaged field is not used.
    for bad in [
        X3_V3.replace("_199424", "_133888"),
        X3_V3.replace("_4613.170_", "_0_"),
        X3_V3[2..].into(),
    ] {
        assert!(
            mei(&[field_bytes(54, bad.as_bytes())])[0].is_none(),
            "{bad}"
        );
    }
}

/// The v3 calibration that Insta360 writes for each ONE X2 that has no v3 calibration of its own.
const ONE_X2_DEFAULT_V3: &str = "2_1.728586_2323.371_2323.284_1521.635_1517.900_0.000_0.000_180.000_0.000000_0.000000_0.000000_0.23352458_-0.17456722_-0.95872360_-0.00036302_0.00003744_6080_3040_41_1.728586_2325.444_2325.487_4558.442_1513.501_-0.251_-0.059_-0.360_0.000131_-0.000583_-0.020423_0.26212725_-0.36605284_-0.64841044_0.00010970_-0.00052409_6080_3040_41_199680";

#[test]
fn the_default_v3_calibration_of_the_one_x2_is_not_used() {
    let uses_v3 = |v3: &str| {
        let t = older_trailer(1, &[field_bytes(54, v3.as_bytes())], &[]);
        LensModel::new(&t, 3040, IDENTITY).unwrap().lenses[0]
            .mei
            .is_some()
    };
    assert!(!uses_v3(ONE_X2_DEFAULT_V3));
    // As Studio, the distortion of the two lenses decides: a different position does not make it a measured one.
    assert!(!uses_v3(
        &ONE_X2_DEFAULT_V3.replace("_1521.635_", "_1520.000_")
    ));
    for (default, measured) in [("0.23352458", "0.23352958"), ("-0.00052409", "-0.00052909")] {
        assert!(uses_v3(&ONE_X2_DEFAULT_V3.replace(default, measured)));
    }
}

/// Motion samples as the ONE X and the ONE X2 write them: ms, g and rad/s, each as `f64`.
fn common_samples(samples: &[(u64, [f64; 6])]) -> Vec<u8> {
    let bytes = |&(ms, values): &(u64, [f64; 6])| {
        let mut out = ms.to_le_bytes().to_vec();
        values.iter().for_each(|v| out.extend(v.to_le_bytes()));
        out
    };
    samples.iter().flat_map(bytes).collect()
}

#[test]
fn the_motion_of_the_one_x_and_one_x2_gets_the_units_and_axes_of_the_x5() {
    // 0.25 g, -0.5 g and 1 g, and 500, -250 and 125 degrees per second, on the axes of the sensor.
    let sample = [
        0.25,
        -0.5,
        1.0,
        500f64.to_radians(),
        -(250f64.to_radians()),
        125f64.to_radians(),
    ];
    for (camera, signs) in [(1, [-1.0, 1.0, -1.0]), (2, [1.0, -1.0, -1.0])] {
        let imu = record(0x300, &common_samples(&[(7000, sample), (7004, sample)]));
        let mut table = Vec::new();
        for ms in [7001u64, 7034] {
            table.extend(ms.to_le_bytes());
            table.extend(0.002f64.to_le_bytes());
        }
        let times = [7001u64, 7034].map(u64::to_le_bytes).concat();
        let bytes = trailer(&[
            imu,
            record(0x400, &table),
            record(0xc00, &table),
            record(0x600, &times),
            // One highlight mark, 500 ms after the first frame.
            record(
                0xa00,
                &[&[1, 1, 0, 0, 0][..], &7501u64.to_le_bytes()].concat(),
            ),
            metadata(&[
                field_bytes(2, OLDER_CAMERAS[camera].0.as_bytes()),
                field_bytes(5, OLDER_CAMERAS[camera].1.as_bytes()),
                field_varint(24, 7001),
            ]),
        ]);
        let t = parse_trailer(&bytes).unwrap();
        assert_eq!(t.first_frame_us, Some(7_001_000.0));
        assert_eq!(t.highlights_ms(), [500.0]);
        assert_eq!(
            t.frame_times.as_deref(),
            Some(&[7_001_000.0, 7_034_000.0][..])
        );
        let exposures = t.exposures.as_ref().unwrap();
        assert_eq!(exposures[1].timestamp_us, 7_034_000.0);
        assert_eq!(exposures[1].duration_s, 0.002);
        assert_eq!(t.exposures_lens1, t.exposures);
        let full = read_imu(&mut [(Cursor::new(&bytes), &t)]).unwrap();
        for imu in [t.imu.as_ref().unwrap(), &full] {
            assert_eq!(imu.ts, [7_000_000.0, 7_004_000.0]);
            for (k, raw) in imu.raw[..6].iter().enumerate() {
                let range = if k < 3 {
                    t.acc_range
                } else {
                    t.gyro_range.to_radians()
                };
                let got = (f64::from(*raw) - 32768.0) / 32768.0 * range;
                let want = signs[k % 3] * sample[k];
                assert!(
                    (got - want).abs() < 1e-3,
                    "camera {camera}, value {k}: {got}, not {want}"
                );
            }
        }
    }
}

#[test]
fn a_file_with_only_the_v6_calibration_stitches() {
    // The Insta360 X6 does not write the first calibration.
    let imu = record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000));
    let v6 = OFFSET_V6.replace("_113_", "_193_");
    let meta = metadata(&[
        field_bytes(2, b"Insta360 X6"),
        field_bytes(111, v6.as_bytes()),
    ]);
    let t = parse_trailer(&trailer(&[imu, meta])).unwrap();
    assert_eq!(
        (t.camera.as_deref(), t.lens_type()),
        (Some("Insta360 X6"), 193)
    );
    assert_eq!(t.calibration_frame(), [10752.0, 5376.0]);
    let stitcher = Stitcher::new(t);
    assert_eq!(stitcher.unsupported_reason(), None);
    assert!(stitcher.model(1000).is_ok());
}

#[test]
fn each_lens_guard_changes_the_lens_to_its_design() {
    // xi of the design (`None`: xi of the lens), d0, and the focal lengths of the two lenses from an independent
    // implementation of the formulas (Python), rounded to 3 decimals.
    let cases = [
        (
            "Insta360 X4",
            71,
            4,
            None,
            0.7473497562653975,
            [4190.610, 4190.608],
        ),
        (
            "Insta360 X4",
            71,
            5,
            None,
            0.7377793719939669,
            [4213.265, 4213.262],
        ),
        (
            "Insta360 X4 Air",
            131,
            4,
            Some(2.314935),
            1.1213350827564104,
            [4884.432, 4884.453],
        ),
        (
            "Insta360 X4 Air",
            131,
            5,
            Some(2.314935),
            1.1213350827564104,
            [4884.432, 4884.453],
        ),
        (
            "Insta360 X6",
            193,
            4,
            Some(2.455428),
            1.2522707627500003,
            [4990.383, 4989.318],
        ),
        (
            "Insta360 X6",
            193,
            5,
            Some(2.455428),
            1.2522707627500003,
            [4990.383, 4989.318],
        ),
    ];
    for (name, lens_type, state, xi, d0, focal) in cases {
        let model = |state| {
            let t = camera_trailer(name, lens_type, state);
            LensModel::new(&t, 5376, IDENTITY).unwrap()
        };
        let (raw, guard) = (model(0), model(state));
        for l in 0..2 {
            let (rm, gm) = (raw.lenses[l].mei.unwrap(), guard.lenses[l].mei.unwrap());
            assert!(
                (gm.fx - focal[l]).abs() < 1e-3 && gm.fx == gm.fy,
                "{name} {state}, lens {l}: {gm:?}"
            );
            assert_eq!((gm.xi, gm.distortion[0]), (xi.unwrap_or(rm.xi), d0));
            assert_eq!(gm.distortion[5..], rm.distortion[5..]);
        }
    }
    // Insta360 uses one design for the two guards of the X5.
    let x5 = |state| {
        let model = LensModel::new(&camera_trailer("Insta360 X5", 113, state), 5376, IDENTITY);
        model.unwrap().lenses.map(|lens| lens.mei)
    };
    assert_eq!(x5(4), x5(5));
}

#[test]
fn the_guard_that_the_camera_found_replaces_the_guard_of_the_settings() {
    // (field 68, field 104, state)
    for (setting, found, want) in [
        (5, Some(3), 0),
        (4, Some(2), 5),
        (0, Some(1), 4),
        (4, None, 4),
        (5, Some(0), 5),
        (6, Some(2), 5),
        (6, None, 6),
        // A diving housing stays.
        (2, Some(3), 2),
    ] {
        let mut fields = vec![field_bytes(5, OFFSET.as_bytes()), field_varint(68, setting)];
        fields.extend(found.map(|value| field_varint(104, value)));
        let t = parse_trailer(&trailer(&[metadata(&fields)])).unwrap();
        assert_eq!(u64::from(t.offset_state), want, "{setting} {found:?}");
    }
}

#[test]
fn gives_the_name_of_the_accessory() {
    for (state, want) in [
        (0, None),
        (4, Some("Protect_A")),
        (5, Some("Protect_S")),
        (2, Some("DivingWater")),
        (8, Some("Filter_ND32")),
        (99, None),
    ] {
        let fields = [field_bytes(5, OFFSET.as_bytes()), field_varint(68, state)];
        let t = parse_trailer(&trailer(&[metadata(&fields)])).unwrap();
        assert_eq!(t.accessory(), want, "{state}");
    }
}

#[test]
fn a_damaged_trailer_gives_an_error_and_not_a_panic() {
    let crop: Vec<u8> = (1..=6)
        .zip([5376, 5376, 5312, 5312, 0, 0])
        .flat_map(|(k, v)| field_varint(k, v))
        .collect();
    let meta = metadata(&[
        field_bytes(5, OFFSET.as_bytes()),
        field_bytes(111, OFFSET_V6.as_bytes()),
        field_bytes(27, &crop),
        field_bytes(26, &[0x08, 20]),
        field_bytes(109, &[0x18, 0xc0, 0x0c]),
        field_varint(24, 1_000_000),
        field_varint(68, 5),
    ]);
    let imu = record(0x300, &imu_samples(8, 1000, [0, 0, -1024], 1_000_000));
    let good = trailer(&[meta, imu]);
    assert!(parse_trailer(&good).is_ok());
    let check = |bytes: &[u8]| {
        if let Ok(t) = parse_trailer(bytes) {
            let _ = Stitcher::new(t).unsupported_reason();
        }
    };
    for at in 0..good.len() {
        for value in [0x00, 0x80, 0xff] {
            let mut bytes = good.clone();
            bytes[at] = value;
            check(&bytes);
        }
        check(&good[at..]);
    }
}
