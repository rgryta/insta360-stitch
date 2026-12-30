//! The data to draw a live view: a player on a screen needs only the part of the sphere that is on the screen.

use super::{check_rotation, FrameOptions, FrameRotation, FrameStitcher};
use crate::error::{invalid, Error, Result};
use crate::lens::{band_height, LensModel};
use crate::math::IDENTITY;
use crate::Stitcher;
use std::sync::Arc;

/// Gives where the two lens pictures show the directions of a view, to draw a video or a photo without a stitch of the
/// full sphere. The app keeps the decoded lens pictures on the GPU and draws a mesh over its screen: with
/// [`LiveView::points`], each corner of the mesh gets its position in the two pictures and the weight to mix them.
///
/// The seam flow and the colour fusion are not in it: at the seam, a stitched frame is better.
pub struct LiveView {
    frames: FrameStitcher,
    rotations: Arc<[FrameRotation]>,
    /// The height of the lens streams as a part of their width: below 1 for the band streams of Bullet Time.
    band: f32,
}

impl LiveView {
    /// For the frames of a [`crate::Recording`]: `stitcher` and `rotations` are those of the recording. `lens_size` is
    /// the size of the lens streams in the file. `small_copy`: the file is a small copy of the camera (`.lrv`).
    pub fn video(
        stitcher: &Stitcher,
        rotations: impl Into<Arc<[FrameRotation]>>,
        lens_size: usize,
        small_copy: bool,
    ) -> Result<Self> {
        let options = FrameOptions {
            small_copy,
            ..Default::default()
        };
        let rotations = rotations.into();
        rotations.iter().try_for_each(check_rotation)?;
        Ok(LiveView {
            frames: stitcher.frame_stitcher_with(lens_size, &options)?,
            rotations,
            // A small copy has the full lens pictures.
            band: match small_copy {
                true => 1.0,
                false => band_height(&stitcher.trailer) as f32,
            },
        })
    }

    /// For a photo: `lens_size` is the height of the photo in the file. It has one frame, the frame 0.
    pub fn photo(stitcher: &Stitcher, lens_size: usize) -> Result<Self> {
        let level = stitcher.level.clone().map_err(Error::Unsupported)?;
        let model = LensModel::new(&stitcher.trailer, lens_size, IDENTITY)?;
        Ok(LiveView {
            frames: FrameStitcher::new(&model, lens_size, lens_size.saturating_mul(2))?,
            rotations: [FrameRotation::fixed(level)].into(),
            band: 1.0,
        })
    }

