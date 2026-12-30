//! This module stitches the frames of a video one at a time, with a different rotation for each frame.
//!
//! The lens model is slow: each ray needs trigonometry and a polynomial. Thus, the module calculates it only on a
//! grid of the output: one exact ray for each `step` x `step` pixels (approximately 0.375 degree), with the
//! rotation of the frame. Between the grid points, it interpolates the lens positions linearly. The lens positions
//! change slowly over the output, thus the grid adds less than 0.02 pixel at 8K. The chroma samples use the same
//! grid.
//! Insta360 Studio uses a similar design on the GPU: a lens lookup map, and a rotation matrix for each frame.
//!
//! The seam flow (see `seamflow`) moves the lens positions at the grid points near the seam. Studio uses a neural
//! flow for videos; the library uses the DIS flow of the photo export, or a network that the user supplies (see
//! `seam_model`), with the mean of the flows of the frames t - 2 to t + 2 for frame t, as Studio does for its
//! neural flow.
//!
//! The colour fusion (see `fusion`) is calculated for each frame from the frame itself, as Studio does. The stitch
//! changes the colour of each lens near the seam before the blend, in a second pass over the pixels where a gain is
//! not 1.

use crate::error::{invalid, unsupported, Result};
use crate::fusion::{FusionGeometry, FusionHistory, FusionMaps};
use crate::lens::{blend_weight, column_angle, direction, row_angle, LensModel};
use crate::math::{apply, Mat3, Vec3};
use crate::samples::{EightBits, Samples, TenBits};
use crate::seamflow::{Flows, Geometry, SeamFlow, Strips};
use crate::stitch::MAX_VIDEO_WIDTH;
use std::sync::OnceLock;

#[cfg(feature = "parallel")]
use rayon::prelude::*;

#[cfg(feature = "gpu")]
mod gpu;
#[cfg(feature = "gpu")]
pub use gpu::GpuVideo;
mod sequence;
pub use sequence::{VideoStitcher, VideoStitcherOptions};

/// The output pixels between two grid points (one direction) for an output of `width`: 8 at 7680, 2 at 1664 (the
/// small copy of an X5 video), 1 (exact) up to 960. At 7680, 8 gives a position error of less than 0.02 pixel and needs 1/64 of the rays of an exact stitch.
fn grid_step(width: usize) -> usize {
    width.div_ceil(960)
}

fn check_lens_size(lens_size: usize) -> Result<()> {
    if lens_size < 8 || !lens_size.is_multiple_of(2) || lens_size > MAX_VIDEO_WIDTH {
        return unsupported(format!("unsupported lens stream size {lens_size}"));
    }
    Ok(())
}

/// The lens model at one output position: u0, v0, u1, v1 (lens pixels), the seam weight of lens 0, and how far
/// inside the field of view of each lens the ray is (degrees, positive inside).
type Point = [f32; 7];

/// The rotations of one frame. A rolling shutter reads the sensor rows one after the other: each row has its
/// own time, thus its own rotation.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameRotation {
    /// The output direction -> camera rotation at the frame time (the centre row of lens 0).
    pub centre: Mat3,
    /// For each lens: the rotations at evenly spaced times from the first (top) to the last (bottom) row of that
    /// lens. Empty: the same rotation for all rows (no rolling shutter correction).
    pub rows: [Vec<Mat3>; 2],
}

impl FrameRotation {
    /// One rotation for all rows.
    pub fn fixed(rotation: Mat3) -> Self {
        FrameRotation {
            centre: rotation,
            rows: [Vec::new(), Vec::new()],
        }
    }
}

/// The rotation at the fraction `f` (0 = top row, 1 = bottom row) of evenly spaced row rotations. The rotations
/// of one frame differ by less than a degree, thus a linear interpolation of the matrices is sufficient.
fn row_rotation(rows: &[Mat3], f: f64) -> Mat3 {
    let x = f * (rows.len() - 1) as f64;
    let i = (x as usize).min(rows.len() - 2);
    let w = x - i as f64;
    std::array::from_fn(|r| {
        std::array::from_fn(|c| rows[i][r][c] * (1.0 - w) + rows[i + 1][r][c] * w)
    })
}

/// The seam flow of one video frame, from [`FrameStitcher::frame_flow`].
#[derive(Debug, Clone)]
pub struct FrameFlow(Flows);

impl FrameFlow {
    /// The mean of the flows of several frames. For frame t, Insta360 uses the frames t - 2 to t + 2.
    /// `flows` must not be empty.
    pub fn mean(flows: &[&FrameFlow]) -> FrameFlow {
        assert!(!flows.is_empty(), "the mean of no flows");
        FrameFlow(Flows::mean(&flows.iter().map(|f| &f.0).collect::<Vec<_>>()))
    }
}

/// For the training of a seam model: what the seam-model feature gives a network for one frame, and the source of
/// it. From [`FrameStitcher::seam_dump`]. Not a stable interface.
#[cfg(feature = "seam-dump")]
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct SeamDump {
    /// The network inputs: the grey strip of each lens, 64 x 544, row by row.
    pub inputs: [Vec<u8>; 2],
    /// The belt of each lens before the reduction to the network input, 180 x 3240, row by row.
    pub belts: [Vec<u8>; 2],
    /// The flows of this frame after the rules of the library, 60 x 1080 each, in belt pixels: L2R u, L2R v, R2L
    /// u, R2L v. They come from the seam model of the stitcher, or from the DIS flow without one. There is no
    /// mean of 5 frames.
    pub flows: Option<[Vec<f32>; 4]>,
    /// The time that the flows took.
    pub flow_seconds: Option<f64>,
}

/// For the training of a seam model: the masks of the two lenses, from [`FrameStitcher::seam_dump_masks`]. Not a
/// stable interface.
#[cfg(feature = "seam-dump")]
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq)]
pub struct SeamDumpMasks {
    /// The masks that a seam model gets, 64 x 544, 0 to 255.
    pub network: [Vec<u8>; 2],
    /// Their source at the belt size, 60 x 1080, 0 or 255.
    pub belt: [Vec<u8>; 2],
}

/// The colour fusion of one video frame, from [`FrameStitcher::frame_fusion`].
#[derive(Debug, Clone)]
pub struct FrameFusion(FusionMaps);

/// The frames that the caller has and the frames that it wants, for [`crate::Stitcher::frame_stitcher_with`].
#[derive(Clone, Debug, Default)]
pub struct FrameOptions {
    /// The width of the output. `None`: two times the size of the lens streams.
    pub width: Option<usize>,
    /// The size of the lens pictures, when the caller scales them ([`FrameStitcher::with_scaled_lenses`]).
    pub scaled_lens_size: Option<usize>,
    /// The file is a small copy, `.lrv` ([`FrameStitcher::with_small_copy_lenses`]).
    pub small_copy: bool,
    /// The frames have 10 bits for each sample ([`FrameStitcher::with_ten_bits`]).
    pub ten_bits: bool,
    /// The network of the seam flow ([`FrameStitcher::with_seam_model`]). `None`: the DIS flow.
    #[cfg(feature = "seam-model")]
    pub seam_model: Option<crate::SeamModel>,
    /// Mixes the flow of the network with the DIS flow ([`FrameStitcher::with_seam_mix`]).
    #[cfg(feature = "seam-model")]
    pub seam_mix: bool,
}

/// Stitches the frames of a video. See the module documentation.
pub struct FrameStitcher {
    model: LensModel,
    lens_size: usize,
    width: usize,
    step: usize,
    /// The frames have 10 bits for each sample ([`FrameStitcher::with_ten_bits`]).
    ten_bits: bool,
    /// The seam strips, made at the first seam flow. `None` for a model without the Studio blend.
    strips: OnceLock<Option<Strips>>,
    /// The network of the seam flow. `None`: the DIS flow.
    #[cfg(feature = "seam-model")]
    seam_model: Option<crate::SeamModel>,
    /// Mix the network flow with the DIS flow ([`FrameStitcher::with_seam_mix`]).
    #[cfg(feature = "seam-model")]
    seam_mix: bool,
    /// The lens positions and the invalid mask of the colour fusion, made at the first colour fusion.
    fusion: OnceLock<FusionGeometry>,
    /// sin and cos of the polar angle of each grid row, and of the azimuth of each grid column.
    /// Grid point (i, j) is at the centre of output pixel (i * step, j * step).
    grid_rows: Vec<(f64, f64)>,
    grid_cols: Vec<(f64, f64)>,
}

impl FrameStitcher {
    /// Makes a stitcher for lens streams of `lens_size` x `lens_size` and an output of `width` x `width / 2`.
    /// Make `model` for this lens size and with the identity as level rotation: each frame gives its rotation.
    pub fn new(model: &LensModel, lens_size: usize, width: usize) -> Result<Self> {
        if model.level != crate::math::IDENTITY {
            // A level rotation in the model and the frame rotation would turn the image two times.
            return invalid(
                "make the model of a frame stitcher with the identity as level rotation",
            );
        }
        check_lens_size(lens_size)?;
        if width == 0 || !width.is_multiple_of(4) || width > MAX_VIDEO_WIDTH {
            return invalid(format!(
                "the output width must be a multiple of 4 and at most {MAX_VIDEO_WIDTH}, not {width}"
            ));
        }
        let height = width / 2;
        let step = grid_step(width);
        Ok(FrameStitcher {
            model: model.clone(),
            lens_size,
            width,
            step,
            ten_bits: false,
            strips: OnceLock::new(),
            #[cfg(feature = "seam-model")]
            seam_model: None,
            #[cfg(feature = "seam-model")]
            seam_mix: false,
            fusion: OnceLock::new(),
            // One more grid point after the last pixel, thus each pixel has grid points on its two sides.
            grid_rows: (0..=height.div_ceil(step))
                .map(|j| row_angle(j * step, height))
                .collect(),
            grid_cols: (0..=width.div_ceil(step))
                .map(|i| column_angle(i * step, width))
                .collect(),
        })
    }

