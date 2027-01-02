//! This module contains the dual-fisheye lens model and the equirectangular projection, one row at a time.
//!
//! The calibration comes from the file. As Insta360 (`RenderModelType::GetOffsetInUsed`), the model uses the v6
//! calibration if the file has it: a unified (MEI) projection with 13 distortion terms for each lens. Without v6, it
//! uses the v3 calibration: the same projection with 5 distortion terms.
//! Without v6 and v3, it uses the first calibration: the radius, center and rotation of each lens, and a fourth-degree
//! polynomial for each lens type that changes the angle to a radius.
//! At the seam, a linear ramp of 6 degrees blends the two lenses. The ramp is wider near the nadir.
//! We compared all constants with exports from Insta360 Studio.

use crate::blend::{template_weight_camera, Blend, Design};
use crate::error::{unsupported, Result};
use crate::math::*;
use crate::metadata::OffsetState;
use crate::trailer::{DiveCase, Trailer};

/// The constants of a camera with its lens guard or dive case.
#[derive(Debug)]
pub(crate) struct Camera {
    /// The angle (degrees) -> radius (mm) polynomial of the lens type. Only the first calibration and the change to a
    /// lens-guard design use it.
    curve: &'static [f64],
    /// The half field of view (degrees) of the first calibration. Without a guard, the value agrees with the
    /// 200 degree field of view of the lens type. For the premium guard of the X5, we measured the value from Studio
    /// exports (97.43, 97.56, 97.45).
    half_fov: f64,
    design: Design,
    /// What is in front of the lenses.
    front: Option<Front>,
}

