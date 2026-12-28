//! This module makes the seam blend of the Insta360 Studio export (dynamic stitch type 2, blend angle 6 degrees,
//! fisheye mask and dynamic alpha on; `SeamlessBlenderImpl::getLeftTemplateAlpha`, `RefineAlphaWithFishmask`,
//! `TemplateBlenderImpl::calcFisheyeMaskONEX5AndProtector`).
//!
//! The weight of lens 0 has two parts:
//! - An alpha map of 200 x 100 on the camera-frame panorama: a linear ramp of 6 degrees at 90 degrees from the axis
//!   of lens 0. Below 65 degrees south, the ramp becomes wider, up to 15 degrees at 80 degrees south. The map is
//!   multiplied with the lens masks and cleaned near the nadir. If the ramp meets a masked part of a lens, the
//!   frame uses a ramp of 50 degrees.
//! - A mask of 800 x 800 for each lens image: 1 inside the usable part of the lens, 0 outside, with a soft edge of
//!   4.1 mask pixels. At the bottom of each lens image, the usable part ends nearer to the lens axis (from 90.5
//!   degrees straight down to 97 degrees at the side), because the camera body is there.
//!
//! For each output pixel, the weight w of the alpha map is changed to w m0 / (w m0 + (1 - w) m1), with m0 and m1 the
//! lens masks at the sample positions (as the Studio shader).

use crate::math::*;

pub(crate) const W: usize = 200;
pub(crate) const H: usize = 100;
pub(crate) const MASK: usize = 800;
/// `SeamlessBlenderImpl`: the blend angle of the export (6 degrees), the dynamic-alpha angle of the X5 (15 degrees)
/// and the angle of the second template (50 degrees).
const BLEND_DEG: f64 = 6.0;
const DYNAMIC_DEG: f64 = 15.0;
const FALLBACK_DEG: f64 = 50.0;
/// The mask feather of AI flow version 4: 1 / 4.1 per mask pixel.
const FEATHER: f32 = 0.243_902_44;

/// The usable field of view of a lens (degrees from its axis) as a function of the angle from straight down in the
/// lens image (degrees). Lens type 113: X5. Lens type 115: X5 with a lens guard. Lens type 71: X4 (106 and 107 with a lens
/// guard); the X3 has the same lens type, but a different table of lens 1. Lens type 131: X4 Air (140 with a lens
/// guard). Lens type 193: X6 (197 with a lens guard). Lens type 41: ONE X2. Lens type 19: ONE X.
type Table = &'static [(f64, f64)];
const X5: [Table; 2] = [
    &[
        (0.0, 90.5),
        (11.0, 90.5),
        (17.0, 92.0),
        (33.0, 95.7),
        (57.0, 97.0),
    ],
    &[
        (0.0, 91.5),
        (10.0, 91.5),
        (15.0, 92.0),
        (20.0, 93.0),
        (27.0, 94.0),
        (40.0, 97.0),
    ],
];
const X5_GUARD: [Table; 2] = [
    &[(0.0, 90.5), (11.0, 90.5), (17.0, 92.0), (33.0, 94.0)],
    &[
        (0.0, 91.5),
        (10.0, 91.5),
        (15.0, 92.0),
        (18.0, 93.5),
        (23.0, 94.0),
    ],
];

