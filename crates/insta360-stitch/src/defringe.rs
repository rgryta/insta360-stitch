//! Removes the purple and blue fringes at bright edges from stitched video frames (planar YUV 4:2:0, full range).
//!
//! A lens focuses the blue light a little differently from the other colours. Thus, a bright edge (a lamp, the sky
//! between branches) gets a thin blue or purple border. The steps for one frame:
//!
//! 1. **Size.** The network looks at the frame at a width of approximately 1920 pixels.
//! 2. **Network.** A small network (3,038 weights, `models/defringe.bin`) gives a change of U and V for each pixel. It
//!    is our own design. We trained it on exports of Insta360 Studio with and without its fringe filter.
//! 3. **Rule.** Insta360 Studio also takes the blue out of blue objects near a bright edge. [`only_thin`] keeps the
//!    change only where the blue is a thin band. A wide blue area keeps its colour.
//! 4. **Switch.** A video without fringes does not change (see [`Switch`]).

use std::cell::Cell;
use std::sync::{Mutex, PoisonError};

use crate::error::{invalid, Result};
use crate::hdr::for_each_row;
use crate::samples::{EightBits, Samples, TenBits};

/// The width of the frames that the network learned from.
const WIDTH: usize = 1920;
/// The weights, 32-bit floats with the low byte first, in the order of [`change`].
const WEIGHTS: &[u8] = include_bytes!("../models/defringe.bin");

/// Planes of one size. The rows of all planes at one height are one after the other: a convolution then reads each value
/// from the memory one time. A panorama goes on from its right edge to its left edge.
struct Planes {
    planes: usize,
    w: usize,
    h: usize,
    data: Vec<f32>,
}

thread_local! {
    /// The input rows of [`Planes::conv`].
    static LINES: Cell<Vec<f32>> = const { Cell::new(Vec::new()) };
}

/// The buffers of the planes that are not in use. The system gives new memory slowly (it clears each page): with new
/// buffers for each step, the filter takes approximately 1.3 times as long.
static BUFFERS: Mutex<Vec<Vec<f32>>> = Mutex::new(Vec::new());

/// A buffer of `n` values, which can have any content.
fn buffer(n: usize) -> Vec<f32> {
    let mut free = BUFFERS.lock().unwrap_or_else(PoisonError::into_inner);
    let fits = (0..free.len()).filter(|&i| free[i].capacity() >= n);
    let best = fits.min_by_key(|&i| free[i].capacity());
    let mut data = best.map(|i| free.swap_remove(i)).unwrap_or_default();
    drop(free);
    data.resize(n, 0.0);
    data
}

impl Drop for Planes {
    fn drop(&mut self) {
        let data = std::mem::take(&mut self.data);
        BUFFERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(data);
    }
}

impl Planes {
    fn row(&self, plane: usize, y: usize) -> &[f32] {
        &self.data[(y * self.planes + plane) * self.w..][..self.w]
    }

    /// Makes `planes` planes: `f(plane, y, row)` fills a row of zeros.
    fn make(
        (planes, w, h): (usize, usize, usize),
        f: impl Fn(usize, usize, &mut [f32]) + Sync + Send,
    ) -> Planes {
        let mut data = buffer(planes * w * h);
        for_each_row(&mut data, planes * w, |y, rows| {
            rows.fill(0.0);
            for (plane, row) in rows.chunks_exact_mut(w).enumerate() {
                f(plane, y, row);
            }
        });
        Planes { planes, w, h, data }
    }

    /// Adds row `y` of `plane` to `out`, with `pad` more values at each side (from the other side of the panorama). A row
    /// above or below the frame is the nearest row.
    fn padded(&self, plane: usize, y: isize, pad: usize, out: &mut Vec<f32>) {
        let row = self.row(plane, y.clamp(0, self.h as isize - 1) as usize);
        let around = |x: isize| row[x.rem_euclid(self.w as isize) as usize];
        out.extend((-(pad as isize)..0).map(around));
        out.extend_from_slice(row);
        out.extend((0..pad).map(|x| row[x % self.w]));
    }

