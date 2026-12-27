//! The view and the default cut of a Bullet Time clip, as Insta360 Studio makes them. For the cut, Studio finds the
//! longest part of the clip in which the camera turns around the stick. It keeps that part without its first 2 s and its
//! last 1 s.

use crate::math::{apply, cross, dot, mul, norm, normalize, transpose, Mat3, Vec3};
use crate::video::FrameRotation;

/// The rate of the analysis (samples per second).
const RATE: f64 = 50.0;
/// Half of the window of the plane test (samples): 4.2 s at `RATE`.
const HALF: usize = 105;
/// The smallest turn from one sample to the next (radians) for the turn test.
const STEP: f64 = 0.03;
/// The number of consecutive steps that must all turn more than `STEP` in the same direction.
const TURN: usize = 40;
/// The clean-up grows each flagged part by this number of samples at each end, and then removes it again.
const GROW: usize = 5;
/// The cut removes this time (s) from the start and from the end of the part that turns.
const CUT_START: f64 = 2.0;
const CUT_END: f64 = 1.0;
/// A turning part of this length (s) or shorter gives no cut.
const MIN_TURN: f64 = 3.0;
/// The frame rate of the Studio timeline of a Bullet Time clip. Studio slows the clip down to this rate.
const TIMELINE_FPS: f64 = 30000.0 / 1001.0;

/// The frames that Studio keeps by default for a Bullet Time clip: the first and the last frame (included), or `None`
/// to keep all frames. `levels`: the level rotation of each frame (output -> camera, as [`crate::Stabilization::Lock`]),
/// `fps`: the frame rate of the clip, `gyro`: the times (s, from the first frame) of the first motion sample at or after
/// the first frame and of the last motion sample.
pub(crate) fn bullet_time_cut(
    levels: &[Mat3],
    fps: f64,
    gyro: (f64, f64),
) -> Option<(usize, usize)> {
    // Without the level of the frames (the motion data gave none), there is no cut.
    if levels.is_empty() {
        return None;
    }
    let x = samples(levels, fps, gyro);
    let mut flags = plane_flags(&x);
    turn_flags(&x, &mut flags);
    let (a, b) = longest_part(&flags)?;
    let time = |k: usize| (gyro.0 + k as f64 / RATE).max(0.0);
    let (start, end) = (time(a), time(b));
    if end - start <= MIN_TURN {
        return None;
    }
    // Studio converts the times to frames of its slowed-down timeline, and then back to frames of the clip.
    let factor = (fps / TIMELINE_FPS).round().max(1.0) as usize;
    let frame = |t: f64| factor * ((t * 1000.0) * TIMELINE_FPS / 1000.0) as usize;
    let last = frame(end - CUT_END).min(levels.len().saturating_sub(1));
    let first = frame(start + CUT_START);
    (first <= last).then_some((first, last))
}

/// The direction that Studio follows, at the analysis rate: the world horizontal axis (output y) in camera
/// coordinates, with the axes in the Studio order (z, x, y). Between two frames, the direction is interpolated.
fn samples(levels: &[Mat3], fps: f64, (first, last): (f64, f64)) -> Vec<Vec3> {
    let per_frame: Vec<Vec3> = levels
        .iter()
        .map(|level| {
            let u = apply(&transpose(level), &[0.0, 1.0, 0.0]);
            [u[2], u[0], u[1]]
        })
        .collect();
    let end = per_frame.len().saturating_sub(1) as f64;
    (0..)
        .map(|k| first + k as f64 / RATE)
        .take_while(|&t| t < last)
        .map(|t| {
            let position = (t * fps).clamp(0.0, end);
            let (low, part) = (position.floor() as usize, position.fract());
            let high = (low + 1).min(per_frame.len() - 1);
            let v: Vec3 = std::array::from_fn(|i| {
                per_frame[low][i] * (1.0 - part) + per_frame[high][i] * part
            });
            let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            v.map(|c| c / length)
        })
        .collect()
}