const X4: [Table; 2] = [
    &[
        (0.0, 91.3),
        (13.0, 91.3),
        (18.0, 93.25),
        (24.0, 94.5),
        (28.0, 95.5),
        (37.0, 96.5),
        (53.5, 96.5),
        (57.0, 97.5),
        (61.0, 98.5),
        (70.0, 99.5),
    ],
    &[
        (0.0, 91.5),
        (10.0, 91.5),
        (15.0, 92.0),
        (18.0, 93.5),
        (23.0, 95.25),
        (30.0, 97.0),
        (31.0, 97.5),
    ],
];
const X3: [Table; 2] = [
    X4[0],
    &[
        (0.0, 91.0),
        (13.0, 91.0),
        (18.0, 92.0),
        (24.0, 93.5),
        (28.0, 95.5),
        (37.0, 96.5),
        (53.5, 96.5),
        (57.0, 97.5),
        (61.0, 98.5),
        (70.0, 99.5),
    ],
];
/// Also the ONE X.
const ONE_X2: [Table; 2] = [&[
    (0.0, 90.5),
    (13.0, 90.5),
    (18.0, 91.5),
    (24.0, 92.5),
    (28.0, 93.5),
    (37.0, 94.5),
    (45.0, 95.5),
    (53.5, 96.5),
    (57.0, 97.5),
    (61.0, 98.5),
    (70.0, 99.5),
]; 2];
const X6: [Table; 2] = [
    &[
        (0.0, 90.2),
        (13.0, 90.2),
        (18.0, 91.25),
        (24.0, 92.25),
        (28.0, 93.25),
        (37.0, 94.25),
        (45.0, 95.5),
        (53.5, 96.5),
        (57.0, 97.5),
        (61.0, 98.5),
        (70.0, 99.5),
    ],
    &[
        (0.0, 91.0),
        (13.0, 91.0),
        (18.0, 91.5),
        (40.0, 95.5),
        (57.0, 98.5),
        (61.0, 100.0),
    ],
];

/// The lens design of a camera with its lens guard. It selects the lens masks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Design {
    X5,
    X5Guard,
    /// Also the X4 Air.
    X4,
    X4Guard,
    X6,
    X6Guard,
    X3,
    OneX2,
    OneX,
}

impl Design {
    /// The mask tables of the two lenses, and the largest field of view of a mask (degrees from the lens axis).
    fn masks(self) -> ([Table; 2], f64) {
        match self {
            Design::X5 => (X5, 98.0),
            Design::X5Guard => (X5_GUARD, 95.5),
            Design::X4 => (X4, 100.0),
            Design::X4Guard => (X4, 96.0),
            Design::X6 => (X6, 100.0),
            Design::X6Guard => (X5_GUARD, 95.0),
            Design::X3 => (X3, 98.0),
            Design::OneX2 | Design::OneX => (ONE_X2, 98.0),
        }
    }

    /// The direction of the stick in the image of lens `l` (x right, y down): the lens has less field of view there.
    /// The sensors of the ONE X2 and the ONE X are turned by 90 degrees.
    pub(crate) fn down(self, l: usize) -> (f64, f64) {
        match (self, l) {
            (Design::OneX2, 0) | (Design::OneX, 1) => (1.0, 0.0),
            (Design::OneX2 | Design::OneX, _) => (-1.0, 0.0),
            _ => (0.0, 1.0),
        }
    }

    /// The design with a lens guard.
    pub(crate) fn with_guard(self) -> Self {
        match self {
            Design::X5 | Design::X5Guard => Design::X5Guard,
            Design::X4 | Design::X4Guard => Design::X4Guard,
            Design::X6 | Design::X6Guard => Design::X6Guard,
            // Not supported with a guard, see `lens::camera`.
            Design::X3 | Design::OneX2 | Design::OneX => self,
        }
    }

    /// Between two table points, Studio interpolates the squared radius for the X5, but the field of view for the
    /// other cameras.
    fn interpolates_the_radius(self) -> bool {
        matches!(self, Design::X5 | Design::X5Guard)
    }

    /// Whether the seam strips use the rules of the X5 with a lens guard. We did not compare the strips of
    /// the other cameras with Studio: they use the rules of the X5 without a guard.
    pub(crate) fn x5_guard(self) -> bool {
        self == Design::X5Guard
    }
}

/// The seam blend of one lens model.
#[derive(Debug, Clone)]
pub struct Blend {
    pub(crate) alpha: Vec<f32>,
    pub(crate) mask: [Vec<f32>; 2],
    /// The size of the lens images (pixels).
    pub(crate) size: f64,
    pub(crate) design: Design,
}

/// The panorama frame (x = lens 0 axis, z = zenith) from the camera frame of the lens model (lens 0 axis -z, up +y).
pub(crate) fn pano_from_camera(d: &Vec3) -> Vec3 {
    [-d[2], -d[0], d[1]]
}

pub(crate) fn camera_from_pano(p: &Vec3) -> Vec3 {
    [-p[1], p[2], -p[0]]
}