    /// A 1 x 1 convolution with the next weights of `weights`, then its bias.
    fn mix(&self, planes: usize, weights: &mut &[f32]) -> Planes {
        let kernel = take(weights, planes * self.planes);
        let bias = take(weights, planes);
        Planes::make((planes, self.w, self.h), |plane, y, out| {
            out.fill(bias[plane]);
            for (i, k) in kernel[plane * self.planes..][..self.planes]
                .iter()
                .enumerate()
            {
                add(out, self.row(i, y), *k);
            }
        })
    }

    /// A 3 x 3 convolution with the next weights of `weights`, then its bias.
    fn conv(&self, planes: usize, kind: Conv, weights: &mut &[f32]) -> Planes {
        let (inputs, step, gap) = match kind {
            Conv::All { step } => (self.planes, step, 1),
            Conv::Each { gap } => (1, 1, gap),
        };
        let kernel = take(weights, planes * inputs * 9);
        let bias = take(weights, planes);
        let (w, h) = (self.w / step, self.h / step);
        let mut data = buffer(planes * w * h);
        let length = self.w + 2 * gap;
        // The positions of the 3 input pixels of an output pixel in a line. For each second pixel, the line has the even
        // pixels, then the odd pixels: all loops then read pixels that are side by side.
        let at = match step {
            1 => [0, gap, 2 * gap],
            _ => [0, length.div_ceil(2), 1],
        };
        for_each_row(&mut data, planes * w, |y, rows| {
            // The 3 rows of each input plane.
            let mut lines = LINES.take();
            lines.clear();
            let mut line = Vec::with_capacity(length);
            for plane in 0..self.planes {
                for row in 0..3 {
                    let y = (y * step + row * gap) as isize - gap as isize;
                    if step == 1 {
                        self.padded(plane, y, gap, &mut lines);
                    } else {
                        line.clear();
                        self.padded(plane, y, gap, &mut line);
                        lines.extend(line.iter().step_by(2));
                        lines.extend(line.iter().skip(1).step_by(2));
                    }
                }
            }
            for (plane, out) in rows.chunks_exact_mut(w).enumerate() {
                out.fill(bias[plane]);
                let first = if inputs == 1 { plane } else { 0 };
                let inputs_of = lines[first * 3 * length..].chunks_exact(3 * length);
                let kernels = kernel[plane * inputs * 9..].as_chunks::<9>().0;
                for (lines, k) in inputs_of.zip(&kernels[..inputs]) {
                    add_nine(
                        out,
                        std::array::from_fn(|i| &lines[i / 3 * length + at[i % 3]..]),
                        k,
                    );
                }
            }
            LINES.set(lines);
        });
        Planes { planes, w, h, data }
    }

    /// One of the planes.
    fn plane(&self, plane: usize) -> Planes {
        Planes::make((1, self.w, self.h), |_, y, out| {
            out.copy_from_slice(self.row(plane, y))
        })
    }

