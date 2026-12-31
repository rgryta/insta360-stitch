//! This module stitches photos pixel by pixel.

use crate::error::{invalid, unsupported, Result};
use crate::fusion::{photo_fusion_maps, FusionMaps};
use crate::lens::{blend_weight, column_angles, direction, row_angle, LensModel};
use crate::math::apply;
use crate::seamflow::{photo_scale, SeamFlow};

#[cfg(feature = "parallel")]
use rayon::prelude::*;

/// An interleaved 8-bit image: 1 or 2 channels (grey), or RGB / RGBA. With 3 or 4 channels, the stitch matches the
/// colours of the two lenses at the seam (as Insta360 Studio), and that needs RGB.
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub data: &'a [u8],
}

/// Checks the layout of a raw photo. The two fisheye circles are side by side, and each lens crop is `height` x `height`.
pub fn check_photo_layout(width: usize, height: usize) -> Result<()> {
    if height == 0 || height.checked_mul(2) != Some(width) {
        return unsupported(format!("unexpected .insp layout {width}x{height}"));
    }
    Ok(())
}

pub(crate) fn check_source(source: &Image) -> Result<()> {
    check_photo_layout(source.width, source.height)?;
    let size = source
        .width
        .checked_mul(source.height)
        .and_then(|pixels| pixels.checked_mul(source.channels));
    if !(1..=4).contains(&source.channels) || size != Some(source.data.len()) {
        return invalid("image data does not match its dimensions");
    }
    Ok(())
}

/// Bilinear sample of lens `lens` of a photo at (u, v) (lens crop pixels). A neighbor pixel outside the lens crop is
/// black. Gives `false` for NaN (outside the lens).
fn sample(source: &Image, lens: usize, u: f32, v: f32, into: &mut [f32; 4]) -> bool {
    let (width, height, channels) = (source.width, source.height, source.channels);
    *into = [0.0; 4];
    if u.is_nan() {
        return false;
    }
    // Far outside the crop (a crafted calibration): all neighbours are black. The integer sums below would overflow.
    if !(u > -1.0 && v > -1.0 && u < height as f32 && v < height as f32) {
        return true;
    }
    let (x0, y0) = (u.floor(), v.floor());
    let (fx, fy) = (u - x0, v - y0);
    let (x0, y0) = (x0 as isize, y0 as isize);
    for (dx, dy, weight) in [
        (0, 0, (1.0 - fx) * (1.0 - fy)),
        (1, 0, fx * (1.0 - fy)),
        (0, 1, (1.0 - fx) * fy),
        (1, 1, fx * fy),
    ] {
        let (x, y) = (x0 + dx, y0 + dy);
        if x < 0 || x >= height as isize || y < 0 || y >= height as isize {
            continue;
        }
        let i = (y as usize * width + x as usize + lens * height) * channels;
        for (value, &byte) in into.iter_mut().zip(&source.data[i..i + channels.min(4)]) {
            *value += f32::from(byte) * weight;
        }
    }
    true
}

/// The colour fusion of an RGB or RGBA photo; `None` for grey. As Studio, the band images come from the lens maps
/// of the seam flow (without a seam flow: the grid table of the model).
fn photo_fusion(source: &Image, model: &LensModel, flow: Option<&SeamFlow>) -> Option<FusionMaps> {
    (source.channels >= 3).then(|| {
        let table;
        let lens = match flow {
            Some(flow) => flow.lens_maps(),
            None => {
                let size = source.height as f64;
                table = crate::seamflow::grid_table(model, size, photo_scale(size));
                &table
            }
        };
        photo_fusion_maps(model, source.height, lens, |x, y| {
            let p = &source.data[(y * source.width + x) * source.channels..];
            [p[0], p[1], p[2]]
        })
    })
}

/// The colour fusion and the seam flow of one photo with one lens model (as Studio, one time for each photo).
/// Make it one time, and give it to [`stitch_photo_band`] for each band of the photo.
pub struct PhotoSeam {
    pub(crate) fusion: Option<FusionMaps>,
    pub(crate) flow: Option<SeamFlow>,
}

impl PhotoSeam {
    pub fn new(source: &Image, model: &LensModel) -> Result<Self> {
        check_source(source)?;
        // Studio makes the grey frame with OpenCV (RGB2GRAY: fixed point, 14 fraction bits).
        let flow = SeamFlow::new(model, source.height as f64, |x, y| {
            let p = &source.data[(y * source.width + x) * source.channels..];
            if source.channels >= 3 {
                crate::hdr::luma(p)
            } else {
                p[0]
            }
        });
        Ok(PhotoSeam {
            fusion: photo_fusion(source, model, flow.as_ref()),
            flow,
        })
    }
}