/// The direction of alpha-map pixel (row, column) in the panorama frame. The rows are on the poles.
pub(crate) fn grid_direction(r: usize, c: usize) -> Vec3 {
    let (st, ct) = (r as f64 * std::f64::consts::PI / (H - 1) as f64).sin_cos();
    let (sp, cp) = (std::f64::consts::TAU * (1.0 - c as f64 / W as f64)).sin_cos();
    [st * cp, st * sp, ct]
}

/// The alpha-map position (row, column) of a camera-frame direction.
pub(crate) fn grid_position(d: &Vec3) -> (f64, f64) {
    let p = pano_from_camera(d);
    let theta = (p[2] / norm(&p)).clamp(-1.0, 1.0).acos();
    let phi = p[1].atan2(p[0]).rem_euclid(std::f64::consts::TAU);
    (
        theta * (H - 1) as f64 / std::f64::consts::PI,
        (W as f64 * (1.0 - phi / std::f64::consts::TAU)).rem_euclid(W as f64),
    )
}

/// The weight of lens 0 of the template with a ramp half width of `half` degrees, for a panorama direction.
/// `widen` makes the ramp wider near the nadir (dynamic alpha).
pub fn template_weight(p: &Vec3, half: f64, widen: bool) -> f64 {
    let theta = (p[0] / norm(p)).clamp(-1.0, 1.0).acos().to_degrees();
    let hw = if widen {
        let (z, s65, s80) = (
            p[2] / norm(p),
            -(65f64.to_radians().sin()),
            -(80f64.to_radians().sin()),
        );
        let wide = half.max(DYNAMIC_DEG / 2.0);
        if z >= s65 {
            half
        } else if z <= s80 {
            wide
        } else {
            half + (wide - half) * (s65 - z) / (s65 - s80)
        }
    } else {
        half
    };
    if theta <= 90.0 - hw {
        1.0
    } else if theta <= 90.0 + hw {
        1.0 - (theta - (90.0 - hw)) / (2.0 * hw)
    } else {
        0.0
    }
}

/// The weight of lens 0 for a camera-frame direction without the masks (a model without a `Blend`).
pub fn template_weight_camera(d: &Vec3) -> f64 {
    template_weight(&pano_from_camera(d), BLEND_DEG / 2.0, true)
}

/// Bilinear sample of a `size` x `size` map at (x, y) (texel positions), clamped at the borders.
pub(crate) fn bilinear(
    map: &[f32],
    size_x: usize,
    size_y: usize,
    x: f64,
    y: f64,
    wrap_x: bool,
) -> f32 {
    let x = if wrap_x {
        x.rem_euclid(size_x as f64)
    } else {
        x.clamp(0.0, (size_x - 1) as f64)
    };
    let y = y.clamp(0.0, (size_y - 1) as f64);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
    let x1 = if wrap_x {
        (x0 + 1) % size_x
    } else {
        (x0 + 1).min(size_x - 1)
    };
    let y1 = (y0 + 1).min(size_y - 1);
    let at = |x: usize, y: usize| map[y * size_x + x];
    (at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx) * (1.0 - fy)
        + (at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx) * fy
}

impl Blend {
    /// Makes the blend. `project(lens, lens_ray)` gives the position (pixels, from the lens centre) of a ray in the
    /// frame of that lens (axis +z, image down +y). `position(camera_direction)` gives the position of a
    /// camera-frame direction in each lens image (pixels). `centre` is the centre of each lens (pixels).
    pub fn new(
        size: f64,
        centre: [(f64, f64); 2],
        design: Design,
        project: impl Fn(usize, &Vec3) -> (f64, f64),
        position: impl Fn(&Vec3) -> [(f64, f64); 2],
    ) -> Self {
        let (tables, max_fov) = design.masks();
        // The disk of both lenses ends at the last table point of lens 0.
        let disk = max_fov.min(tables[0][tables[0].len() - 1].1);
        let mask = std::array::from_fn(|l| {
            let by_radius = design.interpolates_the_radius();
            lens_mask(
                tables[l],
                by_radius,
                disk,
                size,
                centre[l],
                design.down(l),
                |ray| project(l, ray),
            )
        });
        let positions: Vec<[(f64, f64); 2]> = (0..H * W)
            .map(|i| position(&camera_from_pano(&grid_direction(i / W, i % W))))
            .collect();
        let (alpha, bad) = refine(BLEND_DEG / 2.0, true, &mask, &positions, size);
        let alpha = if bad {
            refine(FALLBACK_DEG / 2.0, false, &mask, &positions, size).0
        } else {
            alpha
        };
        Blend {
            alpha,
            mask,
            size,
            design,
        }
    }