/// The plane test. For each sample, the singular values of the mean outer product of the directions near it. A
/// direction that turns in a plane gives two large values and one small value.
fn plane_flags(x: &[Vec3]) -> Vec<bool> {
    let n = x.len();
    // shortcut: Studio shrinks the window for a clip shorter than it (4.2 s); we use the turn test only. Copy Studio
    // when a short Bullet Time clip is available to compare.
    if n <= 2 * HALF {
        return vec![false; n];
    }
    let mut sums = vec![[0.0; 6]; n + 1];
    for (k, v) in x.iter().enumerate() {
        let p = [
            v[0] * v[0],
            v[0] * v[1],
            v[0] * v[2],
            v[1] * v[1],
            v[1] * v[2],
            v[2] * v[2],
        ];
        sums[k + 1] = std::array::from_fn(|i| sums[k][i] + p[i]);
    }
    let sum =
        |a: usize, b: usize| -> [f64; 6] { std::array::from_fn(|i| sums[b + 1][i] - sums[a][i]) };
    let values: Vec<[f64; 3]> = (0..n)
        .map(|i| {
            let Some(((a, b), removed, count)) = window(i, n) else {
                return [0.0; 3];
            };
            let mut m = sum(a, b);
            if let Some((c, d)) = removed {
                let r = sum(c, d);
                m = std::array::from_fn(|k| m[k] - r[k]);
            }
            eigenvalues(&m.map(|v| v / count as f64)).map(|v| v.abs() + 0.05)
        })
        .collect();
    let ratio = |a: f64, b: f64| 0.5 * (a / b + b / a) - 1.0;
    let (u, v): (Vec<f64>, Vec<f64>) = values
        .iter()
        .map(|r| {
            let r = r.map(|value| value + 0.05);
            (ratio(r[0], r[1]), ratio(r[1], r[2]))
        })
        .unzip();
    let (low, high) = v
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &x| {
            (a.min(x), b.max(x))
        });
    if high - low < 0.1 || (high - low).is_nan() {
        return vec![false; n];
    }
    let bin_width = (high - low) / 25.0;
    let mut bins = [0usize; 25];
    for &value in &v {
        let bin = ((value - low) / bin_width - 1.0).floor();
        bins[if bin > 0.0 { (bin as usize).min(24) } else { 0 }] += 1;
    }
    if bins[0] as f64 > 0.9 * n as f64 {
        return vec![false; n];
    }
    // The threshold is at the first lowest bin. Move it down until more than 35 % of the samples are above it.
    let (mut limit, mut threshold_bin) = (25, 0);
    for _ in 0..20 {
        threshold_bin =
            (1..limit.max(1)).fold(0, |best, k| if bins[k] < bins[best] { k } else { best });
        if bins[threshold_bin..].iter().sum::<usize>() as f64 > 0.35 * n as f64 {
            break;
        }
        limit = threshold_bin;
    }
    let threshold = threshold_bin as f64 * bin_width + low;
    u.iter()
        .zip(&v)
        .map(|(&u, &v)| v > threshold && u < v)
        .collect()
}

/// The first and the last sample (included) of a run of samples.
type Span = (usize, usize);

/// The plane window of sample `i` of `n`, as Studio makes it: the first and the last sample of the sum, the samples
/// to remove from the sum, and the divisor. `None` for the first sample, which Studio does not set. The windows at the
/// ends differ, the window in the middle has 2 * HALF samples but the divisor 2 * HALF + 1, and the tail removes
/// samples that were never in the window. Needs `n > 2 * HALF`.
fn window(i: usize, n: usize) -> Option<(Span, Option<Span>, usize)> {
    let width = 2 * HALF + 1;
    Some(if i == 0 {
        return None;
    } else if i < HALF {
        ((0, 2 * i), None, 2 * i + 1)
    } else if i + HALF + 2 <= n {
        ((i + 1 - HALF, i + HALF), None, width)
    } else if i + 1 < n {
        let j = i + HALF + 1 - n;
        let start = n - 2 * HALF - 1;
        (
            (start + 1, n - 1),
            Some((start, start + 2 * j)),
            width - 2 * j,
        )
    } else {
        ((n - 1, n - 1), None, 1)
    })
}