/// A lens guard or a dive case in front of the lenses.
#[derive(Debug, Clone, Copy)]
enum Front {
    /// Insta360 gives the design of the lens behind a guard.
    Guard(GuardLens),
    /// Insta360 gives the angle -> radius (mm) polynomial of the lens in the dive case.
    DiveCase(&'static [f64]),
}

const X5_CURVE: &[f64] = &[0.0, 0.03159, -8.415e-5, 2.201e-6, -1.284e-8];
/// Also the X3.
const X4_CURVE: &[f64] = &[0.0, 0.02249, -5.79e-5, 1.932e-6, -1.295e-8];
const ONE_X2_CURVE: &[f64] = &[0.0, 0.02413266, -7.451592e-5, 2.0839511e-6, -1.4573211e-8];
const ONE_X_CURVE: &[f64] = &[0.0, 0.024134, -7.4557e-5, 2.0846e-6, -1.4576e-8];
const X4_AIR_CURVE: &[f64] = &[
    0.0,
    0.023200178479423714,
    -2.6527512394617657e-5,
    1.2910990660481257e-6,
    -1.0421589669384779e-8,
];
const X6_CURVE: &[f64] = &[
    0.0,
    0.0446046592,
    -2.21051865e-5,
    2.45643803e-6,
    -2.58126467e-8,
    1.61274114e-10,
    -1.04220336e-12,
];

/// The Invisible Dive Case of the X4 above water (lens type 87 of Insta360 Studio).
const X4_DIVE_CASE_ABOVE_WATER: &[f64] = &[0.0, 0.01859, 0.0002531, -4.285e-6, 1.96e-8];
/// The Invisible Dive Case of the X4 under water (lens type 86).
const X4_DIVE_CASE_UNDERWATER: &[f64] = &[0.0, 0.02056, 0.000135, -2.033e-6, 8.676e-9];

/// The cameras, the lens guards and the dive cases that we compared with Studio. The library refuses all others.
fn camera(trailer: &Trailer) -> Result<Camera> {
    use OffsetState::{Common, DivingWater23, ProtectA, ProtectS};
    let lens_type = trailer.lens_type();
    let (curve, design) = match (lens_type, trailer.camera.as_deref()) {
        (113, _) => (X5_CURVE, Design::X5),
        // The two cameras have the same lens type.
        (71, Some("Insta360 X4")) => (X4_CURVE, Design::X4),
        (71, Some("Insta360 X3")) => (X4_CURVE, Design::X3),
        (41, _) => (ONE_X2_CURVE, Design::OneX2),
        (19, _) => (ONE_X_CURVE, Design::OneX),
        (131, _) => (X4_AIR_CURVE, Design::X4),
        (193, _) => (X6_CURVE, Design::X6),
        (_, name) => {
            let name = name.map(|name| format!(" of the {name}"));
            return unsupported(format!(
                "unsupported lens type {lens_type}{} (only the Insta360 X6, X5, X4, X4 Air, X3, ONE X2 and ONE X are supported)",
                name.unwrap_or_default()
            ));
        }
    };
    // Only the X4 has different designs for the standard and the premium guard. For the first calibration of the X5,
    // we measured only the premium guard.
    let front = match (lens_type, trailer.offset_state) {
        (_, Common) => None,
        (113, ProtectS) => Some(Front::Guard(X5_GUARD)),
        (113, ProtectA) if trailer.mei_calibration.is_some() => Some(Front::Guard(X5_GUARD)),
        (71, ProtectA) if design == Design::X4 => Some(Front::Guard(X4_STANDARD_GUARD)),
        (71, ProtectS) if design == Design::X4 => Some(Front::Guard(X4_PREMIUM_GUARD)),
        (131, ProtectA | ProtectS) => Some(Front::Guard(X4_AIR_GUARD)),
        (193, ProtectA | ProtectS) => Some(Front::Guard(X6_GUARD)),
        (71, DivingWater23) if design == Design::X4 => {
            Some(Front::DiveCase(match trailer.dive_case {
                DiveCase::AboveWater => X4_DIVE_CASE_ABOVE_WATER,
                DiveCase::Underwater => X4_DIVE_CASE_UNDERWATER,
            }))
        }
        (_, state) => {
            return unsupported(format!(
                "unsupported lens guard or accessory (offset state {}, {state:?})",
                u64::from(state)
            ))
        }
    };
    // All the files that we have from these cameras have it: we did not compare their first calibration with Studio.
    if trailer.mei_calibration.is_none() && matches!(design, Design::X4 | Design::X6) {
        return unsupported(
            "no v6 lens calibration (necessary for the Insta360 X4, X4 Air and X6)",
        );
    }
    Ok(Camera {
        curve,
        half_fov: if front.is_some() { 97.5 } else { 100.0 },
        // Studio converts only the v6 calibration to the lens-guard design (lens type 115).
        design: if front.is_some() && trailer.mei_calibration.is_some() {
            design.with_guard()
        } else {
            design
        },
        front,
    })
}

/// Insta360 (`FlowstateRender2`) samples a lens up to this angle from its axis with the v6 calibration.
const MEI_MAX_ANGLE_DEG: f64 = 120.0;
/// The design that Insta360 uses for a lens behind a lens guard (`Lens::getV6distort`).
#[derive(Debug, Clone, Copy)]
struct GuardLens {
    /// `None`: xi of the lens does not change.
    xi: Option<f64>,
    /// The terms d0..d4.
    radial: [f64; 5],
    /// The focal length (mm).
    focal_mm: f64,
}
/// Lens type 115.
const X5_GUARD: GuardLens = GuardLens {
    xi: Some(2.0),
    radial: [0.2701227043, 1.213889541, 1.572668844, -10.02050387, 0.0],
    focal_mm: 5.327691706,
};
/// Lens type 107. For the two guards of the X4, Insta360 divides the focal length by 1.002.
const X4_STANDARD_GUARD: GuardLens = GuardLens {
    xi: None,
    radial: [
        0.7473497562653975,
        -2.695390171029795,
        13.804811192979784,
        -27.48301543810945,
        0.0,
    ],
    focal_mm: 3.722975 / 1.002,
};
/// Lens type 106.
const X4_PREMIUM_GUARD: GuardLens = GuardLens {
    xi: None,
    radial: [
        0.7377793719939669,
        -2.7700429891419356,
        14.11492830084103,
        -28.163174893027904,
        0.0,
    ],
    focal_mm: 3.74310154 / 1.002,
};
/// Lens type 140.
const X4_AIR_GUARD: GuardLens = GuardLens {
    xi: Some(2.314935),
    radial: [
        1.1213350827564104,
        -4.049363617500001,
        17.340993832564102,
        -35.07600902878205,
        0.0,
    ],
    focal_mm: 4.421110029437531,
};
/// Lens type 197.
const X6_GUARD: GuardLens = GuardLens {
    xi: Some(2.455428),
    radial: [
        1.2522707627500003,
        4.338202020899998,
        -85.27257251719995,
        578.8499748226499,
        -1330.5107531735002,
    ],
    focal_mm: 8.994672,
};

/// Changes the size of the calibration frame of a lens and the lens centre in it to those of the image, which shows a
/// part of the frame (`convertOffset` with the crop). Gives the scale of the lens. The image starts at
/// (source - image) / 2 + offset: the band of a Bullet Time stream is the lower half of the lens (we fitted the lens
/// circle in the streams). A band comes padded to a square that ends with the band, see `band_offset`.
fn crop(trailer: &Trailer, width: &mut f64, height: &mut f64, cx: &mut f64, cy: &mut f64) -> f64 {
    let Some([a, b, w, h, x, y]) = trailer.window_crop else {
        return 1.0;
    };
    if *width * b != *height * a {
        return 1.0;
    }
    let k = a / *width;
    let (h, y) = if h < w {
        (w, y - (w - h) / 2.0)
    } else {
        (h, y)
    };
    *cx = k * (*cx + 0.5) - 0.5 - ((a - w) / 2.0 + x);
    *cy = k * (*cy + 0.5) - 0.5 - ((b - h) / 2.0 + y);
    (*width, *height) = (w, h);
    k
}

/// The value of a polynomial at `t`.
fn polynomial(c: &[f64], t: f64) -> f64 {
    c.iter().rev().fold(0.0, |sum, c| sum * t + c)
}

#[derive(Debug, Clone, Copy)]
pub struct Lens {
    pub rotation: Mat3,
    pub cx: f64,
    pub cy: f64,
    /// The radius at `half_fov` for the polynomial. Not used with `mei`.
    pub radius: f64,
    /// The v6 projection. `None`: the polynomial of the lens type.
    pub mei: Option<Mei>,
}

/// The v6 projection of one lens, scaled to the lens crop. For a lens ray P (the axis is +z):
/// x = X / (Z + xi |P|), y = Y / (Z + xi |P|), and u = cx + fx xd, v = cy + fy yd, with (xd, yd) from
/// `Mei::distort`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mei {
    pub xi: f64,
    pub fx: f64,
    pub fy: f64,
    pub distortion: [f64; 13],
    /// The lens width of the calibration (pixels). Studio measures the belt field of view in it.
    pub calibration_size: f64,
}