    /// The alpha map at the camera-frame direction `d`. If it is 0 or 1, `weight` gives the same value.
    pub(crate) fn alpha_at(&self, d: &Vec3) -> f32 {
        let (r, c) = grid_position(d);
        bilinear(&self.alpha, W, H, c, r, true)
    }

    /// The weight of lens 0 for the camera-frame direction `d` with the sample positions (pixels) in each lens.
    pub fn weight(&self, d: &Vec3, positions: [(f64, f64); 2]) -> f64 {
        let alpha = f64::from(self.alpha_at(d));
        // The shader samples the masks at texel centres.
        let m: [f64; 2] = std::array::from_fn(|l| {
            let (u, v) = positions[l];
            let s = MASK as f64 / self.size;
            f64::from(bilinear(
                &self.mask[l],
                MASK,
                MASK,
                (u + 0.5) * s - 0.5,
                (v + 0.5) * s - 0.5,
                false,
            ))
        });
        let (left, right) = (alpha * m[0], (1.0 - alpha) * m[1]);
        if left > 0.0 || right > 0.0 {
            left / (left + right)
        } else {
            alpha
        }
    }
}

/// The alpha map with the masks (`RefineAlphaWithFishmask`), and `true` if the ramp meets a masked part of a lens.
fn refine(
    half: f64,
    widen: bool,
    mask: &[Vec<f32>; 2],
    positions: &[[(f64, f64); 2]],
    size: f64,
) -> (Vec<f32>, bool) {
    // The template and the index of the lenses with a weight.
    let mut template = vec![0.0f64; H * W];
    for r in 0..H {
        for c in 0..W {
            template[r * W + c] = template_weight(&grid_direction(r, c), half, widen);
        }
        template[r * W] = template[r * W + 1];
        template[r * W + W - 1] = template[r * W + W - 2];
    }
    let index = |r: usize, c: usize| {
        let a = template[r * W + c];
        u8::from(a > 0.0) | u8::from(1.0 - a > 0.0) << 1
    };
    let s = MASK as f64 / size;
    let mut out = vec![0.0f32; H * W];
    let mut bad = false;
    for r in 0..H {
        for c in 0..W {
            let r1 = (r + 1).min(H - 1);
            let bits = index(r, c) | index(r, (c + 1) % W) | index(r1, c) | index(r1, (c + 1) % W);
            let a0 = if bits & 1 != 0 {
                template[r * W + c]
            } else {
                0.0
            };
            let a1 = if bits & 2 != 0 {
                1.0 - template[r * W + c]
            } else {
                0.0
            };
            let sample = |l: usize| {
                let (u, v) = positions[r * W + c][l];
                f64::from(bilinear(&mask[l], MASK, MASK, u * s, v * s, false))
            };
            let f0 = if a0 > 0.0 { sample(0) } else { 0.0 };
            let mut f1 = if a1 > 0.0 { sample(1) } else { 0.0 };
            if r < (0.9 * H as f64) as usize
                && ((a0 == 1.0 && f0 == 0.0) || (a1 == 1.0 && f1 == 0.0))
            {
                bad = true;
            }
            let mut w0 = f0 * a0;
            if w0 <= 0.0 {
                w0 = a0;
                f1 = 1.0;
            }
            let sum = w0 + a1 * f1;
            out[r * W + c] = (w0 / if sum > 0.0 { sum } else { 1.0 }) as f32;
        }
        if r as f64 > 0.8 * H as f64 {
            nadir_fix(&mut out[r * W..(r + 1) * W]);
        }
    }
    (out, bad)
}