/// The turn test. It flags the centre of each `TURN` steps in which the direction turns about the vertical axis by
/// more than `STEP` at each step, all in the same direction.
fn turn_flags(x: &[Vec3], flags: &mut [bool]) {
    let mut angle: Vec<f64> = Vec::with_capacity(x.len());
    for v in x {
        let a = v[1].atan2(v[0]);
        angle.push(match angle.last() {
            Some(&previous) => {
                a - std::f64::consts::TAU * ((a - previous) / std::f64::consts::TAU).round()
            }
            None => a,
        });
    }
    let (mut up, mut down) = (vec![0usize; x.len()], vec![0usize; x.len()]);
    for k in 1..x.len() {
        let step = angle[k] - angle[k - 1];
        up[k] = up[k - 1] + usize::from(step > STEP);
        down[k] = down[k - 1] + usize::from(step < -STEP);
    }
    for k in TURN..x.len() {
        if up[k] - up[k - TURN] >= TURN || down[k] - down[k - TURN] >= TURN {
            flags[k - TURN.div_ceil(2)] = true;
        }
    }
}

/// The longest flagged part after the clean-up, as the indices of its first and last sample. Only a part that ends
/// before the last sample counts, as in Studio.
fn longest_part(flags: &[bool]) -> Option<(usize, usize)> {
    let n = flags.len();
    let mut grown = flags.to_vec();
    for k in GROW..n.saturating_sub(GROW) {
        grown[k] |= flags[k - GROW..=k + GROW].iter().any(|&f| f);
    }
    let (mut best, mut start): (Option<(usize, usize)>, Option<usize>) = (None, None);
    for (k, &flag) in grown.iter().enumerate() {
        match (flag, start) {
            (true, None) => start = Some(k),
            (false, Some(s)) => {
                if best.is_none_or(|(a, b)| k - s > b - a + 1) {
                    best = Some((s, k - 1));
                }
                start = None;
            }
            _ => {}
        }
    }
    let (a, b) = best?;
    Some(if b - a + 1 > 2 * GROW {
        (a + GROW, b - GROW)
    } else {
        (a, b)
    })
}

/// The eigenvalues of the symmetric matrix [xx, xy, xz, yy, yz, zz], from the largest to the smallest.
fn eigenvalues(m: &[f64; 6]) -> [f64; 3] {
    let [xx, xy, xz, yy, yz, zz] = *m;
    let off = xy * xy + xz * xz + yz * yz;
    let mut values = if off < 1e-30 {
        [xx, yy, zz]
    } else {
        let q = (xx + yy + zz) / 3.0;
        let p = (((xx - q).powi(2) + (yy - q).powi(2) + (zz - q).powi(2) + 2.0 * off) / 6.0).sqrt();
        let b: [f64; 6] = [
            (xx - q) / p,
            xy / p,
            xz / p,
            (yy - q) / p,
            yz / p,
            (zz - q) / p,
        ];
        let det = b[0] * (b[3] * b[5] - b[4] * b[4]) - b[1] * (b[1] * b[5] - b[4] * b[2])
            + b[2] * (b[1] * b[4] - b[3] * b[2]);
        let phi = (det / 2.0).clamp(-1.0, 1.0).acos() / 3.0;
        let large = q + 2.0 * p * phi.cos();
        let small = q + 2.0 * p * (phi + 2.0 * std::f64::consts::PI / 3.0).cos();
        [large, 3.0 * q - large - small, small]
    };
    values.sort_by(|a, b| b.total_cmp(a));
    values
}

/// The output direction -> camera rotation of the Bullet Time view when the world up is camera -z: the centre of the
/// stitched frame (output -z) looks along the stick (camera -y), and its top (output +y) is camera -z. We fitted the
/// Studio export of a Bullet Time clip: its view was 0.4 degrees from camera -y. Its top is the world up as seen
/// along the stick (see `bullet_time_view`).
const BULLET_TIME_VIEW: Mat3 = [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]];
/// The Studio view follows a smoothed stick direction: a Gaussian with this sigma (seconds) fitted the direction of
/// the Studio export (pitch error 0.40 -> 0.15 degrees, correlation 0.92; yaw error 0.69 -> 0.53 degrees).
const BULLET_TIME_SMOOTHING_S: f64 = 0.11;