    /// Two times the size, linear between the pixels.
    fn double(&self) -> Planes {
        Planes::make((self.planes, 2 * self.w, 2 * self.h), |plane, y, out| {
            let near = self.row(plane, y / 2);
            let far = match y % 2 {
                0 => (y / 2).saturating_sub(1),
                _ => (y / 2 + 1).min(self.h - 1),
            };
            let far = self.row(plane, far);
            let at = |x: usize| 0.75 * near[x] + 0.25 * far[x];
            let (mut before, mut here) = (at(self.w - 1), at(0));
            for (x, pair) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let after = at((x + 1) % self.w);
                *pair = [0.25 * before + 0.75 * here, 0.75 * here + 0.25 * after];
                (before, here) = (here, after);
            }
        })
    }

    /// Changes each value with the value of `other` at its position.
    fn with(mut self, other: &Planes, f: impl Fn(f32, f32) -> f32 + Sync + Send) -> Planes {
        let w = self.w;
        for_each_row(&mut self.data, w, |i, row| {
            for (v, o) in row.iter_mut().zip(&other.data[i * w..]) {
                *v = f(*v, *o);
            }
        });
        self
    }

    /// Sets the negative values to 0.
    fn relu(mut self) -> Planes {
        let w = self.w;
        for_each_row(&mut self.data, w, |_, row| {
            row.iter_mut().for_each(|v| *v = v.max(0.0));
        });
        self
    }

    /// A Gaussian blur of one plane.
    fn blur(&self, sigma: f32) -> Planes {
        // The kernel size of OpenCV, which made the training data.
        let radius = ((8.0 * sigma + 1.0).round_ties_even() as usize | 1) / 2;
        let mut kernel: Vec<f32> = (0..=2 * radius)
            .map(|i| i as f32 - radius as f32)
            .map(|d| (-d * d / (2.0 * sigma * sigma)).exp())
            .collect();
        let sum: f32 = kernel.iter().sum();
        kernel.iter_mut().for_each(|k| *k /= sum);
        let rows = Planes::make((1, self.w, self.h), |_, y, out| {
            for (i, k) in kernel.iter().enumerate() {
                let y = (y + i).saturating_sub(radius).min(self.h - 1);
                add(out, self.row(0, y), *k);
            }
        });
        Planes::make((1, self.w, self.h), |_, y, out| {
            let mut line = Vec::with_capacity(self.w + 2 * radius);
            rows.padded(0, y as isize, radius, &mut line);
            for (i, k) in kernel.iter().enumerate() {
                add(out, &line[i..], *k);
            }
        })
    }

    /// The smallest (or largest) value of one plane in a disc with a diameter of 7 pixels.
    fn disc(&self, pick: impl Fn(f32, f32) -> f32 + Sync + Send) -> Planes {
        Planes::make((1, self.w, self.h), |_, y, out| {
            let mut line = Vec::new();
            for (i, half) in [0usize, 2, 3, 3, 3, 2, 0].into_iter().enumerate() {
                line.clear();
                self.padded(0, (y + i) as isize - 3, half, &mut line);
                if i == 0 {
                    out.copy_from_slice(&line);
                }
                for shift in 0..=2 * half {
                    for (v, o) in out.iter_mut().zip(&line[shift..]) {
                        *v = pick(*v, *o);
                    }
                }
            }
        })
    }
}

#[derive(Clone, Copy)]
enum Conv {
    /// Each plane from all planes, for each `step` pixels.
    All { step: usize },
    /// Each plane from the same plane. `gap` is the distance of the input pixels.
    Each { gap: usize },
}

/// Adds `k * row` to `out`.
fn add(out: &mut [f32], row: &[f32], k: f32) {
    for (v, r) in out.iter_mut().zip(row) {
        *v += k * r;
    }
}

/// Adds the sum of 9 rows, each with its weight, to `out`. This is a function of its own, not a part of the loop in
/// [`Planes::conv`]: there, the compiler does not use the vector instructions, and the loop is several times slower.
#[inline(never)]
fn add_nine(out: &mut [f32], rows: [&[f32]; 9], k: &[f32; 9]) {
    let [a, b, c, d, e, f, g, h, i] = rows.map(|row| &row[..out.len()]);
    for (x, v) in out.iter_mut().enumerate() {
        *v += k[0] * a[x] + k[1] * b[x] + k[2] * c[x];
        *v += k[3] * d[x] + k[4] * e[x] + k[5] * f[x];
        *v += k[6] * g[x] + k[7] * h[x] + k[8] * i[x];
    }
}

/// The next `n` weights.
fn take<'a>(weights: &mut &'a [f32], n: usize) -> &'a [f32] {
    let (now, rest) = weights.split_at(n);
    *weights = rest;
    now
}

/// The change of U and V that the network gives for the planes Y, U and V (levels of 8 bits).
fn change(mut frame: Planes, mut weights: &[f32]) -> [Planes; 2] {
    let w = &mut weights;
    frame.data.iter_mut().for_each(|v| *v = (*v - 128.0) / 64.0);
    let fine = frame.conv(8, Conv::All { step: 1 }, w).relu();
    let mut coarse = fine.conv(12, Conv::All { step: 2 }, w).relu();
    for gap in [1, 2, 4, 8] {
        let near = coarse.conv(12, Conv::Each { gap }, w).relu();
        coarse = coarse.with(&near.mix(12, w), |a, b| a + b);
    }
    let coarse = coarse.mix(8, w).double();
    let mixed = fine.with(&coarse, |a, b| (a + b).max(0.0));
    let mixed = mixed.conv(8, Conv::All { step: 1 }, w).relu();
    let mut out = mixed.conv(2, Conv::All { step: 1 }, w);
    out.data.iter_mut().for_each(|v| *v *= 16.0);
    [out.plane(0), out.plane(1)]
}