/// Cleans one alpha-map row near the nadir: lens 1 everywhere between the first and the last 0, lens 0 from the
/// nearest 1 on each side of the centre to the ends, and straight ramps between the plateaus.
fn nadir_fix(row: &mut [f32]) {
    if let (Some(first), Some(last)) = (
        row.iter().position(|&v| v == 0.0),
        row.iter().rposition(|&v| v == 0.0),
    ) {
        row[first..=last].fill(0.0);
    }
    let centre = row.len() / 2;
    if let Some(left) = (0..centre).rev().find(|&i| row[i] == 1.0) {
        row[..=left].fill(1.0);
    }
    if let Some(right) = (centre..row.len()).find(|&i| row[i] == 1.0) {
        row[right..].fill(1.0);
    }
    let plateau = |v: f32| v == 0.0 || v == 1.0;
    let mut i = 0;
    while i < row.len() {
        if plateau(row[i]) {
            i += 1;
            continue;
        }
        let start = i - usize::from(i > 0);
        let mut end = i;
        while end < row.len() && !plateau(row[end]) {
            end += 1;
        }
        // Only a ramp from one lens to the other: near the pole, a dip between two plateaus of lens 0 stays.
        // (Filled, it gave lens 0 within 7 degrees of the camera bottom; the Studio export changes lens there.)
        if i > 0 && end < row.len() && row[start] != row[end] {
            let (a, b) = (row[start], row[end]);
            for (k, value) in row.iter_mut().enumerate().take(end).skip(start + 1) {
                *value = (a + (b - a) * (k - start) as f32 / (end - start) as f32).clamp(0.0, 1.0);
            }
        }
        i = end;
    }
}

/// Turns a ray for a stick at the image bottom (+y) to a stick at the side `down`.
pub(crate) fn toward(down: (f64, f64), [across, along, z]: Vec3) -> Vec3 {
    [
        across * down.1 + along * down.0,
        along * down.1 + across * down.0,
        z,
    ]
}

/// The mask of one lens image (`calcFisheyeMaskONEX5AndProtector`, version < 7): a disk at `disk` degrees from the
/// axis, cut in the half at the side `down` (see [`Design::down`]) along `table`, with a soft edge. Between two table points, it interpolates the squared
/// radius if `by_radius` is true, else the field of view.
fn lens_mask(
    table: Table,
    by_radius: bool,
    disk: f64,
    size: f64,
    centre: (f64, f64),
    down: (f64, f64),
    project: impl Fn(&Vec3) -> (f64, f64),
) -> Vec<f32> {
    let s = MASK as f64 / size;
    // The squared radius (mask pixels) of the ray at `fov` degrees from the axis, `a` degrees from straight down.
    let radius2 = |fov: f64, a: f64| {
        let (sf, cf) = fov.to_radians().sin_cos();
        let (sa, ca) = a.to_radians().sin_cos();
        let (du, dv) = project(&toward(down, [sf * sa, sf * ca, cf]));
        (du * s).powi(2) + (dv * s).powi(2)
    };
    let rc = radius2(disk, 0.0).sqrt();
    let points: Vec<(f64, f64)> = table.iter().map(|&(a, f)| (a, radius2(f, a))).collect();
    let (cx, cy) = (centre.0 * s, centre.1 * s);
    let mut mask = vec![0u8; MASK * MASK];
    for y in 0..MASK {
        for x in 0..MASK {
            if (x as f64 - cx).powi(2) + (y as f64 - cy).powi(2) <= rc * rc {
                mask[y * MASK + x] = 255;
            }
        }
    }
    // The cut: for each column near the centre, clear from the bottom up to the first pixel inside the table. For
    // another side, the columns are rows.
    let (cx, cy) = match down {
        (0.0, _) => (cx, cy),
        (right, _) if right > 0.0 => (cy, cx),
        _ => (cy, (MASK - 1) as f64 - cx),
    };
    let reach = 70f64.to_radians().sin() * rc;
    let (x0, x1) = (
        ((cx - reach).max(0.0)) as usize,
        ((cx + reach).min(MASK as f64)) as usize,
    );
    for x in x0..x1 {
        for y in (MASK / 2 + 1..MASK).rev() {
            let (dx, dy) = (x as f64 - cx, y as f64 - cy);
            let theta = dx.abs().atan2(dy.abs()).to_degrees();
            let mut rr = rc * rc;
            for k in 0..points.len().saturating_sub(1) {
                let ((a0, r0), (a1, r1)) = (points[k], points[k + 1]);
                if a0 <= theta && theta < a1 {
                    let t = (theta - a0) / (a1 - a0);
                    rr = if by_radius {
                        r0 + (theta - a0) * (r1 - r0) / (a1 - a0)
                    } else {
                        radius2(table[k].1 + t * (table[k + 1].1 - table[k].1), theta)
                    };
                }
            }
            if dx * dx + dy * dy <= rr {
                break;
            }
            let at = match down {
                (0.0, _) => y * MASK + x,
                (right, _) if right > 0.0 => x * MASK + y,
                _ => x * MASK + MASK - 1 - y,
            };
            mask[at] = 0;
        }
    }
    for i in 0..MASK {
        mask[i] = 0;
        mask[i * MASK] = 0;
        mask[i * MASK + MASK - 1] = 0;
    }
    distance_transform(&mask)
        .iter()
        .map(|&d| (d * FEATHER).min(1.0))
        .collect()
}