    /// The lens positions of frame `n` of the range for the directions of a view.
    ///
    /// A direction has 3 values, of any length: x (right), y (up) and z (to the centre of the stitched picture). The
    /// result has 5 values for each one: x and y in the picture of lens 0, x and y in that of lens 1 (0 to 1, from the
    /// top left corner of the lens picture), and the weight of lens 0 (0 to 1). When a weight is 0, the position in
    /// that lens has no meaning.
    ///
    /// The streams of a Bullet Time clip show only the lower half of each lens. Above it, y is less than 0: draw black.
    ///
    /// Between two corners of a mesh, a linear interpolation is sufficient when they are not more than 1 degree apart.
    pub fn points(&self, n: usize, directions: &[f32]) -> Result<Vec<f32>> {
        let count = self.rotations.len();
        let Some(rotation) = self.rotations.get(n) else {
            return invalid(format!("frame {n} is not in the range of {count} frames"));
        };
        let (directions, rest) = directions.as_chunks::<3>();
        if !rest.is_empty() {
            return invalid("a direction has 3 values");
        }
        let mut points = self.frames.view_points(rotation, directions);
        // The lens model is for a square that ends with the band (see `band_offset`).
        if self.band < 1.0 {
            for point in &mut points {
                for y in [1, 3] {
                    point[y] = 1.0 - (1.0 - point[y]) / self.band;
                }
            }
        }
        Ok(points.into_flattened())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::apply;

    #[test]
    fn a_photo_has_the_level_and_the_positions_of_its_stitch() {
        let bytes = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(crate::parse_trailer(bytes).unwrap());
        let size = 960;
        assert_ne!(stitcher.level, Ok(IDENTITY));
        let view = LiveView::photo(&stitcher, size).unwrap();
        let model = stitcher.model(size).unwrap();
        // Directions all around the sphere.
        let directions: Vec<[f32; 3]> = (0..500)
            .map(|i| {
                let (turn, height) = (i as f32 * 2.4, i as f32 / 250.0 - 0.998);
                let ring = (1.0 - height * height).sqrt();
                [ring * turn.sin(), height, ring * turn.cos()]
            })
            .collect();
        let points = view.points(0, directions.as_flattened()).unwrap();
        assert_eq!(points.len(), 5 * directions.len());
        let mut checked = [0; 2];
        for (point, d) in points.as_chunks::<5>().0.iter().zip(&directions) {
            let ray = model.ray(&[d[0], d[1], -d[2]].map(f64::from));
            for l in 0..2 {
                if ray.phi[l] < model.half_fov {
                    let near = |got: f32, want: f64| {
                        assert!((f64::from(got) * size as f64 - 0.5 - want).abs() < 0.01)
                    };
                    near(point[2 * l], ray.u[l]);
                    near(point[2 * l + 1], ray.v[l]);
                    checked[l] += 1;
                }
            }
            if ray.phi.iter().all(|&phi| phi < model.half_fov) {
                assert!((f64::from(point[4]) - ray.alpha).abs() < 1e-3);
            }
        }
        assert!(checked[0] > 200 && checked[1] > 200, "{checked:?}");
        // The level turns the view: without it, the positions are different.
        let level = stitcher.level.clone().unwrap();
        assert!(apply(&level, &[0.0, 1.0, 0.0])[1] < 0.9999);
    }

    #[test]
    fn a_photo_shows_the_same_lens_as_its_stitch() {
        let bytes = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(crate::parse_trailer(bytes).unwrap());
        let (width, height) = (256, 128);
        // Lens 0 is the left half: dark. Lens 1 is bright.
        let raw: Vec<u8> = (0..width * height)
            .map(|i| if i % width < height { 50 } else { 200 })
            .collect();
        let source = crate::Image {
            width,
            height,
            channels: 1,
            data: &raw,
        };
        let stitched = stitcher.photo(&source, None).unwrap();
        let view = LiveView::photo(&stitcher, height).unwrap();
        let directions: Vec<f32> = (0..width * height)
            .flat_map(|i| {
                let turn = ((i % width) as f32 + 0.5) / width as f32 * std::f32::consts::TAU;
                let down = ((i / width) as f32 + 0.5) / height as f32 * std::f32::consts::PI;
                let ring = down.sin();
                [-ring * turn.sin(), down.cos(), -ring * turn.cos()]
            })
            .collect();
        let points = view.points(0, &directions).unwrap();
        let mut checked = [0; 2];
        for (i, (point, &value)) in points.chunks(5).zip(&stitched).enumerate() {
            let weight = point[4];
            if weight == 0.0 || weight == 1.0 {
                assert_eq!(value < 125, weight == 1.0, "pixel {i}: {value}");
                checked[weight as usize] += 1;
            }
        }
        assert!(checked[0] > 10_000 && checked[1] > 10_000, "{checked:?}");
    }

    #[test]
    fn a_wrong_frame_or_direction_is_an_error() {
        let bytes = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(crate::parse_trailer(bytes).unwrap());
        let view = LiveView::photo(&stitcher, 64).unwrap();
        assert!(view.points(0, &[]).unwrap().is_empty());
        for (n, directions) in [(1, &[0.0; 3][..]), (0, &[0.0; 4])] {
            let error = view.points(n, directions).unwrap_err();
            assert!(matches!(error, Error::InvalidArgument(_)), "{error}");
        }
        assert!(LiveView::photo(&stitcher, 7).is_err());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn points_do_not_wait_for_a_stitch() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let bytes = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(crate::parse_trailer(bytes).unwrap());
        let view = LiveView::photo(&stitcher, 64).unwrap();
        // All rayon threads are busy, as with the stitch of a frame.
        let (stop, stopped) = channel::<()>();
        let stopped = std::sync::Mutex::new(stopped);
        std::thread::scope(|scope| {
            scope.spawn(|| rayon::broadcast(|_| stopped.lock().unwrap().recv().is_err()));
            std::thread::sleep(Duration::from_millis(200));
            let (done, points) = channel();
            scope.spawn(move || done.send(view.points(0, &[0.5; 3000]).unwrap().len()));
            let got = points.recv_timeout(Duration::from_secs(5));
            drop(stop);
            assert_eq!(got, Ok(5000));
        });
    }

    #[test]
    fn a_video_uses_its_frame_and_the_small_copy() {
        let bytes = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(crate::parse_trailer(bytes).unwrap());
        let turned = crate::math::rotate_matrix(12.0, -25.0, 40.0);
        let rotations = [FrameRotation::fixed(IDENTITY), FrameRotation::fixed(turned)];
        let d = [0.3f32, 0.2, 1.0];
        for small_copy in [false, true] {
            let view = LiveView::video(&stitcher, rotations.clone(), 832, small_copy).unwrap();
            let options = FrameOptions {
                small_copy,
                ..Default::default()
            };
            let frames = stitcher.frame_stitcher_with(832, &options).unwrap();
            for (n, rotation) in rotations.iter().enumerate() {
                let want = frames.view_points(rotation, &[d]).into_flattened();
                assert_eq!(view.points(n, &d).unwrap(), want);
            }
        }
        let x = |small| {
            LiveView::video(&stitcher, rotations.clone(), 832, small)
                .unwrap()
                .points(1, &d)
                .unwrap()[0]
        };
        assert!(((x(true) - x(false)) * 832.0 - 0.39).abs() < 1e-3);
    }

    #[test]
    fn a_photo_without_a_level_is_an_error() {
        let bytes = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let mut stitcher = Stitcher::new(crate::parse_trailer(bytes).unwrap());
        stitcher.level = Err("no motion data".into());
        assert!(matches!(
            LiveView::photo(&stitcher, 64),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn a_row_rotation_of_one_time_is_an_error() {
        let bytes = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(crate::parse_trailer(bytes).unwrap());
        for wrong in [
            FrameRotation {
                centre: IDENTITY,
                rows: [vec![IDENTITY], Vec::new()],
            },
            FrameRotation::fixed([[f64::NAN; 3]; 3]),
        ] {
            let view = LiveView::video(&stitcher, [wrong], 64, false);
            assert!(matches!(view, Err(Error::InvalidArgument(_))));
        }
    }

    #[test]
    fn a_bullet_time_clip_has_the_rows_of_its_band_streams() {
        let bytes = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let mut stitcher = Stitcher::new(crate::parse_trailer(bytes).unwrap());
        stitcher.trailer.window_crop = Some([5376.0, 5376.0, 5312.0, 2656.0, 0.0, 1328.0]);
        let row = crate::band_offset(&stitcher.trailer, 64, 32)
            .unwrap()
            .unwrap();
        // Below and above the horizon.
        let directions = [0.3, -0.4, 1.0, 0.3, 0.4, 1.0];
        for small_copy in [false, true] {
            let rotations = [FrameRotation::fixed(IDENTITY)];
            let view = LiveView::video(&stitcher, rotations.clone(), 64, small_copy).unwrap();
            let got = view.points(0, &directions).unwrap();
            let square = view
                .frames
                .view_points(&rotations[0], directions.as_chunks().0);
            for (got, mut want) in got.as_chunks::<5>().0.iter().zip(square) {
                // A small copy has the full square.
                if !small_copy {
                    for y in [1, 3] {
                        want[y] = (want[y] * 64.0 - row as f32) / 32.0;
                    }
                }
                let near = got
                    .iter()
                    .zip(want)
                    .all(|(got, want)| (got - want).abs() < 1e-5);
                assert!(near, "{got:?} {want:?}");
            }
            assert!((0.0..1.0).contains(&got[1]), "{got:?}");
            assert_eq!(got[6] < 0.0, !small_copy, "{got:?}");
        }
    }
}