    /// For the lens pictures of a small copy (`.lrv`): they are 0.39 pixel to the right of and below the pictures of
    /// the recording. The camera takes the first pixel of each block, not the mean: (1 - 832 / 3840) / 2. In 4
    /// recordings of 3 sizes we measured 0.29 to 0.45 pixel, on both lenses. Call it before `with_scaled_lenses`.
    pub fn with_small_copy_lenses(mut self) -> Self {
        self.model.shift(0.39);
        self
    }

    /// Changes the size of the input frames: the caller scales the lens streams to `lens_size` x `lens_size` before
    /// the stitch, for example for an output that is narrower than two lens streams. Make the stitcher for the size of
    /// the streams in the file, then call this. A stitcher that is made for the smaller size reads each lens up to
    /// 0.5 pixel from the correct position.
    pub fn with_scaled_lenses(mut self, lens_size: usize) -> Result<Self> {
        check_lens_size(lens_size)?;
        if lens_size != self.lens_size {
            self.model.resize(self.lens_size, lens_size);
            self.lens_size = lens_size;
            // They are for the old size.
            self.strips = OnceLock::new();
            self.fusion = OnceLock::new();
        }
        Ok(self)
    }

    /// The input and the output frames have 10 bits for each sample: yuv420p10le in place of yuv420p (each sample is
    /// two bytes, the low byte first), full range. The frames have two times the bytes. The seam flow uses the upper
    /// 8 bits. Call it before [`FrameStitcher::gpu_video`].
    pub fn with_ten_bits(mut self) -> Self {
        self.ten_bits = true;
        self
    }

