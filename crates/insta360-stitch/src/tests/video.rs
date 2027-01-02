use super::common::*;
use crate::math::{Mat3, IDENTITY};
use crate::trailer::{read_imu, uses_exposure_table, uses_recorded_frame_times};
use crate::*;
use crate::{fusion::FusionHistory, video::FrameFlow};

/// A smooth test pattern: the bilinear sampling then shows the geometry, not the aliasing of noise.
fn smooth(x: f64, y: f64, phase: f64) -> u8 {
    (128.0 + 90.0 * ((x * 0.21 + phase).sin() * (y * 0.17).cos())) as u8
}

fn pattern(size: usize, phase: f64) -> Vec<u8> {
    (0..size * size)
        .map(|i| smooth((i % size) as f64, (i / size) as f64, phase))
        .collect()
}

/// A pattern of lower frequency for the colour test: a half-pixel shift then gives a larger error than the
/// bilinear sampling. `chroma` samples it at the chroma positions of yuv420p with left siting: luma column 2x,
/// luma row 2y + 0.5.
fn slow_pattern(size: usize, phase: f64, chroma: bool) -> Vec<u8> {
    let slow = |x: f64, y: f64| {
        (128.0 + 100.0 * ((x * 0.1 + phase).sin() * (y * 0.08 + phase).cos())) as u8
    };
    if !chroma {
        return (0..size * size)
            .map(|i| slow((i % size) as f64, (i / size) as f64))
            .collect();
    }
    let half = size / 2;
    (0..half * half)
        .map(|i| slow(2.0 * (i % half) as f64, 2.0 * (i / half) as f64 + 0.5))
        .collect()
}

fn stitcher() -> Stitcher {
    Stitcher::new(
        parse_trailer(&trailer(&[
            record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
            metadata(&[field_bytes(5, OFFSET.as_bytes())]),
        ]))
        .unwrap(),
    )
}

/// The options of a frame stitcher with an output of `width` pixels.
fn wide(width: Option<usize>) -> FrameOptions {
    FrameOptions {
        width,
        ..Default::default()
    }
}

fn frame_matches_photo(size: usize) {
    // A tilted rotation that is not symmetric checks the order of the rotation.
    let t = parse_trailer(&trailer(&[metadata(&[
        field_bytes(5, OFFSET.as_bytes()),
        field_varint(68, 5),
    ])]))
    .unwrap();
    let rotation = math::rotate_matrix(12.0, -25.0, 40.0);
    assert_ne!(rotation, math::transpose(&rotation));
    let (lens0, lens1) = (pattern(size, 0.0), pattern(size, 1.3));
    // The photo layout: the two lens crops side by side, one channel.
    let mut photo = vec![0u8; 2 * size * size];
    for y in 0..size {
        photo[y * 2 * size..y * 2 * size + size].copy_from_slice(&lens0[y * size..][..size]);
        photo[y * 2 * size + size..(y + 1) * 2 * size].copy_from_slice(&lens1[y * size..][..size]);
    }
    let source = Image {
        width: 2 * size,
        height: size,
        channels: 1,
        data: &photo,
    };
    // The photo and the frame move the seam by the flow of their lens images (82-98 degrees from the axis of lens
    // 0). The two lens patterns do not show the same scene: a small difference of the strips (the scale of the lens
    // positions, and the photo reads black outside a lens crop, where the video repeats the edge) can change that flow.
    // Thus, the test compares the pixels outside the seam zone, and checks where the flow changes the frame.
    // (The unit test `a_pixel_comes_only_from_the_lenses_that_see_it` checks the lens edges.)
    let model = |level| LensModel::new(&t, size, level).unwrap();
    let want = stitch_photo(&source, &model(rotation)).unwrap();

    // The video layout: yuv420p, lens 0 on top of lens 1. The chroma is constant.
    let frames = FrameStitcher::new(&model(IDENTITY), size, 2 * size).unwrap();
    let mut src = [lens0, lens1].concat();
    src.resize(frames.input_frame_bytes(), 128);
    let mut out = vec![0u8; frames.output_frame_bytes()];
    let flow = frames
        .frame_flow(&src)
        .unwrap()
        .expect("a model with the Studio blend");
    let frame_rotation = FrameRotation::fixed(rotation);
    frames
        .stitch_yuv420(
            &frame_rotation,
            Some(&FrameFlow::mean(&[&flow])),
            None,
            &src,
            &mut out,
        )
        .unwrap();
    let mut plain = vec![0u8; frames.output_frame_bytes()];
    frames
        .stitch_yuv420(
            &FrameRotation::fixed(rotation),
            None,
            None,
            &src,
            &mut plain,
        )
        .unwrap();
    let (w, h) = (2 * size, size);
    let photo_model = model(rotation);
    let phi0: Vec<f64> = (0..w * h)
        .map(|i| {
            let (sp, cp) = (std::f64::consts::PI * ((i / w) as f64 + 0.5) / h as f64).sin_cos();
            let (st, ct) = (std::f64::consts::TAU * ((i % w) as f64 + 0.5) / w as f64).sin_cos();
            photo_model.ray(&[-sp * st, cp, sp * ct]).phi[0]
        })
        .collect();
    // The flow changes the pixels in the band, and none far from it (its map is 0 at 12 degrees from the seam).
    let changed = |i: usize| out[i] != plain[i];
    let in_band = (0..w * h).filter(|&i| (82.0..=98.0).contains(&phi0[i]) && changed(i));
    assert!(in_band.count() > w * h / 100);
    assert!((0..w * h).all(|i| (75.0..=105.0).contains(&phi0[i]) || !changed(i)));
    let outside: Vec<bool> = phi0.iter().map(|p| !(78.0..=102.0).contains(p)).collect();
    let pick = |v: &[u8]| -> Vec<u8> {
        v.iter()
            .zip(&outside)
            .filter(|(_, &o)| o)
            .map(|(&a, _)| a)
            .collect()
    };
    let (luma, want) = (pick(&out[..want.len()]), pick(&want));
    let mae = luma
        .iter()
        .zip(&want)
        .map(|(&a, &b)| (a as f64 - b as f64).abs())
        .sum::<f64>()
        / want.len() as f64;
    // Single pixels differ more at the edge of a lens crop (the photo reads black outside, the video repeats
    // the edge).
    let mut diffs: Vec<u8> = luma
        .iter()
        .zip(&want)
        .map(|(&a, &b)| a.abs_diff(b))
        .collect();
    diffs.sort_unstable();
    let p999 = diffs[diffs.len() * 999 / 1000];
    assert!(p999 <= 5, "99.9th percentile difference {p999} levels");
    assert!(mae < 1.0, "mean difference {mae:.3} levels");
    assert!(out[w * h..].iter().all(|&c| c == 128));
}

#[test]
fn a_frame_is_the_same_as_the_photo_stitch_with_the_same_rotation() {
    // 128 wide: an exact ray for each pixel. 1920 wide: a grid of 2 pixels, interpolated between its points.
    for size in [64, 960] {
        frame_matches_photo(size);
    }
}

fn colour_follows_luma(size: usize) {
    let frames = stitcher()
        .frame_stitcher(size, &FrameOptions::default())
        .unwrap();
    let rotation = math::rotate_matrix(12.0, -25.0, 40.0);
    // Lens 0 and lens 1 of luma, Cb and Cr: each plane has a different pattern.
    let stitch = |[y0, y1, b0, b1, r0, r1]: [f64; 6]| {
        let src = [
            slow_pattern(size, y0, false),
            slow_pattern(size, y1, false),
            slow_pattern(size, b0, true),
            slow_pattern(size, b1, true),
            slow_pattern(size, r0, true),
            slow_pattern(size, r1, true),
        ]
        .concat();
        let mut out = vec![0u8; frames.output_frame_bytes()];
        frames
            .stitch_yuv420(&FrameRotation::fixed(rotation), None, None, &src, &mut out)
            .unwrap();
        out
    };
    let colour = stitch([0.0, 1.3, 0.0, 1.3, 2.1, 0.6]);
    // A luma stitch of the Cr patterns gives the reference of Cr.
    let cr_luma = stitch([2.1, 0.6, 0.0, 0.0, 0.0, 0.0]);
    let (w, h) = (frames.width(), frames.height());
    // Output chroma (x, y) is at luma column 2x, between luma rows 2y and 2y + 1.
    let error = |plane: &[u8], luma: &[u8]| {
        let mut sum = 0.0;
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                let want =
                    (luma[2 * y * w + 2 * x] as f64 + luma[(2 * y + 1) * w + 2 * x] as f64) / 2.0;
                sum += (plane[y * w / 2 + x] as f64 - want).abs();
            }
        }
        sum / (w * h / 4) as f64
    };
    let (cb, cr) = colour[w * h..].split_at(w * h / 4);
    let (cb_error, cr_error) = (error(cb, &colour[..w * h]), error(cr, &cr_luma[..w * h]));
    // It is 0.5 levels. A chroma position that is wrong by a half luma pixel gives 1.5 levels or more.
    assert!(
        cb_error < 1.0 && cr_error < 1.0,
        "Cb {cb_error:.2}, Cr {cr_error:.2} levels"
    );
}

#[test]
fn the_colour_planes_follow_the_geometry_of_the_luma() {
    // An exact ray for each pixel (128 wide), and the grid of 2 pixels (1920 wide).
    for size in [64, 960] {
        colour_follows_luma(size);
    }
}

#[test]
fn lens_streams_at_half_the_size_give_the_same_picture_as_the_full_streams() {
    let (size, half) = (512, 256);
    let planes = |chroma| {
        [0.0, 1.3]
            .map(|phase| slow_pattern(size, phase, chroma))
            .concat()
    };
    let (luma, chroma) = (planes(false), planes(true));
    // As the area filter of ffmpeg: each pixel is the mean of 2 x 2 pixels.
    let reduce = |plane: &[u8], width: usize| -> Vec<u8> {
        (0..plane.len() / 4)
            .map(|i| {
                let at = i / (width / 2) * 2 * width + i % (width / 2) * 2;
                let sum: u32 = [at, at + 1, at + width, at + width + 1]
                    .iter()
                    .map(|&k| u32::from(plane[k]))
                    .sum();
                ((sum + 2) / 4) as u8
            })
            .collect()
    };
    let src = [&luma[..], &chroma, &chroma].concat();
    let small_chroma = reduce(&chroma, half);
    let small = [&reduce(&luma, size)[..], &small_chroma, &small_chroma].concat();
    let v6 = field_bytes(111, OFFSET_V6.as_bytes());
    for (name, more) in [("first calibration", vec![]), ("v6", vec![v6])] {
        let fields = [vec![field_bytes(5, OFFSET.as_bytes())], more].concat();
        let imu = record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000));
        let stitcher = Stitcher::new(parse_trailer(&trailer(&[imu, metadata(&fields)])).unwrap());
        let stitch = |frames: &FrameStitcher, src: &[u8]| {
            let mut out = vec![0u8; frames.output_frame_bytes()];
            frames
                .stitch_yuv420(&FrameRotation::fixed(IDENTITY), None, None, src, &mut out)
                .unwrap();
            out.truncate(size * half);
            out
        };
        let full = stitcher.frame_stitcher(size, &wide(Some(size))).unwrap();
        let want = stitch(&full, &src);
        full.frame_flow(&src).unwrap().unwrap();
        let scaled = full.with_scaled_lenses(half).unwrap();
        let got = stitch(&scaled, &small);
        let error = got
            .iter()
            .zip(&want)
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / want.len() as f64;
        assert!(error < 0.6, "{name}: mean difference {error:.3} levels");
        // The seam flow also uses the new size.
        assert_eq!(small.len(), scaled.input_frame_bytes());
        scaled.frame_flow(&small).unwrap().unwrap();
        assert!(scaled.with_scaled_lenses(63).is_err());
    }
}