/// The Bullet Time view of a frame with the level rotation `level` (output -> camera, as [`crate::Stabilization::Lock`]): it
/// looks along `forward` (camera coordinates, approximately the stick: camera -y), and its top is the world up as
/// seen along `forward`. Thus, the horizon does not turn in the image. In the Studio export of a Bullet Time clip,
/// the roll of the image followed the tilt of the camera with a factor of 0.98 (correlation 0.90 on 181 frames). If
/// the view is vertical, the top is camera -z.
fn bullet_time_view(level: &Mat3, forward: &[f64; 3]) -> Mat3 {
    let world_up = apply(level, &[0.0, 1.0, 0.0]);
    let along = dot(&world_up, forward);
    let up = std::array::from_fn(|i| world_up[i] - along * forward[i]);
    if norm(&up) < 1e-6 {
        return BULLET_TIME_VIEW;
    }
    let up = normalize(&up);
    let right = cross(forward, &up);
    std::array::from_fn(|i| [right[i], up[i], -forward[i]])
}

/// The view direction of each frame in camera coordinates: the stick direction (camera -y) in the world, smoothed
/// with a Gaussian of `sigma` frames (the ends repeat).
fn bullet_time_forwards(levels: &[Mat3], sigma: f64) -> Vec<[f64; 3]> {
    let stick: Vec<[f64; 3]> = levels
        .iter()
        .map(|level| apply(&transpose(level), &[0.0, -1.0, 0.0]))
        .collect();
    let reach = (4.0 * sigma).ceil() as isize;
    let last = stick.len() as isize - 1;
    levels
        .iter()
        .enumerate()
        .map(|(k, level)| {
            let mut sum = [0.0; 3];
            for d in -reach..=reach {
                let w = (-0.5 * (d as f64 / sigma.max(1e-9)).powi(2)).exp();
                let s = stick[(k as isize + d).clamp(0, last) as usize];
                (0..3).for_each(|i| sum[i] += w * s[i]);
            }
            apply(level, &normalize(&sum))
        })
        .collect()
}