/// Limits the change `du`, `dv` to the thin bands of blue in `u`: the change of U is not more than the blue that a
/// pixel has more than the wide area around it. V changes by the same part.
fn only_thin(u: &Planes, [du, dv]: [Planes; 2]) -> [Planes; 2] {
    let smooth = u.blur(0.7);
    let wide = smooth.disc(f32::min).disc(f32::max).blur(1.0);
    let more = smooth.with(&wide, |a, b| (a - b).max(0.0));
    let before = Planes::make((1, du.w, du.h), |_, y, out| {
        out.iter_mut()
            .zip(du.row(0, y))
            .for_each(|(o, v)| *o = v.min(0.0));
    });
    let du = du.with(&more, |d, more| d.max(-more));
    let after = Planes::make((1, du.w, du.h), |_, y, out| {
        out.iter_mut()
            .zip(du.row(0, y))
            .for_each(|(o, v)| *o = v.min(0.0));
    });
    let part = after
        .blur(1.5)
        .with(&before.blur(1.5), |a, b| (a / (b - 0.25)).clamp(0.0, 1.0));
    [du, dv.with(&part, |v, part| v * part)]
}

/// Turns the filter on only for a video with fringes, as Insta360 Studio does. The filter fades in and out, thus the
/// colours do not jump.
#[derive(Default)]
struct Switch {
    /// From 0 (off) to 1 (on). `None` before the first frame.
    strength: Option<f32>,
}

impl Switch {
    /// The part of the pixels that the network changes visibly: at the first value the filter is off, at the second
    /// value it is on.
    const LEVELS: [f32; 2] = [0.001, 0.002];
    /// The largest step of the strength from frame to frame: one second at 30 fps from off to on.
    const STEP: f32 = 1.0 / 30.0;

    /// The strength for the next frame, which has `part` changed pixels.
    fn next(&mut self, part: f32) -> f32 {
        let [off, on] = Self::LEVELS;
        let goal = ((part - off) / (on - off)).clamp(0.0, 1.0);
        let strength = match self.strength {
            None => goal,
            Some(last) => goal.clamp(last - Self::STEP, last + Self::STEP),
        };
        self.strength = Some(strength);
        strength
    }
}

/// Removes the purple and blue fringes from the frames of a stitched video. Give it all frames in order, as they come
/// from [`crate::FrameStitcher`] or [`crate::Denoiser`]: planar YUV 4:2:0, full range.
///
/// Insta360 Studio uses its own fringe filter only for the cameras and the videos that need it: see
/// [`crate::Trailer::studio_defringes`].
pub struct Defringer {
    width: usize,
    height: usize,
    ten_bits: bool,
    weights: Vec<f32>,
    switch: Switch,
}

impl Drop for Defringer {
    /// Gives the memory of the buffers back. A second filter that runs at this time only makes new ones.
    fn drop(&mut self) {
        *BUFFERS.lock().unwrap_or_else(PoisonError::into_inner) = Vec::new();
    }
}