impl Mei {
    /// Gives (xd, yd) for the projected point (x, y), as Insta360: radial terms d0..d4, tangential terms
    /// A = d5 + d7 r^2 and B = d6 + d8 r^2, and thin-prism terms d9..d12.
    pub(crate) fn distort(&self, x: f64, y: f64) -> (f64, f64) {
        let d = &self.distortion;
        let r2 = x * x + y * y;
        let radial = 1.0 + r2 * (d[0] + r2 * (d[1] + r2 * (d[2] + r2 * (d[3] + r2 * d[4]))));
        let (a, b) = (d[5] + d[7] * r2, d[6] + d[8] * r2);
        (
            x * radial + a * (r2 + 2.0 * x * x) + 2.0 * x * y * b + d[9] * r2 + d[11] * r2 * r2,
            y * radial + b * (r2 + 2.0 * y * y) + 2.0 * x * y * a + d[10] * r2 + d[12] * r2 * r2,
        )
    }

    /// The pixels per mm of this lens: a least-squares fit of its projection to `curve`, the angle (degrees) ->
    /// radius (mm) polynomial of the lens type, from 0 to 100 degrees in steps of 0.1 degree. If `at_90` is true
    /// (Insta360 X6), the value comes from the radius at 90 degrees only.
    fn pixels_per_mm(&self, curve: &[f64], at_90: bool) -> f64 {
        let (f, d) = ((self.fx * self.fy).sqrt(), &self.distortion);
        let radius = |t: f64| {
            let x = t.to_radians().sin() / (t.to_radians().cos() + self.xi);
            let x2 = x * x;
            x * (1.0 + x2 * (d[0] + x2 * (d[1] + x2 * (d[2] + x2 * (d[3] + x2 * d[4])))))
        };
        if at_90 {
            f * radius(90.0) / polynomial(curve, 90.0)
        } else {
            let (mut sum_xy, mut sum_yy, mut t) = (0.0, 0.0, 0.0f64);
            while t < 100.0 {
                let r = polynomial(curve, t);
                sum_xy += f * radius(t) * r;
                sum_yy += r * r;
                t += 0.1;
            }
            sum_xy / sum_yy
        }
    }