#[test]
fn the_frame_stitcher_refuses_wrong_arguments() {
    let stitcher = stitcher();
    for (lens, width) in [(63, None), (64, Some(130)), (64, Some(MAX_VIDEO_WIDTH + 4))] {
        assert!(
            stitcher.frame_stitcher(lens, &wide(width)).is_err(),
            "{lens} {width:?}"
        );
    }
    // A model with a level rotation would turn each frame two times.
    let levelled = stitcher.model(64).unwrap();
    assert!(matches!(
        FrameStitcher::new(&levelled, 64, 128),
        Err(Error::InvalidArgument(_))
    ));
    let frames = stitcher
        .frame_stitcher(64, &FrameOptions::default())
        .unwrap();
    let mut out = vec![0u8; frames.output_frame_bytes()];
    let src = vec![0u8; frames.input_frame_bytes()];
    assert!(matches!(
        frames.stitch_yuv420(
            &FrameRotation::fixed(IDENTITY),
            None,
            None,
            &src[1..],
            &mut out
        ),
        Err(Error::InvalidArgument(_))
    ));
    let nan: Mat3 = [[f64::NAN; 3]; 3];
    assert!(matches!(
        frames.stitch_yuv420(&FrameRotation::fixed(nan), None, None, &src, &mut out),
        Err(Error::InvalidArgument(_))
    ));
}

/// Raw IMU samples (1 kHz) of a camera that stands upright and turns about the vertical IMU axis.
/// `yaw_rate(t)` is in degrees per second. The gravity stays on the same axis (8 g range, 2000 deg/s range).
fn turning_imu(seconds: f64, yaw_rate: impl Fn(f64) -> f64) -> Imu {
    let mut imu = Imu::default();
    let n = (seconds * 1000.0) as usize;
    for i in 0..n {
        let t = i as f64 / 1000.0;
        imu.ts.push(1_000_000.0 + t * 1e6);
        let raw = |v: f64, range: f64| (32768.0 + v / range * 32768.0).round() as u16;
        imu.raw.extend([
            raw(0.0, 8.0),
            raw(0.0, 8.0),
            raw(-1.0, 8.0),
            raw(0.0, 2000.0),
            raw(0.0, 2000.0),
            raw(yaw_rate(t), 2000.0),
        ]);
    }
    imu
}

fn angle_between(a: &Mat3, b: &Mat3) -> f64 {
    let m = math::mul(a, &math::transpose(b));
    ((m[0][0] + m[1][1] + m[2][2] - 1.0) / 2.0)
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

/// The frame times: 24 fps from 12 s to 18 s (after the 10 s gravity window).
fn frame_times() -> Vec<f64> {
    (0..145)
        .map(|i| 13_000_000.0 + i as f64 * 1e6 / 24.0)
        .collect()
}

fn trailer_for(imu_seconds: f64) -> Trailer {
    let mut t = parse_trailer(&trailer(&[
        record(0x300, &imu_samples(2, 1000, [0, 0, -1024], 1_000_000)),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 13_000_000),
        ]),
    ]))
    .unwrap();
    t.acc_range = 8.0;
    t.gyro_range = 2000.0;
    t.imu = Some(turning_imu(imu_seconds, |_| 0.0));
    t
}

#[test]
fn lock_removes_the_gyroscope_bias_of_a_still_camera() {
    // A camera on a tripod with a gyroscope bias of 0.5 degree per second. Without the bias removal of
    // Insta360, Lock would turn 3 degrees in the 6 s of frames.
    let t = trailer_for(20.0);
    let imu = turning_imu(20.0, |_| 0.5);
    let lock = frame_orientations(&t, &imu, &frame_times(), Stabilization::Lock).unwrap();
    let turned = angle_between(&lock[144], &lock[0]);
    assert!(turned < 0.01, "lock turned {turned:.3} degrees");
    // A stream from `read_imu` has no bias already: the levelling does not look for it again.
    let mut done = imu.clone();
    done.gyro_bias_removed = true;
    let lock = frame_orientations(&t, &done, &frame_times(), Stabilization::Lock).unwrap();
    let turned = angle_between(&lock[144], &lock[0]);
    assert!(
        (turned - 2.93).abs() < 0.05,
        "lock turned {turned:.3} degrees"
    );
}

#[test]
fn lock_turns_each_frame_against_the_camera_and_off_keeps_the_first_frame() {
    let t = trailer_for(20.0);
    // 15 degrees per second for 6 s: 90 degrees.
    let imu = turning_imu(20.0, |_| 15.0);
    let times = frame_times();
    let lock = frame_orientations(&t, &imu, &times, Stabilization::Lock).unwrap();
    let turned = angle_between(&lock[144], &lock[0]);
    assert!(
        (turned - 90.0).abs() < 1.0,
        "lock turned {turned:.2} degrees"
    );
    let half = angle_between(&lock[72], &lock[0]);
    assert!(
        (half - 45.0).abs() < 1.0,
        "lock turned {half:.2} degrees at half time"
    );
    // The horizon stays level: the output up axis stays the camera up axis for an upright camera.
    let up = |m: &Mat3| math::apply(m, &[0.0, 1.0, 0.0]);
    let tilt = math::dot(&up(&lock[0]), &up(&lock[144]))
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees();
    assert!(tilt < 0.5, "the horizon moved {tilt:.2} degrees");
    // The direction of the turn: the angles above are the same for a turn in the wrong direction.
    // This direction agrees with Insta360 Studio on real clips.
    let (s, c) = 90f64.to_radians().sin_cos();
    let turn: Mat3 = [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]];
    let off_turn = angle_between(&lock[144], &math::mul(&lock[0], &turn));
    assert!(
        off_turn < 1.0,
        "lock is {off_turn:.2} degrees from the turn of the camera"
    );

    let off = frame_orientations(&t, &imu, &times, Stabilization::Off).unwrap();
    assert!(off.iter().all(|m| m == &off[0]));
    assert_eq!(off[0], orientation(&t).unwrap());
}

#[test]
fn follow_keeps_a_slow_turn_and_removes_a_fast_shake() {
    let t = trailer_for(20.0);
    let times = frame_times();
    // A slow turn: 10 degrees per second.
    let slow = turning_imu(20.0, |_| 10.0);
    let follow = frame_orientations(&t, &slow, &times, Stabilization::Follow).unwrap();
    let kept = angle_between(&follow[100], &follow[0]);
    assert!(
        kept < 3.0,
        "follow did not follow the slow turn: {kept:.2} degrees"
    );
    // A fast shake: +-3 degrees at 4 Hz, no net turn. Away from the ends of the clip (Insta360 does not smooth the
    // first and the last sample), follow turns the lock view by an almost constant heading.
    let shake = turning_imu(20.0, |t| {
        3.0 * 2.0 * std::f64::consts::PI * 4.0 * (2.0 * std::f64::consts::PI * 4.0 * t).cos()
    });
    let follow = frame_orientations(&t, &shake, &times, Stabilization::Follow).unwrap();
    let lock = frame_orientations(&t, &shake, &times, Stabilization::Lock).unwrap();
    let turn = |k: usize| math::mul(&math::transpose(&lock[k]), &follow[k]);
    let worst = (36..109)
        .map(|k| angle_between(&turn(k), &turn(72)))
        .fold(0.0, f64::max);
    assert!(worst < 0.5, "follow kept {worst:.2} degrees of the shake");
}

#[test]
fn follow_goes_through_more_than_one_full_turn() {
    // Two turns in one direction: 60 degrees per second for 12 s. The smoothing keeps a constant rate, thus the view
    // must not turn relative to the camera at any frame. (From 120 degrees per second, the mean over 3 s goes around
    // the full circle and has no direction.)
    let t = trailer_for(26.0);
    let turns = turning_imu(26.0, |_| 60.0);
    let times: Vec<f64> = (0..289)
        .map(|i| 13_000_000.0 + i as f64 * 1e6 / 24.0)
        .collect();
    let follow = frame_orientations(&t, &turns, &times, Stabilization::Follow).unwrap();
    let worst = follow
        .iter()
        .map(|frame| angle_between(frame, &follow[144]))
        .fold(0.0, f64::max);
    assert!(worst < 3.0, "follow turned {worst:.1} degrees");
}

#[test]
fn follow_averages_the_heading_over_3_s() {
    // A slow swing: +-5 degrees with a period of 3 s. The centred box filter of 3 s (one period) removes it; the
    // 3-tap passes alone keep approximately 2 degrees.
    let t = trailer_for(20.0);
    let swing = turning_imu(20.0, |t| {
        let w = 2.0 * std::f64::consts::PI / 3.0;
        5.0 * w * (w * t).cos()
    });
    let follow = frame_orientations(&t, &swing, &frame_times(), Stabilization::Follow).unwrap();
    let lock = frame_orientations(&t, &swing, &frame_times(), Stabilization::Lock).unwrap();
    // Follow turns the lock view by the smoothed heading: with the swing removed, that turn follows the swing.
    let turn = |k: usize| math::mul(&math::transpose(&lock[k]), &follow[k]);
    assert!(angle_between(&lock[54], &lock[72]) > 4.0);
    let worst = (40..105)
        .map(|k| angle_between(&turn(k), &turn(72)))
        .fold(0.0, f64::max);
    assert!(
        worst < 0.5,
        "follow kept {worst:.2} degrees of the slow swing"
    );
}

#[test]
fn follow_looks_along_lens_1_and_uses_one_sample_per_frame() {
    // A camera that does not turn: the view centre (output -z) is the axis of lens 1 (camera +z), within the
    // calibration of the lenses.
    let t = trailer_for(20.0);
    let still = turning_imu(20.0, |_| 0.0);
    let follow = frame_orientations(&t, &still, &frame_times(), Stabilization::Follow).unwrap();
    let centre = math::apply(&follow[72], &[0.0, 0.0, -1.0]);
    assert!(centre[2] > 0.99, "the view looks along {centre:?}");
    // The heading is the one of the ray to the centre of the lens 1 image (pixel 499.5 of 1000), not the one of
    // the lens axis. Both headings in the world frame (the lock view), about its vertical y axis.
    let model = LensModel::new(&t, 1000, math::IDENTITY).unwrap();
    let (mut yaw, mut pitch) = (0.0f64, 0.0f64);
    for _ in 0..50 {
        let dir = |yaw: f64, pitch: f64| {
            [
                yaw.sin() * pitch.cos(),
                pitch.sin(),
                yaw.cos() * pitch.cos(),
            ]
        };
        let r = model.ray(&dir(yaw, pitch));
        let (ry, rp) = (
            model.ray(&dir(yaw + 1e-6, pitch)),
            model.ray(&dir(yaw, pitch + 1e-6)),
        );
        let j = [
            [(ry.u[1] - r.u[1]) / 1e-6, (rp.u[1] - r.u[1]) / 1e-6],
            [(ry.v[1] - r.v[1]) / 1e-6, (rp.v[1] - r.v[1]) / 1e-6],
        ];
        let (du, dv) = (r.u[1] - 499.5, r.v[1] - 499.5);
        let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
        yaw -= (j[1][1] * du - j[0][1] * dv) / det;
        pitch -= (j[0][0] * dv - j[1][0] * du) / det;
    }
    let lock = frame_orientations(&t, &still, &frame_times(), Stabilization::Lock).unwrap();
    let to_world = math::transpose(&lock[72]);
    let ray = [
        yaw.sin() * pitch.cos(),
        pitch.sin(),
        yaw.cos() * pitch.cos(),
    ];
    let (view, lens) = (
        math::apply(&to_world, &centre),
        math::apply(&to_world, &ray),
    );
    let (view, lens) = (view[0].atan2(view[2]), lens[0].atan2(lens[2]));
    assert!(
        (view - lens).abs().to_degrees() < 0.02,
        "view heading {view} is not the lens 1 heading {lens}"
    );
    // The filter has one sample for each frame: with 8 frames, the box window (35 samples) is too long, and only
    // the 3-tap passes smooth. A turn between frames 3 and 4 then stays a smooth step, not a jump.
    let step = turning_imu(20.0, |t| {
        if (12.10..12.18).contains(&t) {
            300.0
        } else {
            0.0
        }
    });
    let few: Vec<f64> = (0..8)
        .map(|i| 13_000_000.0 + i as f64 * 1e6 / 24.0)
        .collect();
    let follow = frame_orientations(&t, &step, &few, Stabilization::Follow).unwrap();
    let lock = frame_orientations(&t, &step, &few, Stabilization::Lock).unwrap();
    let turn = |k: usize| {
        angle_between(
            &math::mul(&math::transpose(&lock[k]), &follow[k]),
            &math::mul(&math::transpose(&lock[0]), &follow[0]),
        )
    };
    let turns: Vec<f64> = (0..8).map(turn).collect();
    assert!(
        turns[1] > 0.5 && turns[6] > 0.5 && turns[6] < 23.5,
        "{turns:?}"
    );
}