    /// The bytes of one sample of a frame.
    fn sample_bytes(&self) -> usize {
        match self.ten_bits {
            true => TenBits::BYTES,
            false => EightBits::BYTES,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.width / 2
    }

    /// The size of one input frame: yuv420p, the two lens streams stacked (lens 0 on top), `size` x `2 * size`. With
    /// [`FrameStitcher::with_ten_bits`]: yuv420p10le.
    pub fn input_frame_bytes(&self) -> usize {
        self.lens_size * self.lens_size * 3 * self.sample_bytes()
    }

    /// The size of one output frame: yuv420p, `width` x `width / 2`. With [`FrameStitcher::with_ten_bits`]:
    /// yuv420p10le.
    pub fn output_frame_bytes(&self) -> usize {
        self.width * self.width / 2 * 3 / 2 * self.sample_bytes()
    }

    /// The luma of the input frame `src` with 8 bits, with lens 1 to the right of lens 0.
    fn grey<'a>(&self, src: &'a [u8]) -> impl Fn(usize, usize) -> u8 + Sync + 'a {
        let (size, ten_bits) = (self.lens_size, self.ten_bits);
        move |x, y| {
            let i = (x / size * size + y) * size + x % size;
            match ten_bits {
                true => TenBits::upper(src, i),
                false => src[i],
            }
        }
    }

    /// The exact lens model at each grid point, for the rotations of one frame.
    /// With a rolling shutter (as Insta360 `FlowstateRender2::backMapPoint`): the rotation at the frame time gives
    /// the row v of each lens. Then the rotation at the time of that row, `t - sweep / 2 + sweep * v / size`, gives
    /// the position in that lens. The seam weight comes from the rotation at the frame time.
    /// With `seam`, the lens positions near the seam move, and the seam weight uses the lens masks at the moved
    /// positions (as for a photo).
    fn grid(&self, rotation: &FrameRotation, seam: Option<&SeamFlow>) -> Vec<Point> {
        let gw = self.grid_cols.len();
        let point = |k: usize| {
            let p = direction(self.grid_rows[k / gw], self.grid_cols[k % gw]);
            self.point(rotation, &p, seam)
        };
        let count = gw * self.grid_rows.len();
        #[cfg(feature = "parallel")]
        return (0..count).into_par_iter().map(point).collect();
        #[cfg(not(feature = "parallel"))]
        return (0..count).map(point).collect();
    }

    /// The lens model for the output direction `p`.
    fn point(&self, rotation: &FrameRotation, p: &Vec3, seam: Option<&SeamFlow>) -> Point {
        let size = self.lens_size as f64;
        let ray = self.model.ray(&apply(&rotation.centre, p));
        let mut point = [
            ray.u[0] as f32,
            ray.v[0] as f32,
            ray.u[1] as f32,
            ray.v[1] as f32,
            ray.alpha as f32,
            (self.model.half_fov - ray.phi[0]) as f32,
            (self.model.half_fov - ray.phi[1]) as f32,
        ];
        for (l, rows) in rotation.rows.iter().enumerate() {
            if rows.is_empty() {
                continue;
            }
            let row = row_rotation(rows, (ray.v[l] / size).clamp(0.0, 1.0));
            let (u, v, phi) = self.model.lens_ray(l, &apply(&row, p));
            point[2 * l] = u as f32;
            point[2 * l + 1] = v as f32;
            point[5 + l] = (self.model.half_fov - phi) as f32;
        }
        let d = apply(&rotation.centre, p);
        if let Some(shift) = seam.and_then(|seam| seam.shift(&d)) {
            for l in 0..2 {
                point[2 * l] += shift[l].0;
                point[2 * l + 1] += shift[l].1;
            }
            if let Some(blend) = &self.model.blend {
                let moved = std::array::from_fn(|l| {
                    (
                        ray.u[l] + f64::from(shift[l].0),
                        ray.v[l] + f64::from(shift[l].1),
                    )
                });
                point[4] = blend.weight(&d, moved) as f32;
            }
        }
        point
    }

    /// The data to draw a live view: for each view direction, where the two lens pictures show it. The app draws only
    /// the part of the sphere on its screen, directly from the decoded lens pictures: give the directions of the corners
    /// of a mesh on the screen (one for each 30 to 40 pixels is sufficient), use the positions as texture coordinates and
    /// mix the two samples with the weight. It needs no stitched frame. The seam flow and the colour fusion are not in it.
    ///
    /// A direction is x (right), y (up), z (to the centre of the stitched picture), of any length. The result has for
    /// each one: x and y in lens 0, x and y in lens 1 (0 to 1 over the lens picture, from its top left corner), and the
    /// weight of lens 0 (0 to 1).
    pub fn view_points(&self, rotation: &FrameRotation, directions: &[[f32; 3]]) -> Vec<[f32; 5]> {
        let size = self.lens_size as f32;
        let view = |d: &[f32; 3]| {
            // See `direction`: the centre of the output is at -z.
            let p = [d[0], d[1], -d[2]].map(f64::from);
            let point = self.point(rotation, &p, None);
            let weight = blend_weight(point[5] >= 0.0, point[6] >= 0.0, point[4]);
            let [x0, y0, x1, y1] = [0, 1, 2, 3].map(|i| (point[i] + 0.5) / size);
            [x0, y0, x1, y1, weight]
        };
        #[cfg(feature = "parallel")]
        return directions.par_iter().map(view).collect();
        #[cfg(not(feature = "parallel"))]
        return directions.iter().map(view).collect();
    }

    /// Stitches one frame. `rotation` is the output direction -> camera rotation of the frame
    /// (see [`crate::frame_orientations`]). `src` has `input_frame_bytes`, `out` has `output_frame_bytes`.
    /// For the rolling shutter correction and the seam flow, use [`FrameStitcher::stitch_yuv420_flow`].
    pub fn stitch_yuv420(&self, rotation: &Mat3, src: &[u8], out: &mut [u8]) -> Result<()> {
        self.stitch_yuv420_flow(&FrameRotation::fixed(*rotation), None, src, out)
    }

    /// Makes the seam flow of each frame ([`FrameStitcher::frame_flow`]) with the network `model` in place of the
    /// DIS flow. The map update then has the wider band of a Studio video with the neural flow. An error for a
    /// lens model without the Studio blend: it has no seam flow. Give the stitch only flows from this stitcher: a
    /// flow of a stitcher without a model has a different band.
    #[cfg(feature = "seam-model")]
    pub fn with_seam_model(mut self, model: crate::SeamModel) -> Result<Self> {
        if self.model.blend.is_none() {
            return unsupported("a seam model needs a lens model with the Studio blend");
        }
        self.seam_model = Some(model);
        // The strips of the DIS flow have a different geometry.
        self.strips = OnceLock::new();
        Ok(self)
    }

    /// Mixes the flow of the seam model with the DIS flow of the same frame. Where DIS moves less than 3 strip
    /// pixels across the seam (an object farther than approximately 1.2 m), the flow is the network flow. Where DIS
    /// moves more than 5 strip pixels (nearer than approximately 0.75 m), the flow is the DIS flow. Between the two,
    /// the flow is a mix. Each frame then also calculates the DIS flow, at the same time as the network with the
    /// feature `parallel`. Call it after
    /// [`FrameStitcher::with_seam_model`]: an error for a stitcher without a seam model.
    #[cfg(feature = "seam-model")]
    pub fn with_seam_mix(mut self) -> Result<Self> {
        if self.seam_model.is_none() {
            return invalid("the seam mix needs a seam model");
        }
        self.seam_mix = true;
        Ok(self)
    }

    /// The geometry of the map update of the seam flow.
    fn geometry(&self) -> Geometry {
        #[cfg(feature = "seam-model")]
        if self.seam_model.is_some() {
            return Geometry::EXPANDED;
        }
        Geometry::DIS
    }

    /// The seam strips. `None` for a model without the Studio blend.
    pub(crate) fn strips(&self) -> Option<&Strips> {
        self.strips
            .get_or_init(|| {
                Strips::with_scale(&self.model, self.lens_size as f64, 1.0, self.geometry())
            })
            .as_ref()
    }

    /// The seam flow of one input frame (`input_frame_bytes`, see [`FrameStitcher::stitch_yuv420_flow`]).
    /// `None` for a model without the Studio blend. The DIS flow takes approximately 0.1 s, independent of the size.
    /// With a seam model ([`FrameStitcher::with_seam_model`]), the network makes the flow, and an error of the
    /// network is an error of the frame. With the seam mix ([`FrameStitcher::with_seam_mix`]), the flow is a mix of
    /// the network flow and the DIS flow. Studio uses the mean of the flows of 5 frames ([`FrameFlow::mean`]).
    pub fn frame_flow(&self, src: &[u8]) -> Result<Option<FrameFlow>> {
        self.check_input(src)?;
        let Some(strips) = self.strips() else {
            return Ok(None);
        };
        let render = strips.render(self.grey(src));
        #[cfg(feature = "seam-model")]
        if let Some(net) = &self.seam_model {
            // With the seam mix, the network and the DIS flow use the same strips and run at the same time.
            let net_flows = || strips.model_flows(net, &self.model, &render);
            let dis_flows = || self.seam_mix.then(|| strips.flows(&render));
            #[cfg(feature = "parallel")]
            let (flows, dis) = rayon::join(net_flows, dis_flows);
            #[cfg(not(feature = "parallel"))]
            let (flows, dis) = (net_flows(), dis_flows());
            let flows = flows?;
            return Ok(Some(FrameFlow(match dis {
                Some(dis) => Flows::mix(&dis, &flows),
                None => flows,
            })));
        }
        Ok(Some(FrameFlow(strips.flows(&render))))
    }

    /// For the training of a seam model: the data of one input frame (as [`FrameStitcher::frame_flow`]), with its
    /// flows if `flows`. The inputs are those of a seam model, also for a stitcher without one. `None` for a model
    /// without the Studio blend.
    #[cfg(feature = "seam-dump")]
    #[doc(hidden)]
    pub fn seam_dump(&self, src: &[u8], flows: bool) -> Result<Option<SeamDump>> {
        self.check_input(src)?;
        let Some(strips) = self.strips() else {
            return Ok(None);
        };
        let [(belt0, input0), (belt1, input1)] = strips.dump(self.grey(src));
        let start = std::time::Instant::now();
        let flow = match flows {
            true => self.frame_flow(src)?,
            false => None,
        };
        Ok(Some(SeamDump {
            inputs: [input0, input1],
            belts: [belt0, belt1],
            flow_seconds: flow.as_ref().map(|_| start.elapsed().as_secs_f64()),
            flows: flow.map(|f| f.0.planes().map(<[f32]>::to_vec)),
        }))
    }

    /// For the training of a seam model: the masks of the lenses. They are the same for each frame. `None` for a
    /// model without the Studio blend.
    #[cfg(feature = "seam-dump")]
    #[doc(hidden)]
    pub fn seam_dump_masks(&self) -> Option<SeamDumpMasks> {
        let (network, belt) = self.strips()?.dump_masks(&self.model);
        Some(SeamDumpMasks { network, belt })
    }

    /// The colour fusion of one input frame (`input_frame_bytes`, full range, BT.709, as the X5 records). As the
    /// Studio export ("Chromatic Calibration"), it matches the colours of the two lenses at the seam. Studio
    /// calculates it for each frame. See [`FrameStitcher::stitch_yuv420_full`].
    pub fn frame_fusion(&self, src: &[u8]) -> Result<FrameFusion> {
        self.frame_fusion_after(src, &mut FusionHistory::default())
    }

    /// As [`FrameStitcher::frame_fusion`], for the next frame of a video: as Insta360 Studio, the solve starts from
    /// the frame before (`history`, see [`crate::FusionHistory`]). Call it for the frames in order.
    pub fn frame_fusion_after(
        &self,
        src: &[u8],
        history: &mut FusionHistory,
    ) -> Result<FrameFusion> {
        self.check_input(src)?;
        Ok(match self.ten_bits {
            true => self.fusion_of::<TenBits>(src, history),
            false => self.fusion_of::<EightBits>(src, history),
        })
    }

    fn fusion_of<S: Samples>(&self, src: &[u8], history: &mut FusionHistory) -> FrameFusion {
        let size = self.lens_size;
        let lenses = Lenses::new::<S>(src, size);
        let geometry = self
            .fusion
            .get_or_init(|| FusionGeometry::new(&self.model, size));
        FrameFusion(crate::fusion::fusion_maps_after(
            geometry,
            |l, u, v| {
                lenses
                    .rgb::<S>(l, u as f32, v as f32)
                    .map(|c| c.clamp(0.0, 255.0))
            },
            history,
        ))
    }

    /// Stitches one frame with a rotation for each sensor row and the seam `flow` (for example the mean of
    /// [`FrameStitcher::frame_flow`] of the frames t - 2 to t + 2). `None`: no seam flow.
    pub fn stitch_yuv420_flow(
        &self,
        rotation: &FrameRotation,
        flow: Option<&FrameFlow>,
        src: &[u8],
        out: &mut [u8],
    ) -> Result<()> {
        self.stitch_yuv420_full(rotation, flow, None, src, out)
    }

    /// Checks the size of an input frame.
    fn check_input(&self, src: &[u8]) -> Result<()> {
        if src.len() != self.input_frame_bytes() {
            return invalid(format!(
                "a frame must have {} input bytes, not {}",
                self.input_frame_bytes(),
                src.len()
            ));
        }
        Ok(())
    }

    /// Checks the sizes of a frame and of its output, and the rotation.
    fn check_frame(&self, rotation: &FrameRotation, src: &[u8], out: &[u8]) -> Result<()> {
        self.check_input(src)?;
        if out.len() != self.output_frame_bytes() {
            return invalid(format!(
                "a frame must have {} output bytes, not {}",
                self.output_frame_bytes(),
                out.len()
            ));
        }
        let all = std::iter::once(&rotation.centre).chain(rotation.rows.iter().flatten());
        if all.flatten().flatten().any(|v| !v.is_finite()) {
            return invalid("the frame rotation is not finite");
        }
        if rotation.rows.iter().any(|rows| rows.len() == 1) {
            return invalid("the row rotations of a lens need at least two times");
        }
        Ok(())
    }

    /// As [`FrameStitcher::stitch_yuv420_flow`], with the colour `fusion` of the frame (from
    /// [`FrameStitcher::frame_fusion`]). `None`: no colour fusion. Near the seam, the stitch changes the colour of
    /// each lens before the blend, as the Studio shader does.
    pub fn stitch_yuv420_full(
        &self,
        rotation: &FrameRotation,
        flow: Option<&FrameFlow>,
        fusion: Option<&FrameFusion>,
        src: &[u8],
        out: &mut [u8],
    ) -> Result<()> {
        self.check_frame(rotation, src, out)?;
        match self.ten_bits {
            true => self.stitch::<TenBits>(rotation, flow, fusion, src, out),
            false => self.stitch::<EightBits>(rotation, flow, fusion, src, out),
        }
        Ok(())
    }

    fn stitch<S: Samples>(
        &self,
        rotation: &FrameRotation,
        flow: Option<&FrameFlow>,
        fusion: Option<&FrameFusion>,
        src: &[u8],
        out: &mut [u8],
    ) {
        let seam =
            flow.and_then(|flow| Some(SeamFlow::from_flows(&self.model, self.strips()?, &flow.0)));
        let grid = self.grid(rotation, seam.as_ref());
        let fused = fusion.map(|fusion| self.fused(rotation, fusion, &grid));
        let gw = self.grid_cols.len();
        let size = self.lens_size;
        let (w, h) = (self.width, self.height());
        // The bytes of one luma row and of one chroma row.
        let (row_bytes, chroma_row_bytes) = (w * S::BYTES, w / 2 * S::BYTES);
        let (out_luma, out_chroma) = out.split_at_mut(h * row_bytes);
        let (out_cb, out_cr) = out_chroma.split_at_mut(h / 2 * chroma_row_bytes);

        let line = |y: f32| grid_line(&grid, gw, self.step, y);
        let half = size / 2;
        let lenses = Lenses::new::<S>(src, size);
        let luma_lens = lenses.planes.map(|p| p.0);
        let cb_lens = lenses.planes.map(|p| p.1);
        let cr_lens = lenses.planes.map(|p| p.2);
        // Two luma rows and one chroma row (4:2:0, left siting) at a time. The colour fusion makes the pixels of its
        // active cells; the blend does not make them first.
        let pair = |cy: usize, (luma_rows, row_b, row_r): (&mut [u8], &mut [u8], &mut [u8])| {
            let active = fused.as_ref().map(|f| self.active_columns(f, cy));
            let skip = |x: usize| active.as_ref().is_some_and(|a| a[x]);
            for (y, row) in [2 * cy, 2 * cy + 1]
                .into_iter()
                .zip(luma_rows.chunks_mut(row_bytes))
            {
                fill(&line(y as f32), self.step, w, 1, |p, x| {
                    if !skip(x) {
                        S::put(row, x, blend::<S>(p, luma_lens, size));
                    }
                });
            }
            // Chroma (x, y) is at luma column 2x and between luma rows 2y and 2y + 1.
            fill(
                &line(2.0 * cy as f32 + 0.5),
                self.step,
                w,
                2,
                |p, luma_x| {
                    if skip(luma_x) {
                        return;
                    }
                    let x = luma_x / 2;
                    // Luma pixel centre (u, v) is at chroma (u / 2, (v - 0.5) / 2).
                    let c = [
                        p[0] * 0.5,
                        (p[1] - 0.5) * 0.5,
                        p[2] * 0.5,
                        (p[3] - 0.5) * 0.5,
                        p[4],
                        p[5],
                        p[6],
                    ];
                    S::put(row_b, x, blend::<S>(&c, cb_lens, half));
                    S::put(row_r, x, blend::<S>(&c, cr_lens, half));
                },
            );
            if let (Some(fused), Some(active)) = (&fused, &active) {
                self.fuse::<S>(fused, active, &lenses, cy, (luma_rows, row_b, row_r));
            }
        };
        #[cfg(feature = "parallel")]
        out_luma
            .par_chunks_mut(2 * row_bytes)
            .zip(out_cb.par_chunks_mut(chroma_row_bytes))
            .zip(out_cr.par_chunks_mut(chroma_row_bytes))
            .enumerate()
            .for_each(|(cy, ((l, b), r))| pair(cy, (l, b, r)));
        #[cfg(not(feature = "parallel"))]
        for (cy, ((l, b), r)) in out_luma
            .chunks_mut(2 * row_bytes)
            .zip(out_cb.chunks_mut(chroma_row_bytes))
            .zip(out_cr.chunks_mut(chroma_row_bytes))
            .enumerate()
        {
            pair(cy, (l, b, r));
        }
    }

    /// The gains of grid point `k` (lens 0, then lens 1, [r, g, b] each) for the rotations of one frame.
    fn grid_gains(&self, rotation: &FrameRotation, fusion: &FrameFusion, k: usize) -> [f32; 6] {
        let gw = self.grid_cols.len();
        // The camera direction of the grid point, as in `grid`.
        let d = apply(
            &rotation.centre,
            &direction(self.grid_rows[k / gw], self.grid_cols[k % gw]),
        );
        let [a, b] = fusion.0.gains_at(&d);
        [a[0], a[1], a[2], b[0], b[1], b[2]]
    }

    /// The colour fusion of one frame on the grid: each grid point with its gains, and the active grid cells.
    fn fused(&self, rotation: &FrameRotation, fusion: &FrameFusion, grid: &[Point]) -> Fused {
        let gw = self.grid_cols.len();
        let wide_point = |k: usize| -> Wide {
            let gains = self.grid_gains(rotation, fusion, k);
            std::array::from_fn(|i| if i < 7 { grid[k][i] } else { gains[i - 7] })
        };
        #[cfg(feature = "parallel")]
        let wide: Vec<Wide> = (0..grid.len()).into_par_iter().map(wide_point).collect();
        #[cfg(not(feature = "parallel"))]
        let wide: Vec<Wide> = (0..grid.len()).map(wide_point).collect();
        // A grid cell (the square between four points) is active if one of its gains is not 1.
        let changed = |p: &Wide| p[7..].iter().any(|g| (g - 1.0).abs() > GAIN_EPSILON);
        let cells = gw - 1;
        let cell = |c: usize| {
            let (j, i) = (c / cells, c % cells);
            [(j, i), (j, i + 1), (j + 1, i), (j + 1, i + 1)]
                .iter()
                .any(|&(j, i)| changed(&wide[j * gw + i]))
        };
        let count = (grid.len() / gw - 1) * cells;
        #[cfg(feature = "parallel")]
        let active: Vec<bool> = (0..count).into_par_iter().map(cell).collect();
        #[cfg(not(feature = "parallel"))]
        let active: Vec<bool> = (0..count).map(cell).collect();
        Fused { wide, active }
    }

    /// For each luma column of chroma row `cy`: if the colour fusion makes its pixels (its cell in luma row 2cy or
    /// 2cy + 1 is active).
    fn active_columns(&self, fused: &Fused, cy: usize) -> Vec<bool> {
        let (step, cells) = (self.step, self.grid_cols.len() - 1);
        let rows = fused.active.len() / cells;
        let cell_row = |y: usize| (y / step).min(rows - 1);
        let (j0, j1) = (cell_row(2 * cy), cell_row(2 * cy + 1));
        let cell = |i: usize| fused.active[j0 * cells + i] || fused.active[j1 * cells + i];
        // Column x is in cell min(x / step, cells - 1).
        let mut columns = Vec::with_capacity(self.width);
        for i in 0..cells - 1 {
            let n = step.min(self.width - columns.len());
            columns.extend(std::iter::repeat_n(cell(i), n));
        }
        let rest = self.width - columns.len();
        columns.extend(std::iter::repeat_n(cell(cells - 1), rest));
        columns
    }

    /// The colour fusion of chroma row `cy` (luma rows 2cy and 2cy + 1): near the seam, where a gain is not 1, it
    /// makes the pixels with the colour of each lens changed before the blend (c' = (c + 255) * gain - 255 in RGB, as
    /// the Studio shader). It uses the same grid as the blend, thus the pixels agree with the blend where the gain
    /// is 1. `active` is from `active_columns`.
    fn fuse<S: Samples>(
        &self,
        fused: &Fused,
        active: &[bool],
        lenses: &Lenses,
        cy: usize,
        (luma_rows, row_b, row_r): (&mut [u8], &mut [u8], &mut [u8]),
    ) {
        let gw = self.grid_cols.len();
        let cells = gw - 1;
        // Y, Cb and Cr of the pixel at wide point `p`: the colour of each lens (chroma as in the blend), changed by
        // its gain, then the blend.
        let pixel = |p: &Wide| -> [f32; 3] {
            let colour = |l: usize| -> [f32; 3] {
                let c = lenses.rgb::<S>(l, p[2 * l], p[2 * l + 1]);
                std::array::from_fn(|k| {
                    ((c[k].clamp(0.0, 255.0) + 255.0) * p[7 + 3 * l + k] - 255.0).clamp(0.0, 255.0)
                })
            };
            let weight = blend_weight(p[5] > 0.0, p[6] > 0.0, p[4]);
            let c = if weight >= 1.0 {
                colour(0)
            } else if weight <= 0.0 {
                colour(1)
            } else {
                let (a, b) = (colour(0), colour(1));
                std::array::from_fn(|k| a[k] * weight + b[k] * (1.0 - weight))
            };
            ycc_from_rgb::<S>(&c)
        };
        let (w, step) = (self.width, self.step);
        let (top, bottom) = luma_rows.split_at_mut(w * S::BYTES);
        let lines = [2 * cy, 2 * cy + 1].map(|y| grid_line(&fused.wide, gw, step, y as f32));
        for x in (0..w).filter(|&x| active[x]) {
            let i = (x / step).min(cells - 1);
            let f = (x - i * step) as f32 / step as f32;
            let at = |line: &[Wide]| -> Wide {
                std::array::from_fn(|k| line[i][k] + (line[i + 1][k] - line[i][k]) * f)
            };
            let (c0, c1) = (pixel(&at(&lines[0])), pixel(&at(&lines[1])));
            // The colours can be outside the range.
            let put = |row: &mut [u8], x: usize, v: f32| S::put(row, x, v.clamp(0.0, S::MAX));
            put(top, x, c0[0]);
            put(bottom, x, c1[0]);
            if x % 2 == 0 {
                put(row_b, x / 2, (c0[1] + c1[1]) / 2.0);
                put(row_r, x / 2, (c0[2] + c1[2]) / 2.0);
            }
        }
    }
}