    /// Changes the lens to the lens in a dive case: the focal length and the terms d0..d4 come from a least-squares
    /// fit of the projection to `dive_case`, from 0 to 95 degrees (half of the 190 degree field of view of the lens
    /// types of the dive case). xi, the centre, the rotation and the terms d5..d12 do not change. `curve` is the
    /// polynomial of the lens type of the camera, which gives the pixels per mm.
    fn fit_curve(&mut self, dive_case: &[f64], curve: &[f64]) {
        const TERMS: usize = 6;
        let pixels_per_mm = self.pixels_per_mm(curve, false);
        // The normal equations for the radius sum(a[k] x^(2k + 1)): a[0] is the focal length, a[k] / a[0] is d[k - 1].
        let mut rows = [[0.0f64; TERMS + 1]; TERMS];
        for step in 1..=950 {
            let t = f64::from(step) * 0.1;
            let x = t.to_radians().sin() / (t.to_radians().cos() + self.xi);
            let powers: [f64; TERMS] = std::array::from_fn(|k| x.powi(2 * k as i32 + 1));
            let radius = pixels_per_mm * polynomial(dive_case, t);
            for (row, p) in rows.iter_mut().zip(powers) {
                for (value, q) in row.iter_mut().zip(powers) {
                    *value += p * q;
                }
                row[TERMS] += p * radius;
            }
        }
        // Gaussian elimination. The matrix is symmetric and positive definite, thus it needs no pivot search.
        for i in 0..TERMS {
            for j in i + 1..TERMS {
                let factor = rows[j][i] / rows[i][i];
                for k in i..=TERMS {
                    rows[j][k] -= factor * rows[i][k];
                }
            }
        }
        let mut a = [0.0f64; TERMS];
        for i in (0..TERMS).rev() {
            let known: f64 = (i + 1..TERMS).map(|k| rows[i][k] * a[k]).sum();
            a[i] = (rows[i][TERMS] - known) / rows[i][i];
        }
        (self.fx, self.fy) = (a[0], a[0]);
        for (d, a_k) in self.distortion.iter_mut().zip(&a[1..]) {
            *d = a_k / a[0];
        }
    }

    /// Changes the lens to the lens-guard design, as Insta360 (`ins::OffsetConvert::convertOffset`, type 0x35).
    /// The pixels per mm come from a least-squares fit of the projection of this lens to `curve`, the angle (degrees)
    /// -> radius (mm) polynomial of the lens type, from 0 to 100 degrees in steps of 0.1 degree. If `at_90` is true
    /// (Insta360 X6), they come from the radius at 90 degrees only. The centre, the rotation and the terms d5..d12
    /// do not change.
    fn fit_guard(&mut self, guard: &GuardLens, curve: &[f64], at_90: bool) {
        let pixels_per_mm = self.pixels_per_mm(curve, at_90);
        let focal = pixels_per_mm * guard.focal_mm;
        (self.xi, self.fx, self.fy) = (guard.xi.unwrap_or(self.xi), focal, focal);
        self.distortion[..5].copy_from_slice(&guard.radial);
    }

    /// Gives the position of the lens ray `p` relative to the lens centre (pixels).
    fn project(&self, p: &Vec3) -> (f64, f64) {
        let z = p[2] + self.xi * norm(p);
        let (xd, yd) = self.distort(p[0] / z, p[1] / z);
        (self.fx * xd, self.fy * yd)
    }
}