/// An exposure table: entry i ends at 5 s + i * 40 ms + `shift_us`, with the exposure time `duration(i)` (s).
fn exposure_table(count: u64, shift_us: u64, duration: impl Fn(u64) -> f64) -> Vec<u8> {
    let mut table = Vec::new();
    for i in 0..count {
        table.extend((5_000_000 + i * 40_000 + shift_us).to_le_bytes());
        table.extend(duration(i).to_le_bytes());
    }
    table
}

/// A trailer without IMU data, with the attitude of the camera (record 0x1800): (time s, quaternion w x y z).
fn attitude_trailer(samples: &[(f64, [f64; 4])]) -> Trailer {
    let bytes: Vec<u8> = samples
        .iter()
        .flat_map(|(t, q)| [*t, q[0], q[1], q[2], q[3]])
        .flat_map(f64::to_le_bytes)
        .collect();
    parse_trailer(&trailer(&[
        record(0x1800, &bytes),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 2_000_000),
        ]),
    ]))
    .unwrap()
}

#[test]
fn a_timelapse_levels_with_the_attitude_of_the_camera_and_locks_the_heading() {
    // An upright, still camera: the same level as an upright camera with IMU data (gravity along -x of the IMU).
    let upright = [1.0, 0.0, 0.0, 0.0];
    let still = attitude_trailer(&[(1.0, upright), (3.0, upright)]);
    let imu = parse_trailer(&trailer(&[
        record(0x300, &imu_samples(2, 1000, [-1024, 0, 0], 1_000_000)),
        metadata(&[field_bytes(5, OFFSET.as_bytes())]),
    ]))
    .unwrap();
    let level = orientation(&imu).unwrap();
    let from_attitude = orientation(&still).unwrap();
    assert!(angle_between(&from_attitude, &level) < 1e-9);
    assert!(Stitcher::new(still).unsupported_reason().is_none());
    // A camera tilted 10 degrees about a horizontal axis that turns 30 degrees about the vertical between 2 s and 3 s.
    let (ts, tc) = (5f64).to_radians().sin_cos();
    let turn = |degrees: f64| {
        let (s, c) = (degrees.to_radians() / 2.0).sin_cos();
        // The turn about the world z, then the tilt about the camera x: q = q_tilt * q_turn (w x y z).
        [tc * c, ts * c, -ts * s, tc * s]
    };
    let t = attitude_trailer(&[(0.5, upright), (2.0, turn(0.0)), (3.0, turn(30.0))]);
    let times = [2_000_000.0, 3_000_000.0];
    let lock = frame_orientations(&t, &Imu::default(), &times, Stabilization::Lock).unwrap();
    // The view turns 30 degrees, and the horizon stays level: the output vertical is the same camera direction.
    assert!((angle_between(&lock[0], &lock[1]) - 30.0).abs() < 1e-6);
    let up = |m: &math::Mat3| math::apply(m, &[0.0, 1.0, 0.0]);
    assert!(math::dot(&up(&lock[0]), &up(&lock[1])) > 1.0 - 1e-12);
    // The first sample is from the previous recording: the level comes from the first frame, not from it.
    assert!(angle_between(&orientation(&t).unwrap(), &lock[0]) < 1e-9);
    // A file without IMU data and without an attitude cannot be stitched.
    let none = parse_trailer(&trailer(&[metadata(&[field_bytes(5, OFFSET.as_bytes())])])).unwrap();
    assert!(Stitcher::new(none).unsupported_reason().is_some());
}

#[test]
fn the_attitude_needs_unit_quaternions_with_times_that_increase() {
    let q = [1.0, 0.0, 0.0, 0.0];
    // Not a unit quaternion (2 s), earlier than the sample before (1.2 s), and not a number: not used.
    let t = attitude_trailer(&[
        (1.0, q),
        (2.0, [2.0, 0.0, 0.0, 0.0]),
        (1.5, q),
        (1.2, q),
        (3.0, q),
        (f64::NAN, q),
    ]);
    let times: Vec<f64> = t.attitude.unwrap().iter().map(|a| a.time_us).collect();
    assert_eq!(times, [1e6, 1.5e6, 3e6]);
    assert!(attitude_trailer(&[(1.0, q)]).attitude.is_none());
}

#[test]
fn one_wrong_late_time_in_the_attitude_does_not_stop_the_attitude() {
    let q = [1.0, 0.0, 0.0, 0.0];
    for wrong in [0, 3] {
        let mut samples: Vec<_> = (0..8).map(|n| (1.0 + f64::from(n), q)).collect();
        samples[wrong].0 = 3600.0;
        let times: Vec<f64> = (attitude_trailer(&samples).attitude.unwrap().iter())
            .map(|sample| sample.time_us)
            .collect();
        samples.remove(wrong);
        let want: Vec<f64> = samples.iter().map(|sample| sample.0 * 1e6).collect();
        assert_eq!(times, want, "sample {wrong}");
    }
}

#[test]
fn a_time_shift_takes_the_exposure_of_each_recorded_capture_time() {
    // The camera captured 10 frames and kept 3 of them (entries 1, 4 and 9). The exposure of each is its own.
    let table = exposure_table(10, 0, |i| 0.001 * (i + 1) as f64);
    let file = |times: &[u64]| {
        let bytes: Vec<u8> = times.iter().flat_map(|t| t.to_le_bytes()).collect();
        parse_trailer(&trailer(&[
            record(0x400, &table),
            record(0x600, &bytes),
            metadata(&[
                field_bytes(5, OFFSET.as_bytes()),
                field_varint(24, 5_040_000),
                field_bytes(26, &field_varint(1, 9)),
                field_f64(28, 1.6),
            ]),
        ]))
        .unwrap()
    };
    let t = file(&[5_040_000, 5_160_000, 5_360_000]);
    assert!(t.is_time_shift());
    assert!(uses_recorded_frame_times(&t, 3));
    let expected = [
        5_040_000.0 - 1_000.0 + 1_600.0,
        5_160_000.0 - 2_500.0 + 1_600.0,
        5_360_000.0 - 5_000.0 + 1_600.0,
    ];
    assert_eq!(frame_times_us(&t, 3, 25.0), expected);
    // Both lenses have the same times: the file has no exposure table of lens 1.
    assert_eq!(lens_frame_times_us(&t, 3, 25.0)[1], expected);
    // A time that is not in the exposure table is used without the half exposure.
    assert_eq!(
        frame_times_us(&file(&[5_040_000, 5_170_000]), 2, 25.0)[1],
        5_170_000.0 + 1_600.0
    );
    // Too few times, or times that do not increase: the consecutive exposures give the times, as for a usual video.
    for times in [
        &[5_040_000, 5_160_000][..],
        &[5_040_000, 5_360_000, 5_160_000],
    ] {
        let t = file(times);
        assert_eq!(
            frame_times_us(&t, 3, 25.0)[1],
            5_080_000.0 - 1_500.0 + 1_600.0
        );
    }
}

#[test]
fn a_rolling_shutter_time_or_a_gyro_delay_that_is_not_possible_is_not_used() {
    let read = |sweep, delay| {
        let fields = metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_f64(25, sweep),
            field_f64(28, delay),
        ]);
        let t = parse_trailer(&trailer(&[fields])).unwrap();
        (t.rolling_shutter_ms, t.gyro_delay_ms)
    };
    assert_eq!(read(1000.0, -1000.0), (1000.0, -1000.0));
    for wrong in [1000.1, 1e306, f64::INFINITY, f64::NAN] {
        assert_eq!(read(wrong, wrong), (0.0, 0.0));
        assert_eq!(read(-wrong, -wrong), (0.0, 0.0));
    }
}

#[test]
fn frame_times_are_the_middle_of_each_exposure_plus_the_gyro_delay() {
    // 10 entries; the first video frame is the entry that ends at the first-frame time (entry 2).
    let table = exposure_table(10, 0, |i| if i == 3 { 0.004 } else { 0.01 });
    let fields = || {
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 5_080_000),
            field_f64(25, 21.244),
            field_f64(28, 1.6),
        ])
    };
    let t = parse_trailer(&trailer(&[record(0x400, &table), fields()])).unwrap();
    assert_eq!((t.rolling_shutter_ms, t.gyro_delay_ms), (21.244, 1.6));
    // The table must have an entry for each frame from the first frame.
    assert!(uses_exposure_table(&t, 8));
    assert!(!uses_exposure_table(&t, 9));
    assert!(!uses_exposure_table(&t, 0));
    // The middle of the exposure (end - duration / 2) plus 1.6 ms.
    let times = frame_times_us(&t, 8, 25.0);
    assert_eq!(times.len(), 8);
    assert_eq!(times[0], 5_080_000.0 - 5_000.0 + 1_600.0);
    assert_eq!(times[1], 5_120_000.0 - 2_000.0 + 1_600.0);
    assert_eq!(times[7], 5_360_000.0 - 5_000.0 + 1_600.0);
    // More frames than the table: the first-frame time and the frame rate.
    let times = frame_times_us(&t, 9, 25.0);
    assert_eq!((times[0], times[1]), (5_081_600.0, 5_121_600.0));
    // Lens 1 uses its own table if the file has one, else the times of lens 0.
    let [lens0, lens1] = lens_frame_times_us(&t, 8, 25.0);
    assert_eq!(lens0, lens1);
    let other = exposure_table(10, 100, |_| 0.01);
    let t = parse_trailer(&trailer(&[
        record(0x400, &table),
        record(0xc00, &other),
        fields(),
    ]))
    .unwrap();
    let [lens0, lens1] = lens_frame_times_us(&t, 8, 25.0);
    assert_eq!(lens1[0], lens0[0] + 100.0);
    assert_eq!(lens1[1], 5_120_100.0 - 5_000.0 + 1_600.0);
    // A table with a time that does not increase, or a duration that is not valid, is not used.
    let mut repeated = table.clone();
    repeated[16..24].copy_from_slice(&1u64.to_le_bytes());
    for bad in [
        exposure_table(10, 0, |i| if i == 4 { f64::NAN } else { 0.01 }),
        exposure_table(10, 0, |i| if i == 4 { -0.01 } else { 0.01 }),
        exposure_table(10, 0, |i| if i == 4 { 1e303 } else { 0.01 }),
        repeated,
    ] {
        let t = parse_trailer(&trailer(&[record(0x400, &bad), fields()])).unwrap();
        assert!(t.exposures.is_none());
    }
}

#[test]
fn the_full_imu_reader_reads_past_two_minutes_and_averages_to_250_hz() {
    // 200 s at 1 kHz, the first frame at 1 s: the trailer reader keeps only about 121 s.
    let samples = imu_samples(200_000, 1000, [0, 0, -1024], 1_000_000);
    let bytes = trailer(&[
        record(0x300, &samples),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 1_000_000),
        ]),
    ]);
    let t = parse_trailer(&bytes).unwrap();
    assert!(t.imu.as_ref().unwrap().len() < 125_000);
    let full = read_imu(&mut [(std::io::Cursor::new(&bytes), &t)]).unwrap();
    // 1 kHz averaged in groups of 4.
    assert_eq!(full.len(), 50_000);
    assert_eq!(full.ts[0], 1_000_000.0 + 3000.0);
    assert!(*full.ts.last().unwrap() > 200_000_000.0);
    assert_eq!(
        &full.raw[..6],
        &[32768, 32768, 32768 - 1024, 32768, 32768, 32768]
    );
}