/// The grid (`columns` points in a row) at luma row position `y` (it can be between two rows): one point for each
/// grid column.
fn grid_line<const N: usize>(
    grid: &[[f32; N]],
    columns: usize,
    step: usize,
    y: f32,
) -> Vec<[f32; N]> {
    let j = ((y / step as f32) as usize).min(grid.len() / columns - 2);
    let f = y / step as f32 - j as f32;
    let (top, bottom) = (
        &grid[j * columns..(j + 1) * columns],
        &grid[(j + 1) * columns..(j + 2) * columns],
    );
    top.iter()
        .zip(bottom)
        .map(|(a, b)| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * f))
        .collect()
}

/// Walks each `stride`-th luma column x in `0..len` of one grid line (a point for each grid column, `step` pixels
/// apart) and gives `pixel(point, x)` the interpolated point at x.
#[inline(always)]
fn fill<const N: usize>(
    line: &[[f32; N]],
    step: usize,
    len: usize,
    stride: usize,
    mut pixel: impl FnMut(&[f32; N], usize),
) {
    for (k, pair) in line.windows(2).enumerate() {
        let start = k * step;
        if start >= len {
            break;
        }
        let (a, b) = (&pair[0], &pair[1]);
        let d: [f32; N] = std::array::from_fn(|i| (b[i] - a[i]) / step as f32);
        let first = start.next_multiple_of(stride);
        let mut p: [f32; N] = std::array::from_fn(|i| a[i] + d[i] * (first - start) as f32);
        for x in (first..(start + step).min(len)).step_by(stride) {
            pixel(&p, x);
            for i in 0..N {
                p[i] += d[i] * stride as f32;
            }
        }
    }
}

/// A grid point of the colour fusion: the `Point`, then the gains of lens 0 and lens 1 ([r, g, b] each).
type Wide = [f32; 13];

/// The colour fusion of one frame on the grid (see `FrameStitcher::fused`): the grid points with their gains, and
/// for each grid cell if one of its gains is not 1 (then the fusion makes its pixels).
struct Fused {
    wide: Vec<Wide>,
    active: Vec<bool>,
}