/// The two lenses, scaled to a lens crop of `lens_size` pixels and levelled by `level`.
#[derive(Debug, Clone)]
pub struct LensModel {
    pub lenses: [Lens; 2],
    /// The polynomial of the first calibration. Not used with `mei`.
    pub coefficients: [f64; 5],
    pub half_fov: f64,
    pub level: Mat3,
    /// The seam blend of the Studio export (alpha map and lens masks). `None`: the template ramp only.
    pub blend: Option<std::sync::Arc<Blend>>,
}

impl LensModel {
    /// Refuses the cameras, lens guards and calibrations that `new` cannot stitch, in the same order, but does not
    /// make the blend masks. It gives the constants of the camera, which `new` uses.
    pub(crate) fn check(trailer: &Trailer) -> Result<Camera> {
        let camera = camera(trailer)?;
        let o = &trailer.offset;
        match trailer.mei_calibration {
            Some(_) => Ok(camera),
            None if o[13] > 0.0 && o[1] > 0.0 && o[7] > 0.0 => Ok(camera),
            None => unsupported("invalid lens calibration"),
        }
    }

    /// Makes the model for the calibration of a trailer.
    /// It refuses cameras, lens guards and calibrations that it cannot stitch.
    pub fn new(trailer: &Trailer, lens_size: usize, level: Mat3) -> Result<Self> {
        let design = Self::check(trailer)?.design;
        Ok(Self::without_blend(trailer, lens_size, level)?.with_blend(lens_size as f64, design))
    }

    /// Makes the model as `new` does, but without the seam blend (`blend` is `None`). The lens projection is the
    /// same as in `new`.
    pub(crate) fn without_blend(trailer: &Trailer, lens_size: usize, level: Mat3) -> Result<Self> {
        let Camera {
            curve,
            half_fov,
            front,
            ..
        } = Self::check(trailer)?;
        let coefficients = std::array::from_fn(|k| curve[k]);
        let o = &trailer.offset;
        let lens_size = lens_size as f64;
        let p = mul(&axis_rotation('x', 90.0), &axis_rotation('y', 90.0));
        let rotation = |l: usize| {
            let [rx, ry, rz] = trailer.lens_angles(l);
            let lens = rotate_matrix(rx, ry, rz);
            let lens = if l == 1 {
                mul(&lens, &axis_rotation('z', 180.0))
            } else {
                lens
            };
            mul(&mul(&lens, &p), &level)
        };
        if let Some(v6) = &trailer.mei_calibration {
            let lenses = std::array::from_fn(|l| {
                let c = &v6[l];
                // The calibration frame has the two lenses side by side.
                let (mut width, mut height) = (c[24] / 2.0, c[25]);
                let (mut cx, mut cy) = (if l == 1 { c[3] - width } else { c[3] }, c[4]);
                let mut mei = Mei {
                    xi: c[0],
                    fx: c[1],
                    fy: c[2],
                    distortion: std::array::from_fn(|k| c[11 + k]),
                    calibration_size: width,
                };
                match &front {
                    Some(Front::Guard(guard)) => {
                        mei.fit_guard(guard, curve, trailer.lens_type() == 193)
                    }
                    Some(Front::DiveCase(dive_case)) => mei.fit_curve(dive_case, curve),
                    None => {}
                }
                let k = crop(trailer, &mut width, &mut height, &mut cx, &mut cy);
                (mei.fx, mei.fy) = (mei.fx * k, mei.fy * k);
                mei.calibration_size = width;
                // Insta360 scales a position by (size - 1) / (calibration size - 1).
                let (sx, sy) = (
                    (lens_size - 1.0) / (width - 1.0),
                    (lens_size - 1.0) / (height - 1.0),
                );
                (mei.fx, mei.fy) = (mei.fx * sx, mei.fy * sy);
                Lens {
                    rotation: rotation(l),
                    cx: cx * sx,
                    cy: cy * sy,
                    radius: 0.0,
                    mei: Some(mei),
                }
            });
            return Ok(LensModel {
                lenses,
                coefficients,
                half_fov: MEI_MAX_ANGLE_DEG,
                level,
                blend: None,
            });
        }
        let lenses = std::array::from_fn(|l| {
            let c = &o[1 + 6 * l..];
            // The calibration frame has the two lenses side by side.
            let (mut width, mut height) = (o[13] / 2.0, o[14]);
            let (mut cx, mut cy) = (if l == 1 { c[1] - width } else { c[1] }, c[2]);
            let k = crop(trailer, &mut width, &mut height, &mut cx, &mut cy);
            let scale = lens_size / width;
            Lens {
                rotation: rotation(l),
                cx: cx * scale,
                cy: cy * scale,
                radius: c[0] * k * scale,
                mei: None,
            }
        });
        Ok(LensModel {
            lenses,
            coefficients,
            half_fov,
            level,
            blend: None,
        })
    }