/// Turns the rotations of [`crate::Stabilization::Off`] into the Bullet Time view of each frame (`levels`: the rotations of
/// [`crate::Stabilization::Lock`], `fps`: the frame rate of the clip). The rolling shutter rotations keep their change in the
/// frame.
pub(crate) fn bullet_time_rotations(rotations: &mut [FrameRotation], levels: &[Mat3], fps: f64) {
    let forwards = bullet_time_forwards(levels, BULLET_TIME_SMOOTHING_S * fps);
    for ((rotation, level), forward) in rotations.iter_mut().zip(levels).zip(&forwards) {
        let view = bullet_time_view(level, forward);
        let fix = mul(&transpose(&rotation.centre), &view);
        rotation.centre = view;
        for rows in &mut rotation.rows {
            for row in rows.iter_mut() {
                *row = mul(row, &fix);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Levels of a camera that turns at `rate` (rad/s) from `start` to `stop` (s) and is still at the other times.
    fn spin(fps: f64, seconds: f64, rate: f64, start: f64, stop: f64) -> Vec<Mat3> {
        (0..(seconds * fps) as usize)
            .map(|k| {
                let t = k as f64 / fps;
                let a = rate * (t.clamp(start, stop) - start);
                // Row 1 is the followed direction: (sin, 0, cos) -> (cos, sin, 0) in the Studio order.
                [
                    [a.cos(), 0.0, -a.sin()],
                    [a.sin(), 0.0, a.cos()],
                    [0.0, -1.0, 0.0],
                ]
            })
            .collect()
    }

    #[test]
    fn a_long_turn_keeps_the_middle_without_2_s_at_the_start_and_1_s_at_the_end() {
        let fps = 240000.0 / 1001.0;
        let levels = spin(fps, 10.0, 2.5, 0.0, 10.0);
        let (first, last) = bullet_time_cut(&levels, fps, (0.0, 10.0)).unwrap();
        // The turn test flags from 0.4 s to 9.6 s; the cut is then about 2.4 s to 8.6 s, in steps of 8 frames.
        assert_eq!((first % 8, last % 8), (0, 0));
        assert!((first as f64 / fps - 2.4).abs() < 0.1, "{first}");
        assert!((last as f64 / fps - 8.6).abs() < 0.1, "{last}");
    }

    #[test]
    fn no_levels_give_no_cut() {
        assert_eq!(bullet_time_cut(&[], 120.0, (0.0, 5.0)), None);
    }

    #[test]
    fn a_short_turn_or_a_still_camera_gives_no_cut() {
        let fps = 120000.0 / 1001.0;
        assert_eq!(
            bullet_time_cut(&spin(fps, 8.0, 2.5, 3.0, 4.0), fps, (0.0, 8.0)),
            None
        );
        assert_eq!(
            bullet_time_cut(&spin(fps, 8.0, 0.0, 0.0, 8.0), fps, (0.0, 8.0)),
            None
        );
    }

    #[test]
    fn a_clip_shorter_than_the_plane_window_gives_no_plane_flags() {
        // 3.5 s gives 175 samples, fewer than the 2 * HALF + 1 that the plane window needs.
        let fps = 120000.0 / 1001.0;
        assert_eq!(
            bullet_time_cut(&spin(fps, 3.5, 2.5, 0.0, 3.5), fps, (0.0, 3.5)),
            None
        );
    }

    #[test]
    fn the_plane_windows_are_those_of_studio() {
        let n = 300;
        assert_eq!(window(0, n), None);
        assert_eq!(window(1, n), Some(((0, 2), None, 3)));
        assert_eq!(window(104, n), Some(((0, 208), None, 209)));
        // The middle: 210 samples, divided by 211.
        assert_eq!(window(105, n), Some(((1, 210), None, 211)));
        assert_eq!(window(193, n), Some(((89, 298), None, 211)));
        // The tail removes samples that were never in the window.
        assert_eq!(window(194, n), Some(((90, 299), Some((89, 89)), 211)));
        assert_eq!(window(298, n), Some(((90, 299), Some((89, 297)), 3)));
        assert_eq!(window(299, n), Some(((299, 299), None, 1)));
    }

    #[test]
    fn the_eigenvalues_are_those_of_the_matrix() {
        // diag(3, 2, 1) turned about z by 30 degrees.
        let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
        let m = [
            3.0 * c * c + 2.0 * s * s,
            (3.0 - 2.0) * c * s,
            0.0,
            3.0 * s * s + 2.0 * c * c,
            0.0,
            1.0,
        ];
        let e = eigenvalues(&m);
        assert!(
            (e[0] - 3.0).abs() < 1e-12 && (e[1] - 2.0).abs() < 1e-12 && (e[2] - 1.0).abs() < 1e-12,
            "{e:?}"
        );
    }

    #[test]
    fn the_bullet_time_view_looks_along_the_stick_with_the_world_up_on_top() {
        use crate::math::{apply, axis_rotation, IDENTITY};
        let close = |x: &[f64], y: &[f64]| x.iter().zip(y).all(|(p, q)| (p - q).abs() < 1e-12);
        // World up along camera -z: the fixed view.
        let level_z = axis_rotation('x', -90.0);
        assert!(close(&apply(&level_z, &[0.0, 1.0, 0.0]), &[0.0, 0.0, -1.0]));
        assert!(close(
            bullet_time_view(&level_z, &[0.0, -1.0, 0.0]).as_flattened(),
            BULLET_TIME_VIEW.as_flattened()
        ));
        // A camera that rolls 10 degrees about the stick: the top of the view is the world up, not camera -z.
        let level = mul(&axis_rotation('y', 10.0), &level_z);
        let view = bullet_time_view(&level, &[0.0, -1.0, 0.0]);
        let world_up = apply(&level, &[0.0, 1.0, 0.0]);
        assert!(close(&apply(&view, &[0.0, 0.0, -1.0]), &[0.0, -1.0, 0.0]));
        assert!(close(&apply(&view, &[0.0, 1.0, 0.0]), &world_up));
        // A vertical stick has no world up in the image: camera -z is the top.
        assert!(close(
            bullet_time_view(&IDENTITY, &[0.0, -1.0, 0.0]).as_flattened(),
            BULLET_TIME_VIEW.as_flattened()
        ));
        // The rolling rows keep their change in the frame: a row that turns by A in Off turns by A in the view.
        let f = axis_rotation('x', 30.0);
        let a = axis_rotation('z', 2.0);
        let mut rotations = [FrameRotation {
            centre: f,
            rows: [vec![f, mul(&a, &f)], vec![]],
        }];
        bullet_time_rotations(&mut rotations, &[level], 120.0);
        assert!(close(
            rotations[0].centre.as_flattened(),
            view.as_flattened()
        ));
        assert!(close(
            rotations[0].rows[0][0].as_flattened(),
            view.as_flattened()
        ));
        assert!(close(
            rotations[0].rows[0][1].as_flattened(),
            mul(&a, &view).as_flattened()
        ));
        assert!(rotations[0].rows[1].is_empty());
    }

    #[test]
    fn the_bullet_time_view_follows_a_smoothed_stick() {
        use crate::math::{apply, axis_rotation};
        let level_z = axis_rotation('x', -90.0);
        // The camera turns about the world up by +1 and -1 degree in turn: the smoothed view looks to the middle.
        let levels: Vec<Mat3> = (0..41)
            .map(|k| {
                mul(
                    &level_z,
                    &axis_rotation('y', if k % 2 == 0 { 1.0 } else { -1.0 }),
                )
            })
            .collect();
        let forwards = bullet_time_forwards(&levels, 5.0);
        let middle = apply(&transpose(&levels[20]), &forwards[20]);
        let stick = apply(&transpose(&levels[20]), &[0.0, -1.0, 0.0]);
        let level_stick = apply(&transpose(&level_z), &[0.0, -1.0, 0.0]);
        let angle = |a: &[f64; 3], b: &[f64; 3]| dot(a, b).clamp(-1.0, 1.0).acos().to_degrees();
        assert!((angle(&stick, &level_stick) - 1.0).abs() < 1e-9);
        assert!(
            angle(&middle, &level_stick) < 0.01,
            "{}",
            angle(&middle, &level_stick)
        );
        // A camera that does not turn keeps its stick direction, also at the ends.
        let still = bullet_time_forwards(&[level_z; 3], 5.0);
        assert!(still.iter().all(|f| angle(f, &[0.0, -1.0, 0.0]) < 1e-6));
    }

    #[test]
    fn the_smoothing_of_the_view_is_a_time_and_not_a_number_of_frames() {
        use crate::math::{axis_rotation, IDENTITY};
        let level_z = axis_rotation('x', -90.0);
        let stick = apply(&transpose(&level_z), &[0.0, -1.0, 0.0]);
        // The camera shakes by 1 degree 4 times each second: the view stands nearly still at each frame rate.
        for fps in [30.0, 120.0] {
            let shake = |k: usize| (k as f64 / fps * 4.0 * std::f64::consts::TAU).sin();
            let levels: Vec<Mat3> = (0..2 * fps as usize)
                .map(|k| mul(&level_z, &axis_rotation('y', shake(k))))
                .collect();
            let mut rotations = vec![FrameRotation::fixed(IDENTITY); levels.len()];
            bullet_time_rotations(&mut rotations, &levels, fps);
            let far = (levels.iter().zip(&rotations))
                .map(|(level, view)| {
                    let forward = apply(&view.centre, &[0.0, 0.0, -1.0]);
                    let looks = apply(&transpose(level), &forward);
                    norm(&cross(&looks, &stick)).asin().to_degrees()
                })
                // The smoothing is not complete at the ends.
                .skip(fps as usize / 2)
                .take(fps as usize)
                .fold(0.0, f64::max);
            assert!(far < 0.1, "{fps} frames/s: {far} degrees");
        }
    }
}