/// The planes of the two lenses of a yuv420p frame (lens 0 on top).
struct Lenses<'a> {
    size: usize,
    planes: [(&'a [u8], &'a [u8], &'a [u8]); 2],
}

impl<'a> Lenses<'a> {
    fn new<S: Samples>(src: &'a [u8], size: usize) -> Self {
        let luma = size * size * S::BYTES;
        let chroma = luma / 4;
        // Luma of lens 0 and lens 1, Cb of lens 0 and lens 1, Cr of lens 0 and lens 1.
        let lens = |l: usize| {
            (
                &src[l * luma..][..luma],
                &src[2 * luma + l * chroma..][..chroma],
                &src[2 * luma + (2 + l) * chroma..][..chroma],
            )
        };
        Lenses {
            size,
            planes: [lens(0), lens(1)],
        }
    }

    /// The colour of lens `l` at the lens position (u, v), with the chroma siting of the stitch (not clamped).
    fn rgb<S: Samples>(&self, l: usize, u: f32, v: f32) -> [f32; 3] {
        let (y, cb, cr) = self.planes[l];
        let half = self.size / 2;
        rgb_from_ycc::<S>(
            sample::<S>(y, self.size, u, v),
            sample::<S>(cb, half, u * 0.5, (v - 0.5) * 0.5),
            sample::<S>(cr, half, u * 0.5, (v - 0.5) * 0.5),
        )
    }
}

/// The colour (0 to 255) of a pixel from its samples Y, Cb and Cr (full range, BT.709: the X5 records this).
fn rgb_from_ycc<S: Samples>(y: f32, cb: f32, cr: f32) -> [f32; 3] {
    let (y, cb, cr) = (
        y * S::STEP,
        (cb - S::GREY) * S::STEP,
        (cr - S::GREY) * S::STEP,
    );
    [
        y + 1.5748 * cr,
        y - 0.18732 * cb - 0.46812 * cr,
        y + 1.8556 * cb,
    ]
}

/// The samples Y, Cb and Cr of a colour (0 to 255).
fn ycc_from_rgb<S: Samples>(c: &[f32; 3]) -> [f32; 3] {
    let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    [
        y / S::STEP,
        (c[2] - y) / 1.8556 / S::STEP + S::GREY,
        (c[0] - y) / 1.5748 / S::STEP + S::GREY,
    ]
}

/// A gain that is not 1 by more than this changes a pixel by less than one level at the most.
const GAIN_EPSILON: f32 = 1e-3;

/// The pixel at lens model point `p`. Outside the seam, one lens has the weight 0: that lens is not sampled.
#[inline(always)]
fn blend<S: Samples>(p: &Point, lens: [&[u8]; 2], size: usize) -> f32 {
    let weight = blend_weight(p[5] > 0.0, p[6] > 0.0, p[4]);
    if weight >= 1.0 {
        sample::<S>(lens[0], size, p[0], p[1])
    } else if weight <= 0.0 {
        sample::<S>(lens[1], size, p[2], p[3])
    } else {
        sample::<S>(lens[0], size, p[0], p[1]) * weight
            + sample::<S>(lens[1], size, p[2], p[3]) * (1.0 - weight)
    }
}

/// Bilinear sample of a `size` x `size` plane at (u, v), pixel centres at integer positions. Edges repeat.
#[inline(always)]
fn sample<S: Samples>(plane: &[u8], size: usize, u: f32, v: f32) -> f32 {
    let max = (size - 1) as f32;
    let (u, v) = (u.clamp(0.0, max), v.clamp(0.0, max));
    let (x, y) = (u as usize, v as usize);
    let (x1, y1) = ((x + 1).min(size - 1), (y + 1).min(size - 1));
    let (fx, fy) = (u - x as f32, v - y as f32);
    let p = |xx: usize, yy: usize| S::get(plane, yy * size + xx);
    (p(x, y) * (1.0 - fx) + p(x1, y) * fx) * (1.0 - fy)
        + (p(x, y1) * (1.0 - fx) + p(x1, y1) * fx) * fy
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blend::Design;
    use crate::lens::Lens;
    use crate::math::{axis_rotation, rotate_matrix, IDENTITY};

    fn x5_like(size: f64) -> LensModel {
        let lens = Lens {
            rotation: IDENTITY,
            cx: size / 2.0,
            cy: size / 2.0,
            radius: size * 0.492,
            mei: None,
        };
        LensModel {
            lenses: [
                lens,
                Lens {
                    rotation: axis_rotation('y', 180.0),
                    ..lens
                },
            ],
            coefficients: [0.0, 0.03159, -8.415e-5, 2.201e-6, -1.284e-8],
            half_fov: 97.5,
            level: IDENTITY,
            blend: None,
        }
    }

    /// A stitcher for the `x5_like` model with the Studio blend, and one input frame with a texture.
    fn textured_frame() -> (FrameStitcher, Vec<u8>) {
        textured_frame_with(false)
    }

    /// As `textured_frame`, with or without the lens guard.
    fn textured_frame_with(guard: bool) -> (FrameStitcher, Vec<u8>) {
        let size = 256;
        let model = x5_like(size as f64).with_blend(
            size as f64,
            if guard { Design::X5Guard } else { Design::X5 },
        );
        let frames = FrameStitcher::new(&model, size, 2 * size).unwrap();
        let mut src: Vec<u8> = (0..2 * size * size)
            .map(|k| {
                (128.0 + 100.0 * ((k % size) as f64 * 0.21 + (k / size) as f64 * 0.13).sin()) as u8
            })
            .collect();
        src.resize(frames.input_frame_bytes(), 128);
        (frames, src)
    }

    /// The frame of 8 bits as a frame of 10 bits (full range).
    fn ten_bit_frame(src: &[u8], luma: usize) -> Vec<u8> {
        let scale = 1023.0 / 255.0;
        src.iter()
            .enumerate()
            .flat_map(|(i, &v)| {
                let v = match i < luma {
                    true => f32::from(v) * scale,
                    false => 512.0 + (f32::from(v) - 128.0) * scale,
                };
                (v.round() as u16).to_le_bytes()
            })
            .collect()
    }

    fn ten_bit_samples(bytes: &[u8]) -> Vec<u16> {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| u16::from_le_bytes(b))
            .collect()
    }

    /// Gains that change all colours, a different change for each lens.
    fn some_gains() -> FrameFusion {
        let mut maps = FusionMaps::identity();
        for (l, gain) in maps.gain.iter_mut().enumerate() {
            gain.fill([1.02, 0.97, 1.05 - 0.04 * l as f32]);
        }
        FrameFusion(maps)
    }

    #[test]
    fn a_stitch_with_ten_bits_agrees_with_the_stitch_with_eight_bits() {
        let (frames, mut src) = textured_frame();
        let luma = 2 * 256 * 256;
        for (i, v) in src[luma..].iter_mut().enumerate() {
            *v = (100 + i % 57) as u8;
        }
        let (ten, _) = textured_frame();
        let ten = ten.with_ten_bits();
        let ten_src = ten_bit_frame(&src, luma);
        assert_eq!(ten.input_frame_bytes(), ten_src.len());
        assert_eq!(ten.output_frame_bytes(), 2 * frames.output_frame_bytes());

        let rotation = FrameRotation::fixed(rotate_matrix(2.0, 4.0, -3.0));
        let flow = frames.frame_flow(&src).unwrap();
        let ten_flow = ten.frame_flow(&ten_src).unwrap();
        let solved = frames.frame_fusion(&src).unwrap().0;
        let ten_solved = ten.frame_fusion(&ten_src).unwrap().0;
        let (mut worst, mut total) = (0f32, 0f32);
        for (a, b) in solved
            .gain
            .iter()
            .flatten()
            .zip(ten_solved.gain.iter().flatten())
        {
            for k in 0..3 {
                worst = worst.max((a[k] - b[k]).abs());
                total += (a[k] - b[k]).abs();
            }
        }
        // A gain of 0.005 changes a bright pixel by two levels of 8 bits. The mean difference is much smaller.
        let mean = total / (6 * solved.gain[0].len()) as f32;
        assert!(worst < 5e-3 && mean < 1e-4, "gains: {worst}, mean {mean}");
        let gains = some_gains();
        for (flow, ten_flow, fusion) in [
            (None, None, None),
            (flow.as_ref(), ten_flow.as_ref(), Some(&gains)),
        ] {
            let mut out = vec![0u8; frames.output_frame_bytes()];
            frames
                .stitch_yuv420_full(&rotation, flow, fusion, &src, &mut out)
                .unwrap();
            let mut ten_out = vec![0u8; ten.output_frame_bytes()];
            ten.stitch_yuv420_full(&rotation, ten_flow, fusion, &ten_src, &mut ten_out)
                .unwrap();
            let out_luma = frames.width() * frames.height();
            for (i, (&a, b)) in out.iter().zip(ten_bit_samples(&ten_out)).enumerate() {
                let (zero, ten_zero) = if i < out_luma {
                    (0.0, 0.0)
                } else {
                    (128.0, 512.0)
                };
                let b = (f32::from(b) - ten_zero) * 255.0 / 1023.0 + zero;
                assert!((f32::from(a) - b).abs() < 0.8, "sample {i}: {a} and {b}");
            }
        }
    }

    #[test]
    fn a_stitch_with_ten_bits_keeps_more_levels_than_eight_bits_have() {
        let (ten, _) = textured_frame();
        let ten = ten.with_ten_bits();
        let size = 256;
        // Each lens column has its own level: the sky from dark to bright, with steps of less than one 8-bit level.
        let samples = (0..3 * size * size).map(|i| match i < 2 * size * size {
            true => (300 + 2 * (i % size) + (i / size) % 2) as u16,
            false => 512,
        });
        let src: Vec<u8> = samples.flat_map(u16::to_le_bytes).collect();
        let gains = some_gains();
        for fusion in [None, Some(&gains)] {
            let mut out = vec![0u8; ten.output_frame_bytes()];
            let rotation = FrameRotation::fixed(IDENTITY);
            ten.stitch_yuv420_full(&rotation, None, fusion, &src, &mut out)
                .unwrap();
            let luma = &ten_bit_samples(&out)[..ten.width() * ten.height()];
            let levels: std::collections::BTreeSet<_> = luma.iter().collect();
            assert!(levels.len() > 300, "{} levels", levels.len());
            assert!(luma.iter().all(|&v| v < 1024));
        }
    }

    #[test]
    fn a_small_copy_has_its_lens_centres_to_the_right_and_down_before_the_scale() {
        let photo = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = crate::Stitcher::new(crate::parse_trailer(photo).unwrap());
        let frames = || stitcher.frame_stitcher(832, None).unwrap();
        let centres = |frames: FrameStitcher| frames.model.lenses.map(|lens| [lens.cx, lens.cy]);
        let recording = centres(frames());
        let small = centres(frames().with_small_copy_lenses());
        let half = centres(
            (frames().with_small_copy_lenses())
                .with_scaled_lenses(416)
                .unwrap(),
        );
        for l in 0..2 {
            for axis in 0..2 {
                assert!((small[l][axis] - recording[l][axis] - 0.39).abs() < 1e-9);
                assert!((half[l][axis] - ((small[l][axis] + 0.5) / 2.0 - 0.5)).abs() < 1e-9);
            }
        }
    }

    #[cfg(feature = "seam-model")]
    #[test]
    fn a_stitcher_with_a_seam_model_makes_the_flow_with_the_network() {
        use crate::seam_model::tests::fixture_model;
        fn shared<T: Send + Sync>() {}
        shared::<FrameStitcher>();
        let (frames, src) = textured_frame();
        let stitch = |frames: &FrameStitcher| {
            let flow = frames.frame_flow(&src).unwrap().expect("the Studio blend");
            let mut out = vec![0u8; frames.output_frame_bytes()];
            let rotation = FrameRotation::fixed(IDENTITY);
            frames
                .stitch_yuv420_flow(&rotation, Some(&flow), &src, &mut out)
                .unwrap();
            (flow, out)
        };
        assert_eq!(frames.geometry(), Geometry::DIS);
        let (dis_flow, dis) = stitch(&frames);
        let frames = frames.with_seam_model(fixture_model()).unwrap();
        assert_eq!(frames.geometry(), Geometry::EXPANDED);
        assert_eq!(frames.strips().unwrap().geometry(), Geometry::EXPANDED);
        let (flow, with_model) = stitch(&frames);
        // The network of the test gives flows of some cells from the grey level: a different seam.
        assert_ne!(dis, with_model);
        // The flows are private: their debug text has each value.
        let text = |f: &FrameFlow| format!("{f:?}");
        assert_ne!(text(&dis_flow), text(&flow));
        assert!(!text(&flow).contains("NaN") && !text(&flow).contains("inf"));
        // The same frame gives the same flow.
        assert_eq!(text(&flow), text(&stitch(&frames).0));
    }

    #[test]
    fn the_strips_of_a_video_use_the_lens_positions_without_the_factor_of_a_photo() {
        let (frames, _) = textured_frame();
        let size = frames.lens_size;
        let at = |strips: &Strips| {
            // The brightness of a render pixel is the lens row: it shows the position of the sample.
            let row = |_: usize, y: usize| (y * 255 / size) as u8;
            format!("{:?}", strips.render(row))
        };
        let new = |scale| Strips::with_scale(&frames.model, size as f64, scale, Geometry::DIS);
        let video = at(frames.strips().unwrap());
        assert_eq!(video, at(&new(1.0).unwrap()));
        let photo = Strips::new(&frames.model, size as f64, Geometry::DIS).unwrap();
        assert_ne!(video, at(&photo));
    }

    #[test]
    fn with_the_strips_of_a_photo_a_frame_is_the_same_as_the_photo_stitch_also_at_the_seam() {
        let (mut frames, src) = textured_frame();
        let (size, w) = (frames.lens_size, 2 * frames.lens_size);
        let photo: Vec<u8> = (0..w * size)
            .map(|k| src[(k % w / size * size + k / w) * size + k % size])
            .collect();
        let source = crate::Image {
            width: w,
            height: size,
            channels: 1,
            data: &photo,
        };
        let rotation = rotate_matrix(12.0, -25.0, 40.0);
        let mut model = frames.model.clone();
        model.level = rotation;
        for lens in &mut model.lenses {
            lens.rotation = crate::math::mul(&lens.rotation, &rotation);
        }
        let want = crate::stitch_photo(&source, &model).unwrap();
        let strips = Strips::new(&frames.model, size as f64, Geometry::DIS);
        frames.strips = OnceLock::from(strips);
        let flow = frames.frame_flow(&src).unwrap().unwrap();
        // The 99.9th percentile of the differences from the photo.
        let difference = |flow| {
            let mut out = vec![0u8; frames.output_frame_bytes()];
            frames
                .stitch_yuv420_flow(&FrameRotation::fixed(rotation), flow, &src, &mut out)
                .unwrap();
            let mut diffs: Vec<u8> = out.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).collect();
            diffs.sort_unstable();
            diffs[diffs.len() * 999 / 1000]
        };
        let (with_flow, without) = (difference(Some(&flow)), difference(None));
        assert!(with_flow <= 1, "{with_flow} levels");
        assert!(without > 50, "the flow does nothing: {without} levels");
    }

    #[cfg(feature = "seam-model")]
    #[test]
    fn a_stitcher_with_the_seam_mix_mixes_the_dis_flow_and_the_network_flow() {
        use crate::seam_model::tests::fixture_model;
        let (frames, src) = textured_frame();
        let frames = frames.with_seam_model(fixture_model()).unwrap();
        let net_only = frames.frame_flow(&src).unwrap().unwrap();
        let frames = frames.with_seam_mix().unwrap();
        let mixed = frames.frame_flow(&src).unwrap().unwrap();
        let size = frames.lens_size;
        let luma = [&src[..size * size], &src[size * size..2 * size * size]];
        let strips = frames.strips().unwrap();
        let render = strips.render(|x: usize, y: usize| luma[x / size][y * size + x % size]);
        let want = Flows::mix(
            &strips.flows(&render),
            &strips
                .model_flows(&fixture_model(), &frames.model, &render)
                .unwrap(),
        );
        let text = |f: &Flows| format!("{f:?}");
        assert_eq!(text(&mixed.0), text(&want));
        assert_ne!(text(&mixed.0), text(&net_only.0));
    }

    #[cfg(feature = "seam-model")]
    #[test]
    fn the_seam_mix_needs_a_seam_model() {
        let (frames, _) = textured_frame();
        let error = frames.with_seam_mix().err().unwrap();
        assert!(
            error
                .to_string()
                .contains("the seam mix needs a seam model"),
            "{error}"
        );
    }

    #[cfg(feature = "seam-model")]
    #[test]
    fn an_error_of_the_seam_model_is_an_error_of_the_frame() {
        let (frames, mut src) = textured_frame();
        let frames = frames
            .with_seam_model(crate::seam_model::tests::nan_model())
            .unwrap();
        // A black frame: the network of the test calculates 0 / 0.
        src.fill(0);
        let error = frames.frame_flow(&src).unwrap_err().to_string();
        assert!(error.contains("a value that is not a number"), "{error}");
    }

    #[cfg(feature = "seam-model")]
    #[test]
    fn a_seam_model_needs_the_studio_blend() {
        let frames = FrameStitcher::new(&x5_like(256.0), 256, 512).unwrap();
        let error = frames
            .with_seam_model(crate::seam_model::tests::fixture_model())
            .err()
            .unwrap();
        assert!(error.to_string().contains("the Studio blend"), "{error}");
    }

    #[cfg(feature = "seam-dump")]
    #[test]
    fn the_dump_gives_what_the_network_gets() {
        use crate::seam_model::{max_flow, process, resize_linear, tests::fixture_model};
        use crate::seam_model::{RAW_H, RAW_W};
        for guard in [false, true] {
            // A stitcher without a seam model also dumps the inputs and the masks of the network.
            let (frames, src) = textured_frame_with(guard);
            let dump = frames.seam_dump(&src, false).unwrap().unwrap();
            let masks = frames.seam_dump_masks().unwrap().network;
            assert_eq!(dump.inputs[0].len(), 64 * 544);
            assert_eq!(masks[1].len(), 64 * 544);
            assert!(dump.flows.is_none() && dump.flow_seconds.is_none());
            // The network of the test on the dumped data, then the rules of the library: the flow of the frame.
            // That network uses each strip and each mask.
            let net = fixture_model();
            let m = [&masks[0][..], &masks[1][..]];
            let [mut a, mut b] = net.run([&dump.inputs[0], &dump.inputs[1]], m).unwrap();
            process(&mut a, &mut b, m, &max_flow(m));
            let expected = [a.0, a.1, b.0, b.1].map(|f| resize_linear(&f, RAW_W, RAW_H, 60, 1080));
            let frames = frames.with_seam_model(net).unwrap();
            let with_net = frames.seam_dump(&src, true).unwrap().unwrap();
            assert_eq!(with_net.flows.unwrap(), expected, "guard {guard}");
            assert!(with_net.flow_seconds.is_some());
            assert_eq!(with_net.inputs, dump.inputs);
            assert_eq!(frames.seam_dump_masks().unwrap().network, masks);
        }
    }

    #[cfg(feature = "seam-dump")]
    #[test]
    fn the_dumped_flows_are_the_flows_of_the_frame() {
        let (frames, src) = textured_frame();
        let planes = |frames: &FrameStitcher| {
            let dump = frames.seam_dump(&src, true).unwrap().unwrap();
            let flow = frames.frame_flow(&src).unwrap().unwrap();
            let flows = dump.flows.unwrap();
            // One frame: no mean of 5 frames, and the order is L2R u, L2R v, R2L u, R2L v.
            assert_eq!(flows.each_ref().map(|f| &f[..]), flow.0.planes());
            assert!(flows.iter().all(|f| f.len() == 60 * 1080));
            flows
        };
        let dis = planes(&frames);
        let frames = frames
            .with_seam_model(crate::seam_model::tests::fixture_model())
            .unwrap();
        let net = planes(&frames);
        assert_ne!(dis, net);
        // The network of the test: the v of flow_f is 0.5 x mask 1 and the v of flow_b is 0.25 x mask 0 (cells).
        let max = |f: &[f32]| f.iter().fold(0f32, |m, v| m.max(*v));
        let cell = 1080.0 / 136.0;
        assert!((max(&net[1]) - 0.5 * cell).abs() < 1e-3, "{}", max(&net[1]));
        assert!(
            (max(&net[3]) - 0.25 * cell).abs() < 1e-3,
            "{}",
            max(&net[3])
        );
    }

    #[cfg(feature = "seam-dump")]
    #[test]
    fn the_dumped_belts_are_the_source_of_the_inputs() {
        use crate::seam_model::resize_area;
        let (frames, src) = textured_frame();
        let dump = frames.seam_dump(&src, false).unwrap().unwrap();
        for l in 0..2 {
            assert_eq!(dump.belts[l].len(), 180 * 3240);
            assert_eq!(
                resize_area(&dump.belts[l], 180, 3240, 64, 544),
                dump.inputs[l]
            );
        }
        // The two lenses see different parts of the texture.
        assert_ne!(dump.belts[0], dump.belts[1]);
    }

    #[cfg(feature = "seam-dump")]
    #[test]
    fn the_dumped_masks_have_the_column_margin_only_with_the_lens_guard() {
        use crate::seam_model::resize_linear_u8;
        let masks = |guard| {
            let SeamDumpMasks { network: ai, belt } =
                textured_frame_with(guard).0.seam_dump_masks().unwrap();
            for l in 0..2 {
                assert_eq!(belt[l].len(), 60 * 1080);
                assert!(belt[l].iter().all(|&v| v == 0 || v == 255));
                assert_eq!(ai[l], resize_linear_u8(&belt[l], 60, 1080, 64, 544));
            }
            (ai, belt)
        };
        let (ai, belt) = masks(true);
        let (ai_open, belt_open) = masks(false);
        // At the horizon (belt row 540, network row 272), the guard removes the 16 belt columns of each lens on
        // the side of the other lens: belt columns 44 to 59 of lens 0 and 0 to 15 of lens 1.
        assert_eq!(
            (belt[0][540 * 60 + 48], belt_open[0][540 * 60 + 48]),
            (0, 255)
        );
        assert_eq!(
            (belt[1][540 * 60 + 11], belt_open[1][540 * 60 + 11]),
            (0, 255)
        );
        assert_eq!((ai[0][272 * 64 + 52], ai_open[0][272 * 64 + 52]), (0, 255));
        assert_eq!((ai[1][272 * 64 + 11], ai_open[1][272 * 64 + 11]), (0, 255));
    }

    #[cfg(feature = "seam-dump")]
    #[test]
    fn a_model_without_the_studio_blend_has_no_dump() {
        let frames = FrameStitcher::new(&x5_like(256.0), 256, 512).unwrap();
        let src = vec![128u8; frames.input_frame_bytes()];
        assert!(frames.seam_dump(&src, true).unwrap().is_none());
        assert!(frames.seam_dump_masks().is_none());
        // A frame of a wrong size is an error, as for the flow.
        let (frames, src) = textured_frame();
        assert!(frames.seam_dump(&src[1..], false).is_err());
    }

    #[test]
    fn a_pixel_comes_only_from_the_lenses_that_see_it() {
        // Lens 0 is black, lens 1 is 200. The seam weight of lens 0 is 0.7.
        let (black, grey) = (vec![0u8; 16], vec![200u8; 16]);
        let lenses = [&black[..], &grey[..]];
        let point = |fov0: f32, fov1: f32| -> Point { [1.0, 1.0, 1.0, 1.0, 0.7, fov0, fov1] };
        assert_eq!(
            blend::<EightBits>(&point(1.0, 1.0), lenses, 4).round(),
            60.0
        );
        // Outside the field of view of a lens (negative margin), the other lens gives the full pixel.
        assert_eq!(
            blend::<EightBits>(&point(-1.0, 1.0), lenses, 4).round(),
            200.0
        );
        assert_eq!(
            blend::<EightBits>(&point(1.0, -1.0), lenses, 4).round(),
            0.0
        );
    }

    #[test]
    fn a_small_copy_needs_fewer_grid_points_than_the_full_video() {
        let points = |size: usize| {
            let frames = FrameStitcher::new(&x5_like(size as f64), size, 2 * size).unwrap();
            frames.grid_cols.len() * frames.grid_rows.len()
        };
        assert!(points(832) < points(3840));
    }

    #[test]
    fn the_grid_agrees_with_the_lens_model_between_its_points() {
        // The X5 8K lens stream and its small copy.
        for size in [3840, 832] {
            grid_near_the_lens_model(size);
        }
    }

    /// The grid is exact at its points and linear between. The frame rotation is tilted.
    fn grid_near_the_lens_model(size: usize) {
        let model = x5_like(size as f64);
        let frames = FrameStitcher::new(&model, size, 2 * size).unwrap();
        let r = rotate_matrix(12.0, -25.0, 40.0);
        let grid = frames.grid(&FrameRotation::fixed(r), None);
        let (gw, w, h) = (frames.grid_cols.len(), 2 * size, size);
        let (mut worst, mut worst_alpha, mut count) = (0f64, 0f64, 0);
        // Every 13th pixel: all positions between the grid points.
        for y in (0..h).step_by(13) {
            for x in (0..w).step_by(13) {
                let step = frames.step;
                let (j, i) = (y / step, x / step);
                let (fy, fx) = (
                    (y % step) as f32 / step as f32,
                    (x % step) as f32 / step as f32,
                );
                let at = |i: usize, j: usize| &grid[j * gw + i];
                let got: Point = std::array::from_fn(|k| {
                    let top = at(i, j)[k] + (at(i + 1, j)[k] - at(i, j)[k]) * fx;
                    let bottom = at(i, j + 1)[k] + (at(i + 1, j + 1)[k] - at(i, j + 1)[k]) * fx;
                    top + (bottom - top) * fy
                });
                let p = direction(row_angle(y, h), column_angle(x, w));
                let d: [f64; 3] =
                    std::array::from_fn(|k| r[k][0] * p[0] + r[k][1] * p[1] + r[k][2] * p[2]);
                let exact = model.ray(&d);
                for l in 0..2 {
                    // Only where the lens sees the ray.
                    if exact.phi[l] < model.half_fov {
                        let du = (got[2 * l] as f64 - exact.u[l])
                            .hypot(got[2 * l + 1] as f64 - exact.v[l]);
                        worst = worst.max(du);
                        count += 1;
                    }
                }
                worst_alpha = worst_alpha.max((got[4] as f64 - exact.alpha).abs());
            }
        }
        assert!(count > w * h / 300);
        // The cube-map table of version 0.0.1 had 0.086 pixel.
        assert!(worst < 0.03, "largest position error {worst:.4} px");
        // The seam weight has corners (the ends of the blend). Between two grid points, the line cuts a corner by
        // up to 0.018. At the seam, the two lenses show almost the same value, thus this has no visible effect.
        assert!(
            worst_alpha < 0.02,
            "largest seam weight error {worst_alpha:.4}"
        );
    }

    #[test]
    fn a_live_view_uses_the_lens_positions_and_the_weights_of_the_stitch() {
        let size = 960;
        let frames = FrameStitcher::new(&x5_like(size as f64), size, 2 * size).unwrap();
        let centre = rotate_matrix(12.0, -25.0, 40.0);
        let next = rotate_matrix(13.0, -25.0, 40.0);
        let rolling = FrameRotation {
            centre,
            rows: [vec![centre, next], vec![next, centre]],
        };
        // The view directions of the grid points, from their position in the stitched picture. The length has no effect.
        let gw = frames.grid_cols.len();
        let directions: Vec<[f32; 3]> = (0..gw * frames.grid_rows.len())
            .map(|k| {
                let ((sp, cp), (st, ct)) = (frames.grid_rows[k / gw], frames.grid_cols[k % gw]);
                [-sp * st, cp, -sp * ct].map(|v| 2.5 * v as f32)
            })
            .collect();
        let points = frames.view_points(&rolling, &directions);
        let (mut mixed, mut one) = (0, 0);
        for (got, want) in points.iter().zip(frames.grid(&rolling, None)) {
            let weight = blend_weight(want[5] >= 0.0, want[6] >= 0.0, want[4]);
            assert!((got[4] - weight).abs() < 1e-3, "{got:?} {want:?}");
            // Far outside its field of view, a position has no meaning: the weight of that lens is 0.
            for l in 0..2 {
                if want[5 + l] >= 0.0 {
                    for i in 2 * l..2 * l + 2 {
                        let pixel = got[i] * size as f32 - 0.5;
                        assert!((pixel - want[i]).abs() < 0.01, "{got:?} {want:?}");
                    }
                }
            }
            if weight > 0.0 && weight < 1.0 {
                mixed += 1
            } else {
                one += 1
            }
        }
        assert!(mixed > 1000 && one > 1000, "{mixed} {one}");
        // The centre of the stitched picture is straight ahead, a quarter to its right is x.
        let ahead = frames.view_points(&rolling, &[[0.0, 0.0, 1.0], [1.0, 0.0, 0.0]]);
        let near = |column: usize| points[frames.grid_rows.len() / 2 * gw + column];
        for (point, column) in ahead.iter().zip([gw / 2, gw * 3 / 4]) {
            let l = if point[4] > 0.5 { 0 } else { 2 };
            assert!((point[l] - near(column)[l]).abs() < 0.01);
            assert!((point[l + 1] - near(column)[l + 1]).abs() < 0.01);
        }
    }

    #[test]
    fn with_a_rolling_shutter_each_lens_uses_the_rotation_of_its_row() {
        let size = 960;
        let model = x5_like(size as f64);
        let frames = FrameStitcher::new(&model, size, 2 * size).unwrap();
        let centre = rotate_matrix(12.0, -25.0, 40.0);
        // The same rotation for each row: the same grid as without a rolling shutter.
        let same = FrameRotation {
            centre,
            rows: [vec![centre; 3], vec![centre; 3]],
        };
        assert_eq!(
            frames.grid(&same, None),
            frames.grid(&FrameRotation::fixed(centre), None)
        );
        // The top row 2 degrees before, the bottom row 2 degrees after (lens 1: the other direction).
        let (top, bottom) = (
            rotate_matrix(10.0, -25.0, 40.0),
            rotate_matrix(14.0, -25.0, 40.0),
        );
        let rolling = FrameRotation {
            centre,
            rows: [vec![top, centre, bottom], vec![bottom, centre, top]],
        };
        let grid = frames.grid(&rolling, None);
        let (gw, mut checked) = (frames.grid_cols.len(), 0);
        for (k, got) in grid.iter().enumerate().step_by(7) {
            let ((sp, cp), (st, ct)) = (frames.grid_rows[k / gw], frames.grid_cols[k % gw]);
            let p = [-sp * st, cp, sp * ct];
            let at_centre = model.ray(&apply(&centre, &p));
            for l in 0..2 {
                // The row of the centre rotation gives the time; top = first rotation, bottom = last.
                let f = (at_centre.v[l] / size as f64).clamp(0.0, 1.0);
                let rows = &rolling.rows[l];
                let (a, b) = if f < 0.5 {
                    (rows[0], rows[1])
                } else {
                    (rows[1], rows[2])
                };
                let w = if f < 0.5 { 2.0 * f } else { 2.0 * f - 1.0 };
                let r: Mat3 = std::array::from_fn(|i| {
                    std::array::from_fn(|j| a[i][j] * (1.0 - w) + b[i][j] * w)
                });
                let want = model.ray(&apply(&r, &p));
                assert!(
                    (got[2 * l] as f64 - want.u[l]).abs() < 1e-3,
                    "u of lens {l}"
                );
                assert!(
                    (got[2 * l + 1] as f64 - want.v[l]).abs() < 1e-3,
                    "v of lens {l}"
                );
                checked += 1;
            }
            // The seam weight comes from the rotation at the frame time.
            assert!((got[4] as f64 - at_centre.alpha).abs() < 1e-6);
        }
        assert!(checked > 1000);
        // A grid point at a top row of lens 0 moves with the top rotation: away from the fixed grid.
        let fixed = frames.grid(&FrameRotation::fixed(centre), None);
        assert!(grid
            .iter()
            .zip(&fixed)
            .any(|(a, b)| (a[0] - b[0]).abs() > 1.0));
    }

    /// A frame with a flat colour in each lens: Y, Cb and Cr of lens 0, then of lens 1.
    fn flat_frame(size: usize, ycc: [[u8; 3]; 2]) -> Vec<u8> {
        let mut frame = Vec::new();
        for c in 0..3 {
            let side = if c == 0 { size } else { size / 2 };
            for lens in ycc {
                frame.extend(std::iter::repeat_n(lens[c], side * side));
            }
        }
        frame
    }

    #[test]
    fn the_fusion_changes_the_colour_of_a_lens_before_the_blend() {
        let (size, width) = (64, 128);
        let frames = FrameStitcher::new(&x5_like(size as f64), size, width).unwrap();
        let (c0, c1) = ([120u8, 110, 150], [90u8, 140, 100]);
        let frame = flat_frame(size, [c0, c1]);
        let mut plain = vec![0u8; frames.output_frame_bytes()];
        let rotation = FrameRotation::fixed(crate::math::IDENTITY);
        frames
            .stitch_yuv420_full(&rotation, None, None, &frame, &mut plain)
            .unwrap();
        // Lens 0 gets a gain of 1.1 (red), 1.0 (green) and 0.9 (blue). Lens 1 does not change.
        let mut maps = FusionMaps::identity();
        maps.gain[0].iter_mut().for_each(|g| *g = [1.1, 1.0, 0.9]);
        let mut fused = vec![0u8; frames.output_frame_bytes()];
        frames
            .stitch_yuv420_full(
                &rotation,
                None,
                Some(&FrameFusion(maps)),
                &frame,
                &mut fused,
            )
            .unwrap();
        // The expected colour of lens 0 after the gain, with the same maths as the Studio shader.
        let rgb = rgb_from_ycc::<EightBits>(f32::from(c0[0]), f32::from(c0[1]), f32::from(c0[2]));
        let gain = [1.1, 1.0, 0.9];
        let changed: [f32; 3] = std::array::from_fn(|k| {
            ((rgb[k].clamp(0.0, 255.0) + 255.0) * gain[k] - 255.0).clamp(0.0, 255.0)
        });
        let want = ycc_from_rgb::<EightBits>(&changed).map(|v| v.round() as u8);
        assert_ne!(want[0], c0[0], "the test needs a visible change");
        let (mut only0, mut only1, mut mixed) = (0, 0, 0);
        for (&p, &f) in plain.iter().zip(&fused).take(width * width / 2) {
            if p == c0[0] {
                only0 += 1;
                assert!(
                    f.abs_diff(want[0]) <= 1,
                    "a pixel of lens 0 has the new luma"
                );
            } else if p == c1[0] {
                only1 += 1;
                // A pixel next to the seam has a very small share of lens 0.
                assert!(f.abs_diff(c1[0]) <= 1, "a pixel of lens 1 does not change");
            } else {
                mixed += 1;
                assert!(
                    f >= want[0].min(c1[0]) && f <= want[0].max(c1[0]),
                    "a blend stays between"
                );
            }
        }
        assert!(
            only0 > 1000 && only1 > 1000 && mixed > 0,
            "{only0} {only1} {mixed}"
        );
        // The chroma of the pixels that come only from lens 0 (two luma rows for each chroma row).
        let (cb_at, cr_at) = (width * width / 2, width * width / 2 + width * width / 8);
        let mut chroma_checked = 0;
        for cy in 0..width / 4 {
            for cx in 0..width / 2 {
                let (x, i) = (2 * cx, cy * width / 2 + cx);
                let rows = [2 * cy, 2 * cy + 1].map(|y| plain[y * width + x]);
                if rows == [c0[0]; 2] && plain[cb_at + i] == c0[1] && plain[cr_at + i] == c0[2] {
                    chroma_checked += 1;
                    assert!(fused[cb_at + i].abs_diff(want[1]) <= 1, "Cb of lens 0");
                    assert!(fused[cr_at + i].abs_diff(want[2]) <= 1, "Cr of lens 0");
                }
            }
        }
        assert!(chroma_checked > 100, "{chroma_checked}");
    }

    #[test]
    fn the_gains_of_a_grid_point_are_those_of_its_direction() {
        // A step of 1: grid point (j, i) is at the centre of output pixel (i, j), as `output_direction`.
        let (size, width) = (64, 128);
        let frames = FrameStitcher::new(&x5_like(size as f64), size, width).unwrap();
        let rotation = FrameRotation::fixed(rotate_matrix(12.0, -25.0, 40.0));
        let mut maps = FusionMaps::identity();
        for (l, gain) in maps.gain.iter_mut().enumerate() {
            for (n, g) in gain.iter_mut().enumerate() {
                *g = [
                    1.0 + (n % 97) as f32 * 0.002,
                    1.0 + (n % 53 + l) as f32 * 0.003,
                    1.0,
                ];
            }
        }
        let fusion = FrameFusion(maps);
        let gw = frames.grid_cols.len();
        for (x, y) in [(3, 5), (40, 20), (64, 32), (100, 60), (127, 63)] {
            let d = apply(
                &rotation.centre,
                &crate::lens::output_direction(x, y, width, width / 2),
            );
            let got = frames.grid_gains(&rotation, &fusion, y * gw + x);
            let [a, b] = fusion.0.gains_at(&d);
            let want = [a[0], a[1], a[2], b[0], b[1], b[2]];
            for k in 0..6 {
                assert!((got[k] - want[k]).abs() < 1e-5, "({x}, {y}) gain {k}");
            }
        }
        // The maps are not flat, thus a wrong direction would give other gains.
        let flat = frames.grid_gains(&rotation, &fusion, 0)
            == frames.grid_gains(&rotation, &fusion, gw * 30 + 70);
        assert!(!flat);
    }

    #[test]
    fn at_a_width_of_1920_the_fusion_takes_each_pixel_from_the_place_of_the_blend() {
        // At this width, there is a grid point for each second pixel: the pixels between them are interpolated.
        let (size, width) = (960, 1920);
        let frames = FrameStitcher::new(&x5_like(size as f64), size, width).unwrap();
        assert_eq!(frames.step, 2);
        // A smooth pattern in the luma of the two lenses: a pixel from a wrong place has a different value.
        let mut frame = flat_frame(size, [[0, 128, 128]; 2]);
        for (n, luma) in frame[..2 * size * size].iter_mut().enumerate() {
            let (x, y) = ((n % size) as f32, (n / size % size) as f32);
            *luma = (128.0 + 90.0 * (x * 0.15).sin() * (y * 0.11).cos()) as u8;
        }
        let rotation = FrameRotation::fixed(crate::math::IDENTITY);
        let stitch = |fusion: Option<&FrameFusion>| {
            let mut out = vec![0u8; frames.output_frame_bytes()];
            frames
                .stitch_yuv420_full(&rotation, None, fusion, &frame, &mut out)
                .unwrap();
            out.truncate(width * width / 2);
            out
        };
        // The same gain for all the pixels of the two lenses: the fusion makes each pixel of the frame.
        let mut maps = FusionMaps::identity();
        for gain in &mut maps.gain {
            gain.iter_mut().for_each(|g| *g = [1.02; 3]);
        }
        let (plain, fused) = (stitch(None), stitch(Some(&FrameFusion(maps))));
        // A grey pixel c becomes (c + 255) * 1.02 - 255.
        let difference = |(&plain, &fused): (&u8, &u8)| {
            ((f32::from(plain) + 255.0) * 1.02 - 255.0 - f32::from(fused)).abs()
        };
        let worst = plain.iter().zip(&fused).map(difference).fold(0.0, f32::max);
        assert!(worst <= 2.0, "{worst}");
    }

    #[test]
    fn a_fusion_of_gain_one_does_not_change_the_frame() {
        let (size, width) = (64, 128);
        let frames = FrameStitcher::new(&x5_like(size as f64), size, width).unwrap();
        let frame = flat_frame(size, [[120, 110, 150], [90, 140, 100]]);
        let rotation = FrameRotation::fixed(rotate_matrix(5.0, -10.0, 20.0));
        let (mut plain, mut fused) = (
            vec![0u8; frames.output_frame_bytes()],
            vec![0u8; frames.output_frame_bytes()],
        );
        frames
            .stitch_yuv420_full(&rotation, None, None, &frame, &mut plain)
            .unwrap();
        let fusion = FrameFusion(FusionMaps::identity());
        frames
            .stitch_yuv420_full(&rotation, None, Some(&fusion), &frame, &mut fused)
            .unwrap();
        assert_eq!(plain, fused);
    }
}