/// Makes one output row of the stitched photo. The size and channels are the same as the source.
/// `columns` are the [`column_angles`] of the source width.
fn stitch_row(
    source: &Image,
    model: &LensModel,
    seam: &PhotoSeam,
    y: usize,
    columns: &[(f64, f64)],
    out: &mut [u8],
) {
    let row = row_angle(y, source.height);
    for (&column, out) in columns.iter().zip(out.chunks_exact_mut(source.channels)) {
        let pos = direction(row, column);
        let d = apply(&model.level, &pos);
        let shift = seam.flow.as_ref().and_then(|f| f.shift(&d));
        let moved = |l: usize, (u, v): (f32, f32)| match shift {
            Some(shift) => (u + shift[l].0, v + shift[l].1),
            None => (u, v),
        };
        let gain = seam.fusion.as_ref().map(|fusion| fusion.gain_at(&d));
        // The colour of lens `l` at a position, and `false` outside the lens.
        let colour = |l: usize, (u, v): (f32, f32)| {
            let mut c = [0f32; 4];
            let valid = sample(source, l, u, v, &mut c);
            if let Some(gain) = &gain {
                // As the Insta360 shader: c' = (c + 1) * gain - 1 on colours of 0 to 1, before the blend.
                for (c, g) in c.iter_mut().zip(gain(l)) {
                    *c = ((*c + 255.0) * g - 255.0).clamp(0.0, 255.0);
                }
            }
            (c, valid)
        };
        // Only one lens gives most of the pixels: the other lens needs no work.
        let only = match model.blend.as_ref().map(|blend| blend.alpha_at(&d)) {
            Some(1.0) => Some(0),
            Some(0.0) => Some(1),
            _ => None,
        };
        if let Some(l) = only {
            let uv = model.visible(model.lens_ray(l, &pos));
            if !uv.0.is_nan() {
                let (c, _) = colour(l, moved(l, uv));
                for (out, c) in out.iter_mut().zip(c) {
                    *out = (c + 0.5) as u8;
                }
                continue;
            }
        }
        let (uv, mut alpha) = model.pixel(&pos);
        let uv = [moved(0, uv[0]), moved(1, uv[1])];
        // The shader samples the lens masks at the moved positions.
        if let (Some(blend), true, false) = (
            &model.blend,
            shift.is_some(),
            uv[0].0.is_nan() || uv[1].0.is_nan(),
        ) {
            let pos = uv.map(|(u, v)| (f64::from(u), f64::from(v)));
            alpha = blend.weight(&d, pos) as f32;
        }
        let ((a, valid0), (b, valid1)) = (colour(0, uv[0]), colour(1, uv[1]));
        let weight = blend_weight(valid0, valid1, alpha);
        for (out, (a, b)) in out.iter_mut().zip(a.into_iter().zip(b)) {
            *out = (a * weight + b * (1.0 - weight) + 0.5) as u8;
        }
    }
}

pub(crate) fn check_band(source: &Image, first_row: usize, out: &[u8]) -> Result<()> {
    check_source(source)?;
    let row_len = source.width * source.channels;
    let end = first_row.checked_add(out.len() / row_len);
    if !out.len().is_multiple_of(row_len) || end.is_none_or(|end| end > source.height) {
        return invalid("the band is outside the photo, or it is not full rows");
    }
    Ok(())
}

/// Stitches the rows `first_row..first_row + n` of a raw photo into `out`, with the seam of this photo and model.
/// `out` must contain exactly n full rows, with the same width and channels as `source`.
pub fn stitch_photo_band(
    source: &Image,
    model: &LensModel,
    seam: &PhotoSeam,
    first_row: usize,
    out: &mut [u8],
) -> Result<()> {
    check_band(source, first_row, out)?;
    let row_len = source.width * source.channels;
    let columns = &column_angles(source.width);
    let stitch = |(i, row)| stitch_row(source, model, seam, first_row + i, columns, row);
    #[cfg(feature = "parallel")]
    out.par_chunks_mut(row_len).enumerate().for_each(stitch);
    #[cfg(not(feature = "parallel"))]
    out.chunks_mut(row_len).enumerate().for_each(stitch);
    Ok(())
}

/// Stitches a raw photo into a new buffer.
pub fn stitch_photo(source: &Image, model: &LensModel) -> Result<Vec<u8>> {
    let mut out = vec![0; source.data.len()];
    stitch_photo_band(source, model, &PhotoSeam::new(source, model)?, 0, &mut out)?;
    Ok(out)
}

/// The largest output width of a video.
pub const MAX_VIDEO_WIDTH: usize = 16384;

/// yuv420p needs an even height, thus the width (two times the height) must be a multiple of 4.
pub(crate) fn check_width(width: usize) -> Result<()> {
    if width == 0 || !width.is_multiple_of(4) || width > MAX_VIDEO_WIDTH {
        return invalid(format!(
            "the output width must be a multiple of 4 and at most {MAX_VIDEO_WIDTH}, not {width}"
        ));
    }
    Ok(())
}