    /// Adds the seam blend of the Studio export for lens images of `size` pixels.
    pub(crate) fn with_blend(mut self, size: f64, design: Design) -> Self {
        let unlevel = transpose(&self.level);
        let centre = [
            (self.lenses[0].cx, self.lenses[0].cy),
            (self.lenses[1].cx, self.lenses[1].cy),
        ];
        let blend = Blend::new(
            size,
            centre,
            design,
            |l, ray| self.offset(l, ray),
            |d| {
                let s = self.ray(&apply(&unlevel, d));
                [(s.u[0], s.v[0]), (s.u[1], s.v[1])]
            },
        );
        self.blend = Some(std::sync::Arc::new(blend));
        self
    }

    /// Changes the model from lens images of `from` pixels to the same images at the size `to`. A scaler keeps the
    /// edges of an image: position u goes to (u + 0.5) k - 0.5. `new` with the size `to` is not the same: Insta360
    /// scales the calibration to the size of the stream with a different rule.
    pub(crate) fn resize(&mut self, from: usize, to: usize) {
        let k = to as f64 / from as f64;
        for lens in &mut self.lenses {
            lens.cx = (lens.cx + 0.5) * k - 0.5;
            lens.cy = (lens.cy + 0.5) * k - 0.5;
            lens.radius *= k;
            if let Some(mei) = &mut lens.mei {
                mei.fx *= k;
                mei.fy *= k;
            }
        }
        // The masks have their own size, and `Blend::weight` uses the same rule: they stay.
        if let Some(blend) = &mut self.blend {
            std::sync::Arc::make_mut(blend).size = to as f64;
        }
    }

    /// Moves the lens centres `pixels` to the right and down.
    pub(crate) fn shift(&mut self, pixels: f64) {
        for lens in &mut self.lenses {
            lens.cx += pixels;
            lens.cy += pixels;
        }
    }

    /// Gives the position (pixels, from the lens centre) of a ray in the frame of lens `l` (axis +z).
    pub(crate) fn offset(&self, l: usize, ray: &Vec3) -> (f64, f64) {
        let lens = &self.lenses[l];
        match &lens.mei {
            Some(mei) => mei.project(ray),
            None => {
                let [rx, ry, rz] = *ray;
                let phi = rx.hypot(ry).atan2(rz).to_degrees();
                let r = self.map_poly(phi) / self.map_poly(self.half_fov) * lens.radius;
                let theta = ry.atan2(rx);
                (r * theta.cos(), r * theta.sin())
            }
        }
    }

    /// Gives the position (lens-crop pixels) of the direction `pos` in lens `l`, without the seam blend.
    pub(crate) fn project(&self, l: usize, pos: &Vec3) -> (f64, f64) {
        let lens = &self.lenses[l];
        let (du, dv) = self.offset(l, &apply(&lens.rotation, pos));
        (du + lens.cx, dv + lens.cy)
    }