#[test]
fn the_averaged_imu_stream_gives_the_rotations_of_the_sensor_rate_stream() {
    // A camera that stands still, and turns at 300 degrees per second from a time between two frames. The rotations
    // of the 250 Hz stream must agree with the 1 kHz stream: a time error of 1.5 ms is an error of 0.45 degrees.
    let raw = turning_imu(20.0, |t| if t < 13.02 { 0.0 } else { 300.0 });
    let mut samples = Vec::new();
    for (ts, values) in raw.ts.iter().zip(raw.raw.chunks(6)) {
        samples.extend((*ts as u64).to_le_bytes());
        samples.extend(values.iter().flat_map(|v| v.to_le_bytes()));
    }
    let bytes = trailer(&[
        record(0x300, &samples),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 13_000_000),
        ]),
    ]);
    let mut t = parse_trailer(&bytes).unwrap();
    t.acc_range = 8.0;
    t.gyro_range = 2000.0;
    let averaged = read_imu(&mut [(std::io::Cursor::new(&bytes), &t)]).unwrap();
    assert_eq!(averaged.len(), raw.len() / 4);
    let rotations = |imu| frame_orientations(&t, imu, &frame_times(), Stabilization::Lock).unwrap();
    for (frame, (a, b)) in rotations(&averaged).iter().zip(rotations(&raw)).enumerate() {
        let error = angle_between(a, &b);
        assert!(error < 0.02, "frame {frame} is {error:.3} degrees off");
    }
}

#[test]
fn one_wrong_time_in_the_motion_data_does_not_change_the_level() {
    // 20 s of a camera that turns slowly, with noise on the accelerometer: a short gravity window shows as a shaking level.
    let file = |wrong: Option<(usize, i64)>| {
        let mut samples = imu_samples(20_000, 1000, [0, 0, -4096], 101_000_000);
        for (i, sample) in samples.chunks_mut(20).enumerate() {
            for k in 0..3 {
                let noise = (((i * 7919 + k * 104_729) * 2_654_435_761) >> 7) % 801;
                let raw = u16::from_le_bytes([sample[8 + k * 2], sample[9 + k * 2]]);
                let raw = raw + noise as u16 - 400;
                sample[8 + k * 2..10 + k * 2].copy_from_slice(&raw.to_le_bytes());
            }
            sample[18..20].copy_from_slice(&(32768u16 + 200).to_le_bytes());
            if let Some((_, change)) = wrong.filter(|&(at, _)| at == i) {
                let time = 101_000_000 + i as i64 * 1000 + change;
                sample[..8].copy_from_slice(&time.to_le_bytes());
            }
        }
        trailer(&[
            record(0x300, &samples),
            metadata(&[
                field_bytes(5, OFFSET.as_bytes()),
                field_varint(24, 113_000_000),
            ]),
        ])
    };
    // The frames from 12 s to 18 s of the motion data: with the full stream, and with the part that `Trailer` keeps.
    let times: Vec<f64> = frame_times().iter().map(|t| t + 100e6).collect();
    let rotations = |wrong| {
        let bytes = file(wrong);
        let t = parse_trailer(&bytes).unwrap();
        let full = read_imu(&mut [(std::io::Cursor::new(&bytes), &t)]).unwrap();
        let mut all = frame_orientations(&t, &full, &times, Stabilization::Lock).unwrap();
        let part = t.imu.as_ref().unwrap();
        all.extend(frame_orientations(&t, part, &times, Stabilization::Lock).unwrap());
        all.push(orientation(&t).unwrap());
        all
    };
    let clean = rotations(None);
    // (sample, change of its time in us)
    for wrong in [
        (0, -100_000_000),
        (0, 4_050_000),
        (0, 3_600_000_000),
        (5_000, 500_000),
        (5_000, 3_600_000_000),
        (5_000, -50_000_000),
        (4_095, 3_600_000_000),
        (4_096, 3_600_000_000),
        (15_000, 3_600_000_000),
        (19_999, 3_600_000_000),
    ] {
        let error = clean
            .iter()
            .zip(rotations(Some(wrong)))
            .map(|(a, b)| angle_between(a, &b))
            .fold(0.0, f64::max);
        println!("{wrong:?}: {error:.4} degrees");
        assert!(error < 0.05, "{wrong:?}: {error:.3} degrees off");
    }
}

#[test]
fn lock_and_follow_refuse_an_imu_stream_that_is_too_short() {
    let t = trailer_for(20.0);
    let imu = turning_imu(0.001, |_| 15.0);
    for mode in [Stabilization::Lock, Stabilization::Follow] {
        assert!(matches!(
            frame_orientations(&t, &imu, &frame_times(), mode),
            Err(Error::Unsupported(_))
        ));
    }
    assert!(frame_orientations(&t, &imu, &frame_times(), Stabilization::Off).is_ok());
}

#[test]
fn the_full_imu_reader_removes_the_still_bias_at_the_sensor_rate() {
    // A tripod at 1 kHz with a gyroscope z bias of 8 raw units (0.49 degree per second). As Insta360, the
    // statistic gets the first 2000 samples first, thus the bias goes from the second sample. The first group
    // of 4 keeps the first sample: 8 / 4 = 2 units.
    let mut samples = imu_samples(4000, 1000, [0, 0, -1024], 1_000_000);
    for i in 0..4000 {
        samples[i * 20 + 18..i * 20 + 20].copy_from_slice(&32776u16.to_le_bytes());
    }
    let bytes = trailer(&[
        record(0x300, &samples),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 1_000_000),
        ]),
    ]);
    let full = read_imu(&mut [(
        std::io::Cursor::new(&bytes),
        &parse_trailer(&bytes).unwrap(),
    )])
    .unwrap();
    assert!(full.gyro_bias_removed);
    let z: Vec<u16> = full.raw.chunks(6).map(|s| s[5]).collect();
    assert_eq!(z[0], 32770);
    assert!(z[1..].iter().all(|&v| v == 32768), "{:?}", &z[..8]);

    // A sample at the end of the gyroscope range is not usable: the statistic and the stream do not get it. Else
    // these samples would make the camera look not still, and turn it.
    for i in (50..4000).step_by(100) {
        samples[i * 20 + 14..i * 20 + 16].copy_from_slice(&0u16.to_le_bytes());
    }
    let bytes = trailer(&[
        record(0x300, &samples),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 1_000_000),
        ]),
    ]);
    let full = read_imu(&mut [(
        std::io::Cursor::new(&bytes),
        &parse_trailer(&bytes).unwrap(),
    )])
    .unwrap();
    // The stream does not get an unusable sample (as Insta360): its group has the mean of the other 3 samples.
    // With the sample, the x mean of its group would be 3/4 of 32768: a turn of 500 degrees/s for 4 ms.
    for (g, s) in full.raw.chunks(6).enumerate().skip(1) {
        assert_eq!((s[3], s[5]), (32768, 32768), "group {g}");
    }
}

#[test]
fn the_full_imu_reader_averages_without_a_rounding_bias() {
    // 1 kHz, thus groups of 4. In each group, the gyroscope z value is 0, 1, 1, 1 (mean 0.75) and the gyroscope x
    // value is 0, 0, 0, 1 (mean 0.25). Each channel has its own remainder. The camera turns at 6 degrees per
    // second about y, thus it is not still, and the reader does not remove a bias.
    let mut samples = imu_samples(4000, 1000, [0, 0, -1024], 1_000_000);
    for i in 0..4000 {
        samples[i * 20 + 16..i * 20 + 18].copy_from_slice(&32868u16.to_le_bytes());
        if i % 4 >= 1 {
            samples[i * 20 + 18..i * 20 + 20].copy_from_slice(&32769u16.to_le_bytes());
        }
        if i % 4 == 3 {
            samples[i * 20 + 14..i * 20 + 16].copy_from_slice(&32769u16.to_le_bytes());
        }
    }
    let bytes = trailer(&[
        record(0x300, &samples),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 1_000_000),
        ]),
    ]);
    let full = read_imu(&mut [(
        std::io::Cursor::new(&bytes),
        &parse_trailer(&bytes).unwrap(),
    )])
    .unwrap();
    let mean = |k: usize| {
        full.raw
            .chunks(6)
            .map(|s| s[k] as f64 - 32768.0)
            .sum::<f64>()
            / full.len() as f64
    };
    assert!(
        (mean(5) - 0.75).abs() < 0.01,
        "gyroscope z mean {}",
        mean(5)
    );
    assert!(
        (mean(3) - 0.25).abs() < 0.01,
        "gyroscope x mean {}",
        mean(3)
    );
}

#[test]
fn lock_also_stabilizes_a_short_clip() {
    // 4 s of IMU: shorter than the 10 s gravity window of a photo. 20 degrees per second.
    let t = trailer_for(4.0);
    let imu = turning_imu(4.0, |_| 20.0);
    let times: Vec<f64> = (0..48)
        .map(|i| 2_000_000.0 + i as f64 * 1e6 / 24.0)
        .collect();
    let lock = frame_orientations(&t, &imu, &times, Stabilization::Lock).unwrap();
    let turned = angle_between(&lock[47], &lock[0]);
    assert!(
        (turned - 47.0 / 24.0 * 20.0).abs() < 1.0,
        "lock turned {turned:.2} degrees"
    );
}

#[test]
fn the_sweep_covers_only_the_band_of_a_bullet_time_stream() {
    let mut t = trailer_for(20.0);
    // The crop of a Bullet Time recording: the lower half of the square.
    t.window_crop = Some([5376.0, 5376.0, 5312.0, 2656.0, 0.0, 1328.0]);
    let imu = turning_imu(20.0, |_| 15.0);
    let times = frame_times();
    let frames = frame_orientations(&t, &imu, &times, Stabilization::Lock).unwrap();
    let lenses = [times.clone(), times];
    let rows = rolling_rotations(&t, &imu, &frames, &lenses, 100_000.0, 5).unwrap();
    for (frame, [lens0, _]) in frames.iter().zip(&rows).step_by(20) {
        // The band is from the middle row to the last row: the full turn of 1.5 degrees.
        let sweep = angle_between(&lens0[4], &lens0[2]);
        assert!((sweep - 1.5).abs() < 0.05, "{sweep:.3} degrees");
        // The centre of the band is at the frame time.
        assert!(angle_between(&lens0[3], frame) < 1e-4);
    }
}

#[test]
fn a_fast_turn_has_its_angle_at_the_time_of_the_motion_data() {
    // The camera is still, then it turns with 300 degrees per second from 13.5 s. One frame is before the turn, one is
    // 0.1 s into it: 30 degrees. Motion data that is 1 ms late gives 29.7 degrees.
    let t = trailer_for(20.0);
    let imu = turning_imu(20.0, |t| if t >= 13.5 { 300.0 } else { 0.0 });
    let times = [14_400_000.0, 14_600_000.0];
    let lock = frame_orientations(&t, &imu, &times, Stabilization::Lock).unwrap();
    let turned = angle_between(&lock[1], &lock[0]);
    assert!((turned - 30.0).abs() < 0.1, "{turned:.3} degrees");
}

#[test]
fn the_stitcher_gives_the_rows_the_rolling_shutter_time_of_the_file() {
    let mut t = trailer_for(20.0);
    // The time of the file is in milliseconds. At 15 degrees per second, a sweep of 100 ms is 1.5 degrees.
    t.rolling_shutter_ms = 100.0;
    let imu = turning_imu(20.0, |_| 15.0);
    let stitcher = Stitcher::new(t);
    let motions = stitcher
        .frame_motions(&imu, 48, 24.0, Stabilization::Lock, true)
        .unwrap();
    let rows = &motions[24].rows[0];
    let sweep = angle_between(&rows[rows.len() - 1], &rows[0]);
    assert!((sweep - 1.5).abs() < 0.05, "{sweep:.3} degrees");
    // Without the correction, there are no rows.
    let fixed = stitcher
        .frame_motions(&imu, 48, 24.0, Stabilization::Lock, false)
        .unwrap();
    assert!(fixed[24].rows[0].is_empty());
}