/// OpenCV `distanceTransform(DIST_L2, 5)`: the 5 x 5 chamfer distance (1, 1.4, 2.1969) of each non-zero pixel to the
/// nearest zero pixel.
fn distance_transform(mask: &[u8]) -> Vec<f32> {
    const A: f32 = 1.0;
    const B: f32 = 1.4;
    const C: f32 = 2.1969;
    let n = MASK as isize;
    let mut d: Vec<f32> = mask
        .iter()
        .map(|&v| if v == 0 { 0.0 } else { f32::INFINITY })
        .collect();
    let forward = [
        (-1, 0, A),
        (0, -1, A),
        (-1, -1, B),
        (1, -1, B),
        (-1, -2, C),
        (1, -2, C),
        (-2, -1, C),
        (2, -1, C),
    ];
    for y in 0..n {
        for x in 0..n {
            let i = (y * n + x) as usize;
            if d[i] == 0.0 {
                continue;
            }
            for &(dx, dy, w) in &forward {
                let (xx, yy) = (x + dx, y + dy);
                if xx >= 0 && xx < n && yy >= 0 {
                    d[i] = d[i].min(d[(yy * n + xx) as usize] + w);
                }
            }
        }
    }
    for y in (0..n).rev() {
        for x in (0..n).rev() {
            let i = (y * n + x) as usize;
            if d[i] == 0.0 {
                continue;
            }
            for &(dx, dy, w) in &forward {
                let (xx, yy) = (x - dx, y - dy);
                if xx >= 0 && xx < n && yy < n {
                    d[i] = d[i].min(d[(yy * n + xx) as usize] + w);
                }
            }
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_is_a_linear_ramp_of_6_degrees_that_widens_near_the_nadir() {
        let at = |theta: f64, z: f64| {
            // A direction at `theta` degrees from the lens 0 axis, with height z.
            let (s, c) = theta.to_radians().sin_cos();
            let h = (s * s - z * z).max(0.0).sqrt();
            template_weight(&[c, h, z], BLEND_DEG / 2.0, true)
        };
        assert_eq!(at(86.9, 0.0), 1.0);
        assert!((at(90.0, 0.0) - 0.5).abs() < 1e-9);
        assert!((at(88.5, 0.0) - 0.75).abs() < 1e-9);
        assert_eq!(at(93.1, 0.0), 0.0);
        // At 85 degrees south, the ramp is 15 degrees wide: 1.5 degrees from the seam is 0.6.
        assert!((at(88.5, -0.99) - 0.6).abs() < 1e-9);
    }

    #[test]
    fn a_mask_interpolates_the_squared_radius_for_the_x5_and_the_field_of_view_for_the_others() {
        // A steep lens: 200 pixels from the centre at 90 degrees, 400 pixels at 100 degrees.
        let project = |ray: &Vec3| {
            let r = 20.0 * (ray[2].acos().to_degrees() - 80.0);
            let n = ray[0].hypot(ray[1]);
            (r * ray[0] / n, r * ray[1] / n)
        };
        let edge = |by_radius| {
            let mask = lens_mask(
                &[(0.0, 90.0), (60.0, 100.0)],
                by_radius,
                99.0,
                MASK as f64,
                (400.0, 400.0),
                (0.0, 1.0),
                project,
            );
            // The last pixel of the mask, 30 degrees from straight down.
            (0..400)
                .rev()
                .find(|&r| {
                    let (s, c) = 30f64.to_radians().sin_cos();
                    let (x, y) = (400.0 + f64::from(r) * s, 400.0 + f64::from(r) * c);
                    mask[y.round() as usize * MASK + x.round() as usize] > 0.0
                })
                .unwrap()
        };
        // sqrt((200^2 + 400^2) / 2) = 316.2, and 95 degrees is at 300 pixels.
        let (squared, angle) = (edge(true), edge(false));
        assert!((314..=317).contains(&squared), "{squared}");
        assert!((298..=301).contains(&angle), "{angle}");
    }

    #[test]
    fn the_cut_of_a_mask_is_at_the_side_of_the_stick() {
        // 4 pixels for each degree from the axis.
        let project = |ray: &Vec3| {
            let r = 4.0 * ray[2].acos().to_degrees();
            let n = ray[0].hypot(ray[1]).max(1e-9);
            (r * ray[0] / n, r * ray[1] / n)
        };
        let reach = |design: Design, l: usize| {
            let (tables, disk) = design.masks();
            let c = MASK as f64 / 2.0;
            let mask = lens_mask(
                tables[l],
                false,
                disk,
                MASK as f64,
                (c, c),
                design.down(l),
                project,
            );
            // The mask pixels from the centre to the right, down, left and up.
            [(1, 0), (0, 1), (-1, 0), (0, -1)].map(|(dx, dy)| {
                (0..MASK as i32 / 2)
                    .take_while(|i| {
                        let at = |d| (MASK as i32 / 2 + d * i) as usize;
                        mask[at(dy) * MASK + at(dx)] > 0.0
                    })
                    .count() as i32
            })
        };
        // Full: 98 degrees = 392 pixels. Cut: 90.5 degrees = 362 pixels (91 for lens 1 of the X3: 364).
        for (design, l, cut) in [
            (Design::X3, 0, 1),
            (Design::X3, 1, 1),
            (Design::OneX2, 0, 0),
            (Design::OneX2, 1, 2),
            (Design::OneX, 0, 2),
            (Design::OneX, 1, 0),
        ] {
            let pixels = reach(design, l);
            for (side, n) in pixels.into_iter().enumerate() {
                let want = if side == cut { 360..=367 } else { 389..=394 };
                assert!(want.contains(&n), "{design:?} lens {l}: {pixels:?}");
            }
        }
        // Lens 1 sees more at the stick than lens 0.
        for design in [Design::X5, Design::X4, Design::X6] {
            let [lens_0, lens_1] = [0, 1].map(|l| reach(design, l)[1]);
            assert!(lens_0 < lens_1, "{design:?}: {lens_0} {lens_1}");
        }
    }

    #[test]
    fn the_nadir_fix_makes_straight_ramps_between_plateaus() {
        let mut row = vec![1.0, 1.0, 0.9, 0.2, 0.0, 0.3, 0.0, 0.0, 0.5, 1.0];
        nadir_fix(&mut row);
        assert_eq!(&row[4..8], &[0.0; 4]);
        assert!(
            (row[2] - 2.0 / 3.0).abs() < 1e-6 && (row[3] - 1.0 / 3.0).abs() < 1e-6,
            "{row:?}"
        );
        assert!((row[8] - 0.5).abs() < 1e-6, "{row:?}");
        // Near the pole: no 0, and a dip between two plateaus of lens 0 is not a ramp.
        let mut pole = vec![1.0, 1.0, 0.8, 0.3, 0.1, 0.3, 0.8, 1.0];
        let before = pole.clone();
        nadir_fix(&mut pole);
        assert_eq!(pole, before);
    }

    #[test]
    fn the_distance_transform_is_the_opencv_chamfer() {
        let mut mask = vec![255u8; MASK * MASK];
        mask[400 * MASK + 400] = 0;
        let d = distance_transform(&mask);
        assert_eq!(d[400 * MASK + 401], 1.0);
        assert_eq!(d[401 * MASK + 401], 1.4);
        assert_eq!(d[402 * MASK + 401], 2.1969);
        assert!((d[400 * MASK + 403] - 3.0).abs() < 1e-6);
    }
}