    /// Gives the unit direction that lens `l` sees at the position (u, v) (lens-crop pixels): Newton steps from
    /// `start`. `None`: no convergence to 0.01 pixel.
    pub(crate) fn pixel_ray(&self, l: usize, u: f64, v: f64, start: &Vec3) -> Option<Vec3> {
        let mut d = normalize(start);
        for _ in 0..20 {
            let t = if d[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            let e1 = normalize(&cross(&d, &t));
            let e2 = cross(&d, &e1);
            let at = |d: &Vec3| {
                let (pu, pv) = self.project(l, d);
                (pu - u, pv - v)
            };
            let (du, dv) = at(&d);
            if du.hypot(dv) < 1e-4 {
                return Some(d);
            }
            let h = 1e-6;
            let step = |e: &Vec3| at(&normalize(&std::array::from_fn(|i| d[i] + h * e[i])));
            let ((u1, v1), (u2, v2)) = (step(&e1), step(&e2));
            let j = [
                [(u1 - du) / h, (u2 - du) / h],
                [(v1 - dv) / h, (v2 - dv) / h],
            ];
            let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
            let (a, b) = (
                (j[1][1] * du - j[0][1] * dv) / det,
                (j[0][0] * dv - j[1][0] * du) / det,
            );
            d = normalize(&std::array::from_fn(|i| d[i] - a * e1[i] - b * e2[i]));
            if !d.iter().all(|x| x.is_finite()) {
                return None;
            }
        }
        let (pu, pv) = self.project(l, &d);
        ((pu - u).hypot(pv - v) < 0.01).then_some(d)
    }

    fn map_poly(&self, phi: f64) -> f64 {
        let c = &self.coefficients;
        c[0] + phi * (c[1] + phi * (c[2] + phi * (c[3] + phi * c[4])))
    }

    /// Gives the position of the ray `pos` in each lens, and the seam weight of lens 0.
    /// `pos` is a unit direction in the output frame; the model applies its `level` rotation.
    pub(crate) fn ray(&self, pos: &Vec3) -> RaySample {
        let mut sample = RaySample {
            u: [0.0; 2],
            v: [0.0; 2],
            phi: [0.0; 2],
            alpha: 0.0,
        };
        for l in 0..2 {
            (sample.u[l], sample.v[l], sample.phi[l]) = self.lens_ray(l, pos);
        }
        // The seam blend on the level (camera-frame) ray: 1 is lens 0, 0 is lens 1.
        let d = apply(&self.level, pos);
        sample.alpha = match &self.blend {
            Some(blend) => {
                blend.weight(&d, [(sample.u[0], sample.v[0]), (sample.u[1], sample.v[1])])
            }
            None => template_weight_camera(&d),
        };
        sample
    }

    /// The part of [`LensModel::ray`] for lens `l` only: (u, v, phi). It has no seam blend.
    pub(crate) fn lens_ray(&self, l: usize, pos: &Vec3) -> (f64, f64, f64) {
        let lens = &self.lenses[l];
        let ray = apply(&lens.rotation, pos);
        let phi = ray[0].hypot(ray[1]).atan2(ray[2]).to_degrees();
        let (du, dv) = self.offset(l, &ray);
        (du + lens.cx, dv + lens.cy, phi)
    }

    /// As [`LensModel::ray`], with NaN for a position outside a lens.
    pub(crate) fn pixel(&self, pos: &Vec3) -> ([(f32, f32); 2], f32) {
        let RaySample { u, v, phi, alpha } = self.ray(pos);
        let uv = std::array::from_fn(|l| self.visible((u[l], v[l], phi[l])));
        (uv, alpha as f32)
    }

    /// The position of a [`LensModel::lens_ray`], or NaN outside the lens.
    pub(crate) fn visible(&self, (u, v, phi): (f64, f64, f64)) -> (f32, f32) {
        if phi <= self.half_fov {
            (u as f32, v as f32)
        } else {
            (f32::NAN, f32::NAN)
        }
    }
}

/// The direction of the centre of output pixel (x, y) of an equirectangular output of `width` x `height`, for
/// each pixel. The stitch uses [`direction`] with the tables. The tests compare the two.
#[cfg(test)]
pub(crate) fn output_direction(x: usize, y: usize, width: usize, height: usize) -> Vec3 {
    use std::f64::consts::PI;
    let (sp, cp) = (PI * (y as f64 + 0.5) / height as f64).sin_cos();
    let (st, ct) = (2.0 * PI * (x as f64 + 0.5) / width as f64).sin_cos();
    [-sp * st, cp, sp * ct]
}

/// The (sin, cos) of the longitude of each column of an output `width` pixels wide. All rows use the same values.
/// Thus, calculate them one time and not for each pixel.
pub(crate) fn column_angles(width: usize) -> Vec<(f64, f64)> {
    (0..width).map(|x| column_angle(x, width)).collect()
}

/// The (sin, cos) of the azimuth of column `x` of an output `width` pixels wide.
pub(crate) fn column_angle(x: usize, width: usize) -> (f64, f64) {
    (2.0 * std::f64::consts::PI * (x as f64 + 0.5) / width as f64).sin_cos()
}

/// The (sin, cos) of the polar angle of row `y` of an output `height` pixels high.
pub(crate) fn row_angle(y: usize, height: usize) -> (f64, f64) {
    (std::f64::consts::PI * (y as f64 + 0.5) / height as f64).sin_cos()
}

/// The direction of the centre of an output pixel, from the (sin, cos) of its row and of its column.
pub(crate) fn direction((sp, cp): (f64, f64), (st, ct): (f64, f64)) -> Vec3 {
    [-sp * st, cp, sp * ct]
}

/// The position of one ray in the two lenses. See [`LensModel::ray`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct RaySample {
    /// The position in each lens crop (pixels). Outside the field of view, the polynomial continues.
    pub u: [f64; 2],
    pub v: [f64; 2],
    /// The angle between the ray and the axis of each lens (degrees). The lens sees the ray up to `half_fov`.
    pub phi: [f64; 2],
    /// The seam weight of lens 0, before the check that each lens sees the ray.
    pub alpha: f64,
}