#[test]
fn motion_data_without_six_values_for_each_time_is_an_error() {
    let mut t = trailer_for(20.0);
    let mut imu = turning_imu(20.0, |_| 15.0);
    let times = frame_times();
    let frames = frame_orientations(&t, &imu, &times, Stabilization::Lock).unwrap();
    imu.raw.pop();
    let lock = frame_orientations(&t, &imu, &times, Stabilization::Lock);
    assert!(matches!(lock, Err(Error::InvalidArgument(_))));
    let rows = rolling_rotations(&t, &imu, &frames, &[times.clone(), times.clone()], 1e5, 5);
    assert!(matches!(rows, Err(Error::InvalidArgument(_))));
    imu.raw.clear();
    t.imu = Some(imu);
    let off = frame_orientations(&t, &Imu::default(), &times, Stabilization::Off);
    assert!(matches!(off, Err(Error::InvalidArgument(_))));
}

#[test]
fn rolling_rotations_span_the_sweep_around_the_frame_time() {
    let t = trailer_for(20.0);
    // 15 degrees per second: a sweep of 100 ms turns the camera by 1.5 degrees.
    let imu = turning_imu(20.0, |_| 15.0);
    let times = frame_times();
    let lens1: Vec<f64> = times.iter().map(|t| t + 2_000.0).collect();
    for mode in [Stabilization::Lock, Stabilization::Off] {
        let frames = frame_orientations(&t, &imu, &times, mode).unwrap();
        let rows = rolling_rotations(
            &t,
            &imu,
            &frames,
            &[times.clone(), lens1.clone()],
            100_000.0,
            5,
        )
        .unwrap();
        assert_eq!(rows.len(), frames.len());
        for (frame, [lens0, lens1]) in frames.iter().zip(&rows).step_by(20) {
            assert_eq!((lens0.len(), lens1.len()), (5, 5));
            // A video keeps the rows of each frame for the whole run: no unused capacity.
            assert_eq!((lens0.capacity(), lens1.capacity()), (5, 5));
            // The middle row is at the frame time: the frame rotation itself for lens 0.
            assert!(angle_between(&lens0[2], frame) < 1e-4, "{mode:?}");
            // The first and the last row: the turn of the camera in the sweep, 1.5 degrees.
            let sweep = angle_between(&lens0[4], &lens0[0]);
            assert!((sweep - 1.5).abs() < 0.05, "{mode:?}: {sweep:.3} degrees");
            // Lens 1 is 2 ms later: 0.03 degrees.
            let later = angle_between(&lens1[2], &lens0[2]);
            assert!((later - 0.03).abs() < 0.01, "{mode:?}: {later:.4} degrees");
        }
    }
    // The last row is later than the first: it is the rotation of Lock 50 ms after the frame.
    let lock = frame_orientations(&t, &imu, &times, Stabilization::Lock).unwrap();
    let after: Vec<f64> = times.iter().map(|t| t + 50_000.0).collect();
    let later = frame_orientations(&t, &imu, &after, Stabilization::Lock).unwrap();
    let rows = rolling_rotations(
        &t,
        &imu,
        &lock,
        &[times.clone(), times.clone()],
        100_000.0,
        5,
    )
    .unwrap();
    assert!(angle_between(&rows[10][0][4], &later[10]) < 1e-4);
    // No sweep or no IMU: no rows.
    assert!(
        rolling_rotations(&t, &imu, &lock, &[times.clone(), times.clone()], 0.0, 5).unwrap()[0][0]
            .is_empty()
    );
    assert!(
        rolling_rotations(&t, &Imu::default(), &lock, &[times.clone(), times], 1e5, 5).unwrap()[0]
            [0]
        .is_empty()
    );
}

/// The camera data of a part of a recording: the motion samples `samples` (one each ms from 1 s, with a gyroscope bias
/// of 8 raw units), the entries `entries` of `exposure_table` and the first frame.
fn part(samples: std::ops::Range<usize>, entries: std::ops::Range<usize>, first: u64) -> Vec<u8> {
    turning_part(0, samples, entries, first)
}

/// As `part`, with a camera that turns: `turn` raw units of the gyroscope.
fn turning_part(
    turn: u16,
    samples: std::ops::Range<usize>,
    entries: std::ops::Range<usize>,
    first: u64,
) -> Vec<u8> {
    let start = 1_000_000 + samples.start as u64 * 1000;
    let mut imu = imu_samples(samples.len(), 1000, [0, 0, -1024], start);
    for sample in imu.chunks_mut(20) {
        sample[18..20].copy_from_slice(&(32776 + turn).to_le_bytes());
    }
    let table =
        |shift| exposure_table(500, shift, |_| 0.01)[entries.start * 16..entries.end * 16].to_vec();
    trailer(&[
        record(0x300, &imu),
        record(0x400, &table(0)),
        record(0xc00, &table(11)),
        metadata(&[
            field_bytes(5, OFFSET.as_bytes()),
            field_varint(24, 5_000_000 + first * 40_000),
            field_varint(154, if first == 0 { 3000 } else { 0 }),
            field_varint(155, if first == 0 { 0 } else { 2000 }),
        ]),
    ])
}

#[test]
fn the_camera_data_of_two_parts_is_that_of_one_recording() {
    let whole = part(0..20_000, 0..400, 0);
    let (a, b) = (part(0..11_003, 0..175, 0), part(6501..20_000, 90..400, 100));
    let mut joined = parse_trailer(&a).unwrap();
    let next = parse_trailer(&b).unwrap();
    let imu = read_imu(&mut [
        (std::io::Cursor::new(&a), &joined),
        (std::io::Cursor::new(&b), &next),
    ])
    .unwrap();
    joined.join_next_part(&next, 100, 25.0).unwrap();
    let want = parse_trailer(&whole).unwrap();
    assert_eq!(joined.exposures, want.exposures);
    assert_eq!(joined.exposures_lens1, want.exposures_lens1);
    assert_eq!(joined.first_frame_us, want.first_frame_us);
    assert_eq!(joined.trim_ms, [3000, 2000]);
    // The bias of the still camera also continues: the second part does not start its search again.
    let want = read_imu(&mut [(std::io::Cursor::new(&whole), &want)]).unwrap();
    assert_eq!(imu.ts, want.ts);
    assert_eq!(imu.raw, want.raw);
}

#[test]
fn a_file_that_does_not_continue_the_recording_is_refused() {
    let first = parse_trailer(&part(0..11_000, 0..175, 0)).unwrap();
    let next = parse_trailer(&part(6501..20_000, 90..400, 100)).unwrap();
    let refused = |first: &Trailer, next: &Trailer, frames: usize| {
        let error = first.clone().join_next_part(next, frames, 25.0);
        error.unwrap_err().to_string()
    };
    // The camera stopped after frame 50.
    let mut stopped = first.clone();
    stopped.exposures.as_mut().unwrap().truncate(60);
    // The same file, the wrong order, and a recording that starts 2 s after the end.
    for (a, b, frames) in [
        (&first, &first, 100),
        (&next, &first, 300),
        (&stopped, &next, 50),
    ] {
        let error = refused(a, b, frames);
        assert!(error.contains("not the next part"), "{error}");
    }
    let mut other = next.clone();
    other.camera = Some("Insta360 X4".to_string());
    assert!(refused(&first, &other, 100).contains("other camera"));
    let mut lapse = next.clone();
    lapse.frame_times = Some(vec![9_000_000.0]);
    assert!(refused(&first, &lapse, 100).contains("TimeShift"));
    // One file without an exposure table: the frame rate gives the times of all frames.
    let mut without = next;
    without.exposures = None;
    let mut joined = first;
    joined.join_next_part(&without, 100, 25.0).unwrap();
    assert!(joined.exposures.is_none());
}

/// A recording part from a trailer without a video: the frame rate gives the times of its frames.
fn recording_part(bytes: Vec<u8>, frame_count: usize) -> RecordingPart<std::io::Cursor<Vec<u8>>> {
    RecordingPart {
        name: format!("a part of {frame_count} frames"),
        trailer: parse_trailer(&bytes).unwrap(),
        file: std::io::Cursor::new(bytes),
        second_lens: None,
        frame_count,
        streams: None,
    }
}

#[test]
fn a_recording_of_two_parts_gives_the_rotations_of_the_whole_recording() {
    let all = RecordingOptions {
        camera_trim: false,
        ..Default::default()
    };
    let open = |parts: &mut [_], options: &RecordingOptions| Recording::open(parts, 25.0, options);
    let whole = open(&mut [recording_part(part(0..20_000, 0..400, 0), 300)], &all).unwrap();
    let mut parts = [
        recording_part(part(0..11_003, 0..175, 0), 100),
        recording_part(part(6501..20_000, 90..400, 100), 200),
    ];
    let joined = open(&mut parts, &all).unwrap();
    assert_eq!((joined.frame_count, joined.first), (300, 0));
    assert_eq!(joined.part_frames, [100, 200]);
    assert!(joined.file_times && joined.to_end);
    assert_eq!(joined.rotations.len(), 300);
    assert!(joined.rotations == whole.rotations);
    assert!(joined.notes.is_empty(), "{:?}", joined.notes);
    // The trim of the camera: 3 s of the first part, 2 s of the last part.
    let trimmed = open(&mut parts, &RecordingOptions::default()).unwrap();
    assert_eq!((trimmed.first, trimmed.rotations.len()), (75, 176));
    assert!(!trimmed.to_end);
    assert!(trimmed.rotations[..] == whole.rotations[75..251]);
    // A time replaces the trim at its end.
    let from = RecordingOptions {
        start: Some(4.0),
        ..Default::default()
    };
    let from = open(&mut parts, &from).unwrap();
    assert_eq!((from.first, from.rotations.len()), (100, 151));
}

#[test]
fn a_recording_has_the_marks_and_the_positions_of_all_its_files() {
    let options = RecordingOptions::default();
    let time = |frame: f64| 5_000_000.0 + frame * 40_000.0;
    let fix = |time_s| GpsFix {
        time_s,
        ms: 0,
        latitude: 50.0,
        longitude: 20.0 + time_s as f64 / 1000.0,
        altitude_m: 200.0,
    };
    let mut parts = [
        recording_part(part(0..11_003, 0..175, 0), 100),
        recording_part(part(6501..20_000, 90..400, 100), 200),
    ];
    parts[0].trailer.highlights = vec![time(-1.0), time(10.0), time(99.0)];
    parts[1].trailer.highlights = vec![time(99.0), time(150.0), time(400.0)];
    parts[0].trailer.gps = Some(vec![fix(100), fix(101)]);
    // The camera can write the entries near the cut in the two files.
    let flicker = [
        (96.0, false),
        (97.0, true),
        (98.0, false),
        (150.0, true),
        (151.0, false),
    ];
    let flicker = flicker.map(|(frame, flag)| (time(frame), flag));
    parts[0].trailer.flicker = Some(flicker[..3].to_vec());
    parts[1].trailer.flicker = Some(flicker.to_vec());
    // The camera repeats the last position at the start of a file.
    parts[1].trailer.gps = Some(vec![fix(101), fix(104)]);
    parts[1].trailer.gps_start_ms = Some(103_000);
    let recording = Recording::open(&mut parts, 25.0, &options).unwrap();
    assert_eq!(recording.highlights_ms(), [400.0, 3960.0, 6000.0]);
    let flicker = recording.stitcher.trailer.flicker_spans_ms();
    assert_eq!(flicker, [[0.0, 3920.0], [1000.0, 6040.0]]);
    let track = recording.gps_track(false);
    let times: Vec<u64> = track.iter().map(|fix| fix.time_s).collect();
    assert_eq!(times, [100, 101, 104]);
    let gpx = recording.gpx(false).unwrap().unwrap();
    assert_eq!(gpx.matches("<trkpt").count(), 3);

    // A TimeShift: a picture each 2 s. A mark 5 s after the first picture is between the pictures 2 and 3.
    let mut shift = recording_part(part(0..20_000, 0..400, 0), 5);
    shift.trailer.frame_times = Some((0..5).map(|n| time(0.0) + f64::from(n) * 2e6).collect());
    shift.trailer.highlights = [-1.0, 0.0, 5.0, 60.0].map(|s| time(0.0) + s * 1e6).to_vec();
    assert_eq!(shift.trailer.highlights_ms(), [0.0, 5000.0, 60_000.0]);
    let recording = Recording::open(&mut [shift], 25.0, &options).unwrap();
    assert_eq!(recording.highlights_ms(), [0.0, 100.0, 160.0]);
}