impl Defringer {
    /// A filter for frames of `width` x `height` pixels (even numbers) with 8 bits for each sample.
    pub fn new(width: usize, height: usize) -> Result<Defringer> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return invalid(format!(
                "the fringe filter needs an even frame size, not {width} x {height}"
            ));
        }
        if width.max(height) > crate::MAX_VIDEO_WIDTH {
            return invalid(format!("a frame of {width} x {height} is too large"));
        }
        let weights = WEIGHTS.as_chunks::<4>().0;
        Ok(Defringer {
            width,
            height,
            ten_bits: false,
            weights: weights.iter().map(|b| f32::from_le_bytes(*b)).collect(),
            switch: Switch::default(),
        })
    }

    /// For frames with 10 bits for each sample: yuv420p10le (each sample is two bytes, the low byte first).
    pub fn with_ten_bits(mut self) -> Defringer {
        self.ten_bits = true;
        self
    }

    /// The number of bytes of a frame.
    pub fn frame_bytes(&self) -> usize {
        let bytes = match self.ten_bits {
            true => TenBits::BYTES,
            false => EightBits::BYTES,
        };
        self.width * self.height * 3 / 2 * bytes
    }

    /// Filters the next frame in its buffer. Only U and V change.
    pub fn apply(&mut self, frame: &mut [u8]) -> Result<()> {
        if frame.len() != self.frame_bytes() {
            return invalid(format!(
                "the frame has {} bytes, not {}",
                frame.len(),
                self.frame_bytes()
            ));
        }
        match self.ten_bits {
            true => self.filter::<TenBits>(frame),
            false => self.filter::<EightBits>(frame),
        }
        Ok(())
    }

    /// The pixels of the frame, in one direction, for one pixel of the network.
    fn scale(&self) -> usize {
        ((self.width + WIDTH / 2) / WIDTH).max(1)
    }

    /// The frame at the size of the network.
    fn small<S: Samples>(&self, frame: &[u8]) -> Planes {
        let n = self.scale();
        let size = |length: usize| length.div_ceil(2 * n) * 2;
        let (luma, chroma) = frame.split_at(self.width * self.height * S::BYTES);
        let (u, v) = chroma.split_at(chroma.len() / 2);
        Planes::make((3, size(self.width), size(self.height)), |plane, y, out| {
            let (data, half) = [(luma, 1), (u, 2), (v, 2)][plane];
            // The frame can be smaller than the area of the last pixels: its last row and column then count again.
            for y in (y * n..(y + 1) * n).map(|y| y.min(self.height - 1) / half) {
                let row = &data[y * (self.width / half) * S::BYTES..];
                for (x, v) in out.iter_mut().enumerate() {
                    for x in x * n..(x + 1) * n {
                        *v += S::get(row, x.min(self.width - 1) / half);
                    }
                }
            }
            let scale = S::STEP / (n * n) as f32;
            out.iter_mut().for_each(|v| *v *= scale);
        })
    }

    fn filter<S: Samples>(&mut self, frame: &mut [u8]) {
        let small = self.small::<S>(frame);
        let u = small.plane(1);
        let change = only_thin(&u, change(small, &self.weights));
        let changed = change[0].data.iter().filter(|d| d.abs() > 4.0).count();
        let strength = self
            .switch
            .next(changed as f32 / change[0].data.len() as f32);
        if strength == 0.0 {
            return;
        }
        let gain = strength / S::STEP;
        let n = self.scale() as f32;
        let half = self.width / 2;
        let chroma = &mut frame[self.width * self.height * S::BYTES..];
        let rows = self.height / 2;
        for_each_row(chroma, half * S::BYTES, |i, row| {
            let change = &change[i / rows];
            // The position of a chroma sample, which is in the middle of 2 x 2 pixels, in the small frame.
            let near = |i: usize, size: usize| {
                let at = ((2 * i + 1) as f32 / n - 0.5).max(0.0);
                let low = (at as usize).min(size - 1);
                (low, (low + 1).min(size - 1), at - low as f32)
            };
            let (top, bottom, part) = near(i % rows, change.h);
            let (top, bottom) = (change.row(0, top), change.row(0, bottom));
            for x in 0..half {
                let (left, right, across) = near(x, change.w);
                let mix = |row: &[f32]| row[left] + (row[right] - row[left]) * across;
                let d = mix(top) + (mix(bottom) - mix(top)) * part;
                S::put(row, x, (S::get(row, x) + d * gain).max(0.0));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weights() -> Vec<f32> {
        Defringer::new(64, 32).unwrap().weights.clone()
    }

    /// `f(plane, x, y)` for each value.
    fn planes(
        size: (usize, usize, usize),
        f: impl Fn(usize, usize, usize) -> f32 + Sync + Send,
    ) -> Planes {
        Planes::make(size, |plane, y, row| {
            row.iter_mut()
                .enumerate()
                .for_each(|(x, v)| *v = f(plane, x, y));
        })
    }

    /// The picture of the reference: a lamp with a blue rim, and a wide blue area.
    fn lamp(plane: usize, x: usize, y: usize) -> f32 {
        let far = (x as i32 - 9).pow(2) + (y as i32 - 7).pow(2);
        let (lamp, rim) = (far < 14, (14..34).contains(&far));
        match plane {
            0 if lamp => 235.0,
            0 => (30 + (x * 5 + y * 3) % 11) as f32,
            1 if rim => 175.0,
            1 if x > 21 => 190.0,
            2 if rim => 140.0,
            2 => 126.0,
            _ => 128.0,
        }
    }

    #[test]
    fn the_network_and_the_rule_give_the_values_of_the_training_code() {
        // tests/fixtures/defringe.bin: the change of U and V for `lamp` from the network, then after the rule, made
        // with PyTorch and OpenCV.
        let bytes = include_bytes!("../../../tests/fixtures/defringe.bin");
        let expected: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        let (w, h) = (32, 16);
        let near = |got: &Planes, expected: &[f32]| {
            let off = got.data.iter().zip(expected).map(|(a, b)| (a - b).abs());
            let off = off.fold(0.0, f32::max);
            assert!(off < 0.01, "{off}");
        };
        let [du, dv] = change(planes((3, w, h), lamp), &weights());
        near(&du, &expected[..w * h]);
        near(&dv, &expected[w * h..2 * w * h]);
        let u = planes((1, w, h), |_, x, y| lamp(1, x, y));
        let [gu, gv] = only_thin(&u, [du, dv]);
        near(&gu, &expected[2 * w * h..3 * w * h]);
        near(&gv, &expected[3 * w * h..]);
    }

    #[test]
    fn the_rule_keeps_the_change_of_a_thin_band_and_not_of_a_wide_area() {
        // A band of 3 pixels and an area of 24 pixels, both with the same blue.
        let blue = |x: usize| (10..13).contains(&x) || (30..54).contains(&x);
        let u = planes((1, 64, 32), |_, x, _| if blue(x) { 170.0 } else { 128.0 });
        let all = || planes((1, 64, 32), |_, x, _| if blue(x) { -20.0 } else { 0.0 });
        let [du, dv] = only_thin(&u, [all(), all()]);
        assert!(du.row(0, 16)[11] < -19.0, "{}", du.row(0, 16)[11]);
        assert!(dv.row(0, 16)[11] < -15.0, "{}", dv.row(0, 16)[11]);
        assert!(du.row(0, 16)[42] > -0.1, "{}", du.row(0, 16)[42]);
        assert!(dv.row(0, 16)[42] > -0.1, "{}", dv.row(0, 16)[42]);
    }

    /// A dark frame with white lamps that have a blue rim. The lamps are `n` times as large as in `lamp`.
    fn lamps<S: Samples>(w: usize, h: usize, n: usize) -> Vec<u8> {
        let mut frame = vec![0; w * h * 3 / 2 * S::BYTES];
        let (luma, chroma) = frame.split_at_mut(w * h * S::BYTES);
        let (u, v) = chroma.split_at_mut(w * h / 4 * S::BYTES);
        let far = |x: usize, y: usize| {
            let at = |v: usize| (v % (48 * n)) as f32 / n as f32 - 24.0;
            at(x).hypot(at(y))
        };
        let put = |plane: &mut [u8], i, level: f32| S::put(plane, i, level / S::STEP);
        for y in 0..h {
            for x in 0..w {
                put(luma, y * w + x, if far(x, y) < 8.0 { 255.0 } else { 40.0 });
            }
        }
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                let rim = (8.0..10.5).contains(&far(2 * x, 2 * y));
                put(u, y * w / 2 + x, if rim { 185.0 } else { 128.0 });
                put(v, y * w / 2 + x, if rim { 135.0 } else { 128.0 });
            }
        }
        frame
    }

    /// The mean distance of U and of V from grey in the rims, in levels of 8 bits.
    fn colour<S: Samples>(before: &[u8], after: &[u8], w: usize, h: usize) -> [f32; 2] {
        let at = w * h * S::BYTES;
        let (before, after) = (&before[at..], &after[at..]);
        let rims: Vec<usize> = (0..w * h / 4)
            .filter(|&i| S::get(before, i) * S::STEP > 150.0)
            .collect();
        [0, w * h / 4].map(|plane| {
            let colour = |&i: &usize| S::get(after, plane + i) * S::STEP - 128.0;
            rims.iter().map(colour).sum::<f32>() / rims.len() as f32
        })
    }

    #[test]
    fn the_network_gets_the_levels_of_the_frame() {
        fn check<S: Samples>(filter: Defringer) {
            // White luma, U at 40 and V at 220.
            let mut frame = vec![0; filter.frame_bytes()];
            let pixels = 3840 * 1920;
            for i in 0..pixels * 3 / 2 {
                let level = match i {
                    i if i < pixels => 255.0,
                    i if i < pixels * 5 / 4 => 40.0,
                    _ => 220.0,
                };
                S::put(&mut frame, i, level / S::STEP);
            }
            let small = filter.small::<S>(&frame);
            for (plane, level) in [255.0, 40.0, 220.0].into_iter().enumerate() {
                let row = small.row(plane, 5);
                assert!(
                    row.iter().all(|v| (v - level).abs() < 0.3),
                    "{plane}: {}",
                    row[0]
                );
            }
        }
        check::<EightBits>(Defringer::new(3840, 1920).unwrap());
        check::<TenBits>(Defringer::new(3840, 1920).unwrap().with_ten_bits());
    }

    #[test]
    fn a_blue_rim_goes_away_at_each_size_and_the_luma_does_not_change() {
        fn check<S: Samples>(mut filter: Defringer, n: usize) {
            let (w, h) = (filter.width, filter.height);
            let before = lamps::<S>(w, h, n);
            let mut after = before.clone();
            filter.apply(&mut after).unwrap();
            assert!(before[..w * h * S::BYTES] == after[..w * h * S::BYTES]);
            let [u, v] = colour::<S>(&before, &before, w, h);
            let [new_u, new_v] = colour::<S>(&before, &after, w, h);
            assert!(new_u < 0.6 * u, "{w}: {u} -> {new_u}");
            // V has its own change: it goes up.
            assert!((v + 3.0..v + 15.0).contains(&new_v), "{w}: {v} -> {new_v}");
        }
        check::<EightBits>(Defringer::new(1920, 960).unwrap(), 1);
        check::<EightBits>(Defringer::new(3840, 1920).unwrap(), 2);
        check::<TenBits>(Defringer::new(3840, 1920).unwrap().with_ten_bits(), 2);
        // 3 pixels of the frame for one pixel of the network, and a size that is not a multiple of it.
        check::<EightBits>(Defringer::new(5764, 2882).unwrap(), 3);
    }

    #[test]
    fn a_frame_without_fringes_does_not_change() {
        let mut filter = Defringer::new(640, 320).unwrap();
        // Grey rows, with a wide blue area at the right.
        let mut frame: Vec<u8> = (0..640 * 320).map(|i| (i / 640 / 2) as u8 + 20).collect();
        frame.extend((0..320 * 160).map(|i| if i % 320 > 200 { 170 } else { 128 }));
        frame.extend(vec![128; 320 * 160]);
        let before = frame.clone();
        filter.apply(&mut frame).unwrap();
        assert!(before == frame);
    }

    #[test]
    fn the_switch_fades_and_does_not_jump() {
        let mut switch = Switch::default();
        // The first frame has no frame before it: no fade.
        assert_eq!(switch.next(1.0), 1.0);
        assert_eq!(switch.next(0.0), 1.0 - Switch::STEP);
        for _ in 0..40 {
            switch.next(0.0);
        }
        assert_eq!(switch.next(0.0), 0.0);
        assert_eq!(switch.next(1.0), Switch::STEP);
    }

    #[test]
    fn a_wrong_size_gives_an_error() {
        assert!(Defringer::new(0, 0).is_err());
        assert!(Defringer::new(641, 320).is_err());
        assert!(Defringer::new(usize::MAX - 1, 320).is_err());
        assert!(Defringer::new(640, 320)
            .unwrap()
            .apply(&mut [0; 9])
            .is_err());
        // The smallest frame.
        Defringer::new(2, 2).unwrap().apply(&mut [0; 6]).unwrap();
    }
}