/// Gives the weight of lens 0 for a pixel.
/// If the two lenses see the pixel, the weight is the seam weight. If only one lens sees it, that lens gets the pixel.
pub(crate) fn blend_weight(valid0: bool, valid1: bool, alpha: f32) -> f32 {
    let w0 = if valid0 { alpha } else { 0.0 };
    let w1 = if valid1 { 1.0 - alpha } else { 0.0 };
    if w0 + w1 > 0.0 {
        w0 / (w0 + w1)
    } else if valid0 {
        1.0
    } else {
        0.0
    }
}

/// The height of the lens streams as a part of their width: less than 1 for the band streams of a Bullet Time recording
/// (see [`band_offset`]).
pub(crate) fn band_height(trailer: &Trailer) -> f64 {
    match trailer.window_crop {
        Some([_, _, w, h, _, _]) if h > 0.0 && h < w => h / w,
        _ => 1.0,
    }
}

/// The row at which a band stream goes in a square of its width. A Bullet Time recording has band streams: lens
/// streams with half the height, which show the lower half of each lens. The lens model is for a square that ends with
/// the band, thus pad each band to `width` x `width` with the band at this row (`width - height`). `None` for a square
/// stream.
pub fn band_offset(trailer: &Trailer, width: usize, height: usize) -> Result<Option<usize>> {
    if height == width {
        return Ok(None);
    }
    let band = trailer
        .window_crop
        .filter(|c| c[3] < c[2] && height < width);
    let Some([_, _, w, h, _, _]) = band else {
        return unsupported(format!(
            "unsupported lens streams of {width}x{height}: the file gives no band crop"
        ));
    };
    if (h * width as f64 / w - height as f64).abs() > 1.0 {
        return unsupported(format!(
            "unsupported lens streams of {width}x{height}: they do not agree with the band crop of the file"
        ));
    }
    Ok(Some(width - height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_angle_tables_give_the_same_bits_as_the_per_pixel_direction() {
        for (width, height) in [(11904, 5952), (7680, 3840), (130, 64)] {
            let columns = column_angles(width);
            for y in [0, 1, height / 3, height / 2, height - 1] {
                for x in [0, 1, width / 4, width / 2 + 1, width - 1] {
                    let got = direction(row_angle(y, height), columns[x]).map(f64::to_bits);
                    let want = output_direction(x, y, width, height).map(f64::to_bits);
                    assert_eq!(got, want, "({x}, {y}) of {width}x{height}");
                }
            }
        }
    }
}