/// The `moov` box of a video at 25 fps with a frame at each of the places `frames`.
fn moov(frames: &[usize]) -> Vec<u8> {
    let make = |kind: &[u8], body: &[&[u8]]| {
        let body = body.concat();
        [&(8 + body.len() as u32).to_be_bytes(), kind, &body].concat()
    };
    let number = |n: usize| (n as u32).to_be_bytes();
    // Each frame stays to the next one, and the last frame for one place.
    let mut steps: Vec<_> = frames.windows(2).map(|two| two[1] - two[0]).collect();
    steps.push(1);
    let steps: Vec<u8> = steps
        .into_iter()
        .flat_map(|step| [number(1), number(step)].concat())
        .collect();
    let stts = make(b"stts", &[&[0; 4], &number(frames.len()), &steps]);
    let stsd = make(b"stsd", &[&[0; 4], &number(1), &make(b"hvc1", &[])]);
    let minf = make(b"minf", &[&make(b"stbl", &[&stsd, &stts])]);
    let mdhd = make(b"mdhd", &[&[0; 12], &number(25), &[0; 8]]);
    let hdlr = make(b"hdlr", &[&[0; 8], b"vide", &[0; 13]]);
    let mdia = make(b"mdia", &[&mdhd, &hdlr, &minf]);
    make(b"moov", &[&make(b"trak", &[&mdia])])
}

type Part = RecordingPart<std::io::Cursor<Vec<u8>>>;

/// A file with the frames `frames` of a recording of 300 frames. The camera turns 1 degree for each frame.
fn file_of(frames: &[usize], entries: std::ops::Range<usize>) -> Part {
    let first = frames[0];
    // The motion data starts and ends some seconds before and after the frames.
    let end = (frames[frames.len() - 1] * 40 + 7000).min(20_000);
    let start = if first == 0 { 0 } else { first * 40 + 2500 };
    let trailer = turning_part(410, start..end, entries, first as u64);
    let places: Vec<usize> = frames.iter().map(|n| n - first).collect();
    recording_part([moov(&places), trailer].concat(), frames.len())
}

fn without_table(mut file: Part) -> Part {
    file.trailer.exposures = None;
    file
}

/// The frames 0 to `end` without `missing`.
fn without(end: usize, missing: std::ops::Range<usize>) -> Vec<usize> {
    (0..end).filter(|n| !missing.contains(n)).collect()
}

/// The full recording of `parts` from the time `start`.
fn open_from(parts: &mut [Part], start: Option<f64>) -> Result<Recording> {
    let options = RecordingOptions {
        camera_trim: false,
        start,
        ..Default::default()
    };
    Recording::open(parts, 25.0, &options)
}

/// Checks the recording of the files with the frames `frames`: each output frame has the rotation in `whole` of the last
/// frame before it.
fn check_joined(
    parts: &mut [Part],
    frames: &[&[usize]],
    gaps: &[usize],
    whole: &Recording,
    name: &str,
) {
    let joined = open_from(parts, None).unwrap();
    assert_eq!(joined.part_gaps, gaps, "{name}");
    assert_eq!(joined.part_frames.iter().sum::<usize>(), 300, "{name}");
    assert_eq!((joined.frame_count, joined.rotations.len()), (300, 300));
    let frames = frames.concat();
    for (n, rotation) in joined.rotations.iter().enumerate() {
        let shown = frames.iter().rfind(|&&frame| frame <= n).unwrap();
        assert!(*rotation == whole.rotations[*shown], "{name}: frame {n}");
    }
}

#[test]
fn a_long_gap_before_a_file_without_a_usable_table_keeps_the_place_of_the_file_or_is_refused() {
    let whole = open_from(&mut [file_of(&without(300, 0..0), 0..400)], None).unwrap();
    let mut by_rate = [without_table(file_of(&without(300, 0..0), 0..400))];
    let by_rate = open_from(&mut by_rate, None).unwrap();
    let last: Vec<usize> = (100..300).collect();
    let next = || file_of(&last, 90..400);
    // The table of the next file does not have its first frame.
    let no_first = || {
        let mut next = next();
        next.trailer.exposures.as_mut().unwrap().remove(10);
        next
    };
    for end in [60, 90, 98] {
        let first = without(end, 0..0);
        let gaps = [100 - end, 0];
        let frames = [&first[..], &last];
        let mut parts = [file_of(&first, 0..175), without_table(next())];
        check_joined(&mut parts, &frames, &gaps, &by_rate, "no table");
        let mut parts = [file_of(&first, 0..175), no_first()];
        check_joined(&mut parts, &frames, &gaps, &whole, "no first frame");
    }
    // The table of the first file ends one frame before the next file: no table has the place of the next file.
    for next in [without_table(next()), no_first()] {
        let error = open_from(&mut [file_of(&without(60, 0..0), 0..100), next], None);
        let error = error.err().expect("no error").to_string();
        assert!(error.contains("not the next part"), "{error}");
    }
}

#[test]
fn missing_frames_in_a_file_without_a_table_do_not_stop_the_join() {
    let mut whole = [without_table(file_of(&without(300, 0..0), 0..400))];
    let whole = open_from(&mut whole, None).unwrap();
    let last: Vec<usize> = (100..300).collect();
    let first = without(100, 40..70);
    let mut parts = [&first, &last].map(|frames| without_table(file_of(frames, 0..400)));
    check_joined(
        &mut parts,
        &[&first, &last],
        &[0, 0],
        &whole,
        "30 in one file",
    );
    let first = without(100, 40..55);
    let middle: Vec<usize> = (100..200).filter(|n| !(140..155).contains(n)).collect();
    let last: Vec<usize> = (200..300).collect();
    let frames = [&first[..], &middle, &last];
    let mut parts = frames.map(|frames| without_table(file_of(frames, 0..400)));
    check_joined(&mut parts, &frames, &[0, 0, 0], &whole, "15 in two files");
    // A time that is 2 s too long, but the table of the file shows its end.
    let wrong: Vec<usize> = (0..100).map(|n| n + n / 50 * 50).collect();
    let last: Vec<usize> = (100..300).collect();
    let mut parts = [file_of(&wrong, 0..110), file_of(&last, 90..400)];
    let joined = open_from(&mut parts, None).unwrap();
    let whole = open_from(&mut [file_of(&without(300, 0..0), 0..400)], None).unwrap();
    assert_eq!(joined.part_frames, [150, 200]);
    assert!(joined.rotations[150..] == whole.rotations[100..]);
}

#[test]
fn a_table_without_a_frame_of_the_first_file_does_not_move_the_rotations_of_the_next_part() {
    let whole = open_from(&mut [file_of(&without(300, 0..0), 0..400)], None).unwrap();
    let last: Vec<usize> = (100..300).collect();
    let no_entry = |frames: &[usize], entry: usize| {
        let mut file = file_of(frames, 0..175);
        file.trailer.exposures.as_mut().unwrap().remove(entry);
        file
    };
    // The file has the frame 50.
    let mut parts = [no_entry(&without(100, 0..0), 50), file_of(&last, 90..400)];
    let joined = open_from(&mut parts, None).unwrap();
    assert_eq!(joined.part_frames, [100, 200]);
    assert!(joined.rotations[100..] == whole.rotations[100..]);
    // The file does not have the frame 12, and the next file has no table: the frame rate gives the times.
    let mut by_rate = [without_table(file_of(&without(300, 0..0), 0..400))];
    let by_rate = open_from(&mut by_rate, None).unwrap();
    let first = without(100, 12..13);
    let mut parts = [no_entry(&first, 12), without_table(file_of(&last, 90..400))];
    check_joined(
        &mut parts,
        &[&first, &last],
        &[0, 0],
        &by_rate,
        "by the frame rate",
    );
}

#[test]
fn missing_frames_do_not_move_the_rotations_and_the_time_of_the_next_part() {
    let open = |parts: &mut [_], start: Option<f64>| open_from(parts, start).unwrap();
    let part = |samples, entries, first| turning_part(410, samples, entries, first);
    let whole = open(&mut [recording_part(part(0..20_000, 0..400, 0), 300)], None);
    assert!(whole.rotations[98] != whole.rotations[100]);
    // A file with the frames `frames` of the recording.
    let file = |frames: &[usize], trailer: Vec<u8>| {
        let places: Vec<usize> = frames.iter().map(|n| n - frames[0]).collect();
        recording_part([moov(&places), trailer].concat(), frames.len())
    };
    let last: Vec<usize> = (100..300).collect();
    // The frames of the first file, the entries of its table, and the missing frames at its end.
    for (name, frames, entries, gap) in [
        ("none", without(100, 0..0), 0..175, 0),
        ("2 at the end", without(98, 0..0), 0..175, 2),
        (
            "1 in the middle, 1 at the end",
            without(99, 12..13),
            0..175,
            1,
        ),
        ("1.6 s in the middle", without(100, 40..80), 0..175, 0),
        ("1.6 s at the end", without(60, 0..0), 0..175, 40),
        (
            "2 that only the next table has",
            without(98, 0..0),
            0..98,
            2,
        ),
    ] {
        let mut parts = [
            file(&frames, part(0..11_003, entries, 0)),
            file(&last, part(6501..20_000, 90..400, 100)),
        ];
        let joined = open(&mut parts, None);
        assert_eq!(joined.part_frames, [100, 200], "{name}");
        assert_eq!(joined.part_gaps, [gap, 0], "{name}");
        assert_eq!((joined.frame_count, joined.rotations.len()), (300, 300));
        for (n, rotation) in joined.rotations.iter().enumerate() {
            let shown = frames.iter().chain(&last).rfind(|&&frame| frame <= n);
            let want = &whole.rotations[*shown.unwrap()];
            assert!(rotation == want, "{name}: frame {n}");
        }
        assert!(joined.file_times && joined.notes.len() <= 1, "{name}");
        // A range that starts in the gap: the last frame of the first file stays.
        let from = open(&mut parts, Some(3.96));
        assert_eq!((from.first, from.rotations.len()), (99, 201));
        assert!(from.rotations[..] == joined.rotations[99..], "{name}");
    }
    // The table also does not have the frame 12: it has fewer entries than the time has frames.
    let mut first = file(&without(98, 12..13), part(0..11_003, 0..175, 0));
    first.trailer.exposures.as_mut().unwrap().remove(12);
    let next = || file(&last, part(6501..20_000, 90..400, 100));
    let joined = open(&mut [first, next()], None);
    assert_eq!(
        (&joined.part_frames[..], &joined.part_gaps[..]),
        (&[100, 200][..], &[2, 0][..])
    );
    assert!(joined.rotations[100..] == whole.rotations[100..]);
    // Three files, and a gap at the end of two of them.
    let mut parts = [
        file(&without(98, 0..0), part(0..11_003, 0..175, 0)),
        file(
            &(100..197).collect::<Vec<_>>(),
            part(6501..15_000, 90..250, 100),
        ),
        file(
            &(200..300).collect::<Vec<_>>(),
            part(12_000..20_000, 190..400, 200),
        ),
    ];
    let joined = open(&mut parts, None);
    assert_eq!(
        (&joined.part_frames[..], &joined.part_gaps[..]),
        (&[100, 100, 100][..], &[2, 3, 0][..])
    );
    assert!(joined.rotations[100..197] == whole.rotations[100..197]);
    assert!(joined.rotations[200..] == whole.rotations[200..]);
    // Without usable times in the files, each frame of the files is one output frame.
    let wrong: Vec<usize> = (0..98).map(|n| n + n / 50 * 4_000_000_000).collect();
    let trailer = || part(0..11_003, 0..175, 0);
    // The app gives one frame more than the file has.
    let mut too_many = file(&without(97, 0..0), trailer());
    too_many.frame_count = 98;
    for (first, times) in [
        (recording_part(trailer(), 98), true),
        (file(&wrong, trailer()), false),
        (too_many, false),
    ] {
        let joined = open(&mut [first, next()], None);
        assert_eq!((joined.frame_count, joined.file_times), (298, times));
        assert_eq!(
            (&joined.part_frames[..], &joined.part_gaps[..]),
            (&[98, 200][..], &[0, 0][..])
        );
        assert!(joined.rotations[..98] == whole.rotations[..98]);
        assert!(joined.rotations[98..] == whole.rotations[100..]);
    }
    // No table has the missing frames: the next file starts one frame after the end of the first one.
    let mut parts = [
        file(&without(98, 0..0), part(0..11_003, 0..98, 0)),
        file(&last, part(6501..20_000, 100..400, 100)),
    ];
    let joined = open(&mut parts, None);
    assert_eq!(
        (&joined.part_frames[..], &joined.part_gaps[..]),
        (&[98, 200][..], &[0, 0][..])
    );
    assert!(joined.rotations[98..] == whole.rotations[100..]);
}

#[test]
fn a_recording_in_a_dive_case_uses_the_lens_model_of_the_option_and_has_a_note_without_it() {
    let open = |state: u64, dive_case| {
        let v6 = OFFSET_V6.replace("_113_", "_71_");
        let x4 = parse_trailer(&trailer(&[metadata(&[
            field_bytes(2, b"Insta360 X4"),
            field_bytes(5, OFFSET.replace("_1137", "_1095").as_bytes()),
            field_varint(68, state),
            field_bytes(111, v6.as_bytes()),
        ])]))
        .unwrap();
        let mut part = recording_part(turning_part(300, 0..20_000, 0..400, 0), 100);
        part.trailer = Trailer {
            camera: x4.camera,
            offset: x4.offset,
            mei_calibration: x4.mei_calibration,
            offset_state: x4.offset_state,
            ..part.trailer
        };
        let options = RecordingOptions {
            stabilization: Some(Stabilization::Follow),
            camera_trim: false,
            dive_case,
            ..Default::default()
        };
        Recording::open(&mut [part], 25.0, &options).unwrap()
    };
    let [default, under, above] =
        [None, Some(DiveCase::Underwater), Some(DiveCase::AboveWater)].map(|place| open(3, place));
    assert_eq!(default.stitcher.trailer.dive_case, DiveCase::Underwater);
    assert_eq!(above.stitcher.trailer.dive_case, DiveCase::AboveWater);
    // A view that turns with the camera uses the lens model, thus the recording needs the option before it calculates the rotations.
    assert!(default.rotations == under.rotations && default.rotations != above.rotations);
    assert!(
        default.notes.len() == 1 && default.notes[0].contains("dive case"),
        "{:?}",
        default.notes
    );
    assert!(under.notes.is_empty() && above.notes.is_empty());
    assert!(open(0, None).notes.is_empty());
}

#[test]
fn a_recording_with_too_little_motion_data_has_a_note() {
    let options = RecordingOptions {
        camera_trim: false,
        ..Default::default()
    };
    // One sample gives no orientation. Five samples give one, but they are not near the times of the frames.
    for (samples, note) in [
        (1, "The video is not stabilized"),
        (5, "no samples at 100 of the 100 frames, the first is frame 0. The video is not stabilized there"),
    ] {
        let mut parts = [recording_part(part(0..samples, 0..175, 0), 100)];
        let recording = Recording::open(&mut parts, 25.0, &options).unwrap();
        let (first, notes) = (&recording.rotations[0], &recording.notes);
        assert_eq!(recording.rotations.len(), 100);
        assert!(recording.rotations.iter().all(|r| r.centre == first.centre));
        assert!(notes.len() == 1 && notes[0].ends_with(note), "{notes:?}");
    }
}

#[test]
fn a_recording_refuses_wrong_arguments() {
    let refused = |parts: &mut [_], fps: f64, options: RecordingOptions| match Recording::open(
        parts, fps, &options,
    ) {
        Err(crate::Error::InvalidArgument(reason)) => reason,
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("no error"),
    };
    let part = |frames| recording_part(part(0..11_000, 0..175, 0), frames);
    let usual = RecordingOptions::default;
    refused(
        &mut [] as &mut [RecordingPart<std::io::Cursor<Vec<u8>>>],
        25.0,
        usual(),
    );
    refused(&mut [part(0)], 25.0, usual());
    refused(&mut [part(usize::MAX)], 25.0, usual());
    for fps in [0.0, -25.0, f64::NAN, f64::INFINITY, 1001.0] {
        refused(&mut [part(100)], fps, usual());
    }
    // The file has 0.2 MB. A rotation for each frame would need 0.8 GB.
    assert!(refused(&mut [part(1_000_000)], 25.0, usual()).contains("too small"));
    assert!(refused(&mut [part(100), part(1_000_000)], 25.0, usual()).contains("too small"));
    let late = RecordingOptions {
        start: Some(50.0),
        ..usual()
    };
    assert!(refused(&mut [part(100)], 25.0, late).starts_with("the time range has no frame"));
    let view = RecordingOptions {
        bullet_time_view: true,
        ..usual()
    };
    assert!(refused(&mut [part(100)], 25.0, view).contains("Bullet Time"));
    let error = refused(&mut [part(100), part(100)], 25.0, usual());
    assert!(
        error.starts_with("cannot join a part of 100 frames: ")
            && error.contains("not the next part"),
        "{error}"
    );
}

#[test]
fn frame_times_do_not_give_more_frames_than_the_size_of_the_file_allows() {
    // 0.2 MB and 2000 frames, in the time of 17992 frames.
    let places: Vec<usize> = (0..2000).map(|n| 9 * n).collect();
    let bytes = [moov(&places), part(0..11_000, 0..175, 0)].concat();
    let recording = open_from(&mut [recording_part(bytes, 2000)], None).unwrap();
    assert_eq!((recording.file_times, recording.frame_count), (false, 2000));
    let note = &recording.notes[0];
    assert!(note.contains("not usable"), "{note}");
}

#[test]
fn two_lens_files_with_a_different_length_give_a_note() {
    let video = |frames| moov(&(0..frames).collect::<Vec<_>>());
    for (frames, notes) in [(90, 0), (80, 1)] {
        let bytes = [video(100), part(0..11_000, 0..175, 0)].concat();
        let mut first = recording_part(bytes, frames);
        first.second_lens = Some(std::io::Cursor::new(video(frames)));
        let recording = open_from(&mut [first], None).unwrap();
        assert_eq!(recording.notes.len(), notes, "{:?}", recording.notes);
        for note in &recording.notes {
            assert!(note.contains("100 and 80 frames"), "{note}");
        }
    }
}

#[test]
fn a_bullet_time_clip_is_cut_only_with_the_camera_trim() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/synthetic_bullet_time.insv"
    );
    let open = |camera_trim| {
        let part = RecordingPart::open(path, None::<&str>, 240).unwrap();
        let options = RecordingOptions {
            camera_trim,
            ..Default::default()
        };
        Recording::open(&mut [part], 30.0, &options).unwrap()
    };
    let cut = open(true);
    let (first, last) = cut.bullet_time_cut.expect("a cut");
    assert!(0 < first && first < last && last < 239 && !cut.to_end);
    assert_eq!((cut.first, cut.rotations.len()), (first, last - first + 1));
    let all = open(false);
    assert_eq!((all.bullet_time_cut, all.first), (None, 0));
    assert!(all.rotations.len() == 240 && all.to_end);
    // An end before the cut: the message tells that the cut is the cause.
    let mut part = RecordingPart::open(path, None::<&str>, 240).unwrap();
    let options = RecordingOptions {
        end: Some((first - 1) as f64 / 30.0),
        ..Default::default()
    };
    let error = Recording::open(std::slice::from_mut(&mut part), 30.0, &options);
    let error = error.err().expect("an empty range").to_string();
    assert!(
        error.contains("The camera trim of the file applies"),
        "{error}"
    );
}

/// The number of frames of the videos below.
const VIDEO: usize = 6;

/// A stitcher with the Studio blend, `count` frames with a moving texture, and a rotation for each of them.
fn moving_video(ten_bits: bool, count: usize) -> (FrameStitcher, Vec<Vec<u8>>, Vec<FrameRotation>) {
    let size = 256;
    let frames = stitcher()
        .frame_stitcher(size, &FrameOptions::default())
        .unwrap();
    let frames = match ten_bits {
        true => frames.with_ten_bits(),
        false => frames,
    };
    let sample = |n: usize, k: usize| {
        let (x, y) = ((k % size) as f64, (k / size) as f64);
        let lens = if y < size as f64 { 0.0 } else { 9.0 };
        118.0 + lens + 90.0 * smooth_wave(x + 3.0 * n as f64, y)
    };
    let pictures = (0..count).map(|n| {
        let values = (0..3 * size * size).map(|k| match k < 2 * size * size {
            true => sample(n, k),
            false => 120.0 + (k % 11 + n) as f64,
        });
        match ten_bits {
            true => values
                .flat_map(|v| ((v * 4.0) as u16).to_le_bytes())
                .collect(),
            false => values.map(|v| v as u8).collect(),
        }
    });
    let pictures = pictures.collect();
    let turn = |n: usize| crate::math::axis_rotation('z', 2.0 * n as f64);
    let rotations = (0..count).map(|n| FrameRotation::fixed(turn(n))).collect();
    (frames, pictures, rotations)
}

fn smooth_wave(x: f64, y: f64) -> f64 {
    (x * 0.21 + y * 0.13).sin()
}

/// The pictures of the sequence from frame `first`, from the functions for one frame: the seam flow of frame t is the
/// mean of the frames t - 2 to t + 2, and the colour fusion goes from frame to frame.
fn expected(
    frames: &FrameStitcher,
    pictures: &[Vec<u8>],
    rotations: &[FrameRotation],
    range: std::ops::Range<usize>,
    (seam_flow, color_fusion): (bool, bool),
) -> Vec<Vec<u8>> {
    // A flow takes a second in a debug build. That of a frame with 10 bits is the same: it uses the upper 8 bits.
    static FLOWS: std::sync::OnceLock<Vec<FrameFlow>> = std::sync::OnceLock::new();
    let flows = FLOWS.get_or_init(|| {
        let (frames, pictures, _) = moving_video(false, VIDEO);
        let flow = |picture: &Vec<u8>| frames.frame_flow(picture).unwrap().unwrap();
        pictures.iter().map(flow).collect()
    });
    let mut history = FusionHistory::default();
    let mut stitch = |n: usize| {
        let near = n.saturating_sub(2).max(range.start)..(n + 3).min(range.end);
        let near: Vec<&FrameFlow> = flows[near].iter().collect();
        let flow = seam_flow.then(|| FrameFlow::mean(&near));
        let fusion = color_fusion.then(|| {
            let fusion = frames.frame_fusion(&pictures[n], &mut history);
            fusion.unwrap()
        });
        let mut out = vec![0; frames.output_frame_bytes()];
        let (rotation, picture) = (&rotations[n], &pictures[n]);
        frames
            .stitch_yuv420(rotation, flow.as_ref(), fusion.as_ref(), picture, &mut out)
            .unwrap();
        out
    };
    range.clone().map(&mut stitch).collect()
}

fn on_processor() -> VideoStitcherOptions {
    VideoStitcherOptions {
        gpu: GpuMode::Off,
        ..Default::default()
    }
}

/// Pushes the pictures from frame `first` and takes all the outputs.
fn sequence(video: &mut VideoStitcher, pictures: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for picture in pictures {
        out.extend(video.push(picture.clone()).unwrap());
    }
    while let Some(last) = video.finish().unwrap() {
        out.push(last);
    }
    out
}

#[test]
fn a_video_stitcher_gives_each_frame_with_the_flow_of_5_frames_and_the_fusion_of_the_frames_before()
{
    let (frames, pictures, rotations) = moving_video(false, VIDEO);
    let all = expected(&frames, &pictures, &rotations, 0..VIDEO, (true, true));
    let mut video = VideoStitcher::new(frames, rotations.clone(), &on_processor());
    assert_eq!((video.gpu(), video.gpu_reason().is_some()), (None, true));
    // Frame t needs the frames to t + 2, and its stitch runs during the next push.
    for (n, picture) in pictures.iter().enumerate() {
        let out = video.push(picture.clone()).unwrap();
        assert!(
            out.as_ref() == n.checked_sub(3).map(|n| &all[n]),
            "frame {n}"
        );
    }
    for want in &all[VIDEO - 3..] {
        assert!(video.finish().unwrap().as_ref() == Some(want));
    }
    assert!(video.finish().unwrap().is_none());
    // A video that is shorter than the 5 frames.
    for count in 0..4 {
        video.seek(0);
        let want = expected(
            video.frames(),
            &pictures,
            &rotations,
            0..count,
            (true, true),
        );
        assert!(
            sequence(&mut video, &pictures[..count]) == want,
            "{count} frames"
        );
    }
}

#[test]
fn a_video_stitcher_without_a_part_or_with_ten_bits_gives_the_frames_of_that_stitch() {
    for (ten_bits, seam_flow, color_fusion) in [
        (false, false, true),
        (false, false, false),
        (true, true, false),
    ] {
        let (frames, pictures, rotations) = moving_video(ten_bits, 3);
        let parts = (seam_flow, color_fusion);
        let want = expected(&frames, &pictures, &rotations, 0..3, parts);
        let options = VideoStitcherOptions {
            seam_flow,
            color_fusion,
            ..on_processor()
        };
        let mut video = VideoStitcher::new(frames, rotations, &options);
        assert!(sequence(&mut video, &pictures) == want);
        // Without the seam flow, a frame does not wait for the frames after it.
        if !seam_flow {
            video.seek(0);
            assert!(video.push(pictures[0].clone()).unwrap().is_some());
        }
    }
}

#[test]
fn a_jump_gives_one_frame_at_once_and_does_not_change_the_sequence() {
    let (frames, pictures, rotations) = moving_video(false, VIDEO);
    let want = |range| expected(&frames, &pictures, &rotations, range, (true, true));
    let (from_0, from_3, alone) = (want(0..4), want(3..VIDEO), want(5..6));
    let mut video = VideoStitcher::new(frames, rotations.clone(), &on_processor());
    let mut out = Vec::new();
    for picture in &pictures[..3] {
        out.extend(video.push(picture.clone()).unwrap());
    }
    assert!(video.frame(5, &pictures[5]).unwrap() == alone[0]);
    out.extend(sequence(&mut video, &pictures[3..4]));
    assert!(out == from_0);
    // A new start does not know the frames before it, also when the sequence before it did not end.
    video.seek(0);
    video.push(pictures[0].clone()).unwrap();
    video.seek(3);
    assert!(sequence(&mut video, &pictures[3..]) == from_3);
}

#[test]
fn a_video_stitcher_refuses_wrong_frames_and_goes_on() {
    let (frames, pictures, rotations) = moving_video(false, 3);
    let all = expected(&frames, &pictures, &rotations, 0..3, (true, true));
    let mut video = VideoStitcher::new(frames, rotations, &on_processor());
    let refused = |result: Result<Option<Vec<u8>>>, text: &str| match result {
        Err(Error::InvalidArgument(why)) => assert!(why.contains(text), "{why}"),
        other => panic!("{:?}", other.map(|out| out.map(|out| out.len()))),
    };
    let mut out = Vec::new();
    for picture in &pictures {
        refused(video.push(Vec::new()), "input bytes");
        refused(video.frame(0, &picture[1..]).map(Some), "input bytes");
        refused(video.frame(3, picture).map(Some), "3 frames");
        out.extend(video.push(picture.clone()).unwrap());
    }
    refused(video.push(pictures[0].clone()), "3 frames");
    out.extend(sequence(&mut video, &[]));
    assert!(out == all);
    refused(video.push(pictures[0].clone()), "seek");
}

#[test]
fn an_error_in_the_stitch_beside_the_seam_flow_stops_the_sequence_until_a_seek() {
    let (frames, pictures, mut rotations) = moving_video(false, VIDEO);
    let from_2 = expected(&frames, &pictures, &rotations, 2..VIDEO, (true, true));
    rotations[1].centre[0][0] = f64::NAN;
    let mut video = VideoStitcher::new(frames, rotations, &on_processor());
    let given: Vec<bool> = pictures[..4]
        .iter()
        .map(|picture| video.push(picture.clone()).unwrap().is_some())
        .collect();
    assert_eq!(given, [false, false, false, true]);
    // The stitch of frame 1 runs during the push of frame 4.
    for text in ["not finite", "use seek"] {
        let error = video.push(pictures[4].clone()).unwrap_err().to_string();
        assert!(error.contains(text), "{error}");
    }
    video.seek(2);
    assert!(sequence(&mut video, &pictures[2..]) == from_2);
}

#[cfg(feature = "gpu")]
#[test]
fn a_video_stitcher_on_the_gpu_gives_the_frames_in_order_also_with_a_jump() {
    let (frames, pictures, rotations) = moving_video(false, VIDEO);
    let want = |range| expected(&frames, &pictures, &rotations, range, (true, true));
    let (all, alone) = (want(0..5), want(5..6));
    let mut video = VideoStitcher::new(frames, rotations, &VideoStitcherOptions::default());
    if video.gpu().is_none() {
        return skipped("INSTA360_EXPECT_REAL_GPU", video.gpu_reason().unwrap());
    }
    // The rounding of a GPU is different: at most 1 level, in few bytes.
    let near = |a: &[u8], b: &[u8]| {
        let far = a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 1).count();
        a.len() == b.len() && far * 1000 < a.len()
    };
    assert!(!near(&all[1], &all[2]));
    for jump in [false, true] {
        video.seek(0);
        let mut out = Vec::new();
        for picture in &pictures[..4] {
            out.extend(video.push(picture.clone()).unwrap());
        }
        // Frame 0 is on the GPU now.
        assert!(out.is_empty());
        if jump {
            assert!(near(&video.frame(5, &pictures[5]).unwrap(), &alone[0]));
        }
        out.extend(sequence(&mut video, &pictures[4..5]));
        assert_eq!(out.len(), 5);
        assert!(
            out.iter().zip(&all).all(|(a, b)| near(a, b)),
            "jump: {jump}"
        );
    }
}

#[cfg(feature = "gpu")]
#[test]
fn a_seek_drops_the_frame_that_is_on_the_gpu() {
    let (frames, pictures, rotations) = moving_video(false, 4);
    let options = VideoStitcherOptions {
        seam_flow: false,
        color_fusion: false,
        ..Default::default()
    };
    let mut video = VideoStitcher::new(frames, rotations, &options);
    if video.gpu().is_none() {
        return skipped("INSTA360_EXPECT_REAL_GPU", video.gpu_reason().unwrap());
    }
    video.seek(2);
    let want = sequence(&mut video, &pictures[2..]);
    assert_eq!(want.len(), 2);
    video.seek(0);
    for picture in &pictures[..2] {
        video.push(picture.clone()).unwrap();
    }
    video.seek(2);
    let out = sequence(&mut video, &pictures[2..]);
    assert_eq!(out.len(), 2);
    assert!(out == want);
}

/// Frame `n` of the video of the binding tests: lens 0 on top, `size` x `2 * size`, then U and V. The tests of the
/// bindings make the same bytes.
#[cfg(feature = "seam-model")]
fn binding_frame(size: usize, n: usize, ten_bits: bool) -> Vec<u8> {
    let luma = |k: usize| 40 + (k % size * 7 + k / size * 13 + n * 5) % 150;
    let colour = |k: usize| 110 + (k * 3 + n) % 30;
    let luma = (0..2 * size * size).map(luma);
    let samples = luma.chain((0..size * size).map(colour));
    match ten_bits {
        true => samples
            .flat_map(|value| (value as u16 * 4 + 1).to_le_bytes())
            .collect(),
        false => samples.map(|value| value as u8).collect(),
    }
}

/// `tests/fixtures/synthetic_video.yuv`: 3 frames with the default options, then 3 frames with the other options. The
/// tests of the bindings compare their frames with it.
#[cfg(feature = "seam-model")]
#[test]
fn the_frames_of_the_bindings_are_those_of_the_library() {
    let fixture =
        |name: &str| format!("{}/../../tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let part = RecordingPart::open(fixture("synthetic_video.insv"), None::<&str>, 3).unwrap();
    let recording = Recording::open(&mut [part], 10.0, &RecordingOptions::default()).unwrap();
    assert!(recording.rotations[0] != recording.rotations[2]);
    let other = FrameOptions {
        width: Some(64),
        scaled_lens_size: Some(32),
        small_copy: true,
        ten_bits: true,
        seam_model: Some(SeamModel::named("builtin").unwrap()),
        seam_mix: true,
    };
    let mut all = Vec::new();
    for (options, size) in [(FrameOptions::default(), 64), (other, 32)] {
        let frames = recording.stitcher.frame_stitcher(64, &options).unwrap();
        let mut video = VideoStitcher::new(frames, recording.rotations.clone(), &on_processor());
        let pictures: Vec<_> = (0..3)
            .map(|n| binding_frame(size, n, options.ten_bits))
            .collect();
        all.extend(sequence(&mut video, &pictures).concat());
    }
    let path = fixture("synthetic_video.yuv");
    if std::env::var_os("INSTA360_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &all).unwrap();
    }
    let want = std::fs::read(&path).unwrap();
    // The mathematics library of the system can change a byte by 1.
    assert_eq!(all.len(), want.len());
    let apart = all
        .iter()
        .zip(&want)
        .filter(|(a, b)| a.abs_diff(**b) > 1)
        .count();
    assert!(apart < 20, "{apart} bytes are different");
}

#[test]
fn the_frame_options_give_the_stitcher_of_the_single_functions() {
    let sizes = |frames: FrameStitcher| {
        (
            frames.width(),
            frames.input_frame_bytes(),
            frames.output_frame_bytes(),
        )
    };
    let stitcher = stitcher();
    let with = |options: &FrameOptions| stitcher.frame_stitcher(256, options).map(sizes);
    assert_eq!(
        with(&FrameOptions::default()).unwrap(),
        (512, 256 * 256 * 3, 512 * 256 * 3 / 2)
    );
    let ten_bits = FrameOptions {
        width: Some(256),
        scaled_lens_size: Some(128),
        ten_bits: true,
        ..Default::default()
    };
    assert_eq!(
        with(&ten_bits).unwrap(),
        (256, 128 * 128 * 6, 256 * 128 * 3)
    );
    let wrong = FrameOptions {
        scaled_lens_size: Some(0),
        ..Default::default()
    };
    assert!(matches!(with(&wrong), Err(Error::Unsupported(_))));
}

#[test]
fn a_part_of_a_recording_that_cannot_open_gives_the_path() {
    let open = |path: &str, second: Option<&str>| match RecordingPart::open(path, second, 3) {
        Err(error) => error,
        Ok(_) => panic!("no error"),
    };
    let video = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/synthetic_video.insv"
    );
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    for error in [
        open("/not/there.insv", None),
        open(video, Some("/not/there.insv")),
    ] {
        assert!(
            matches!(error, Error::Io(_)) && error.to_string().contains("there.insv"),
            "{error}"
        );
    }
    let error = open(source, None);
    assert!(
        matches!(error, Error::Unsupported(_)) && error.to_string().contains("Cargo.toml"),
        "{error}"
    );
}

#[test]
fn a_stabilization_has_a_name() {
    for (name, mode) in [
        ("off", Stabilization::Off),
        ("lock", Stabilization::Lock),
        ("follow", Stabilization::Follow),
    ] {
        assert_eq!(name.parse::<Stabilization>().unwrap(), mode);
    }
    assert!(matches!(
        "on".parse::<Stabilization>(),
        Err(Error::InvalidArgument(_))
    ));
}
