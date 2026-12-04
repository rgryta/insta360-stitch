// PROTOTYPE: the video stitch of FrameStitcher::stitch_yuv420_full on the GPU, with the grid of `FrameStitcher::grid`
// and the gains of `FrameStitcher::fused` made on the GPU too. The lens model functions are those of photo.wgsl.

struct Params {
    width: u32,   // output width (luma)
    height: u32,  // output height (luma)
    size: u32,    // lens size (luma)
    step: u32,    // grid step
    gw: u32,      // grid points in a row
    gh: u32,      // grid rows
    pad0: u32,
    pad1: u32,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> src: array<u32>;
// 13 floats for each grid point: u0, v0, u1, v1, alpha, in0, in1, gains lens 0 (rgb), gains lens 1 (rgb).
@group(0) @binding(2) var<storage, read_write> grid: array<f32>;
@group(0) @binding(3) var<storage, read_write> cells_on: array<u32>;
@group(0) @binding(4) var<storage, read_write> out: array<u32>;
// The model (head as in photo.wgsl), the grid angles, the alpha map and the lens masks: one time for each video.
@group(0) @binding(5) var<storage, read> t: array<f32>;
// For each frame: the rotations, the flags, the seam flow and the colour gains (see FRAME_*).
@group(0) @binding(6) var<storage, read> fr: array<f32>;

const WIDE: u32 = 13u;
const PI: f32 = 3.14159265358979;
const TAU: f32 = 6.28318530717959;
const GW: u32 = 200u;
const GH: u32 = 100u;
const MASK: u32 = 800u;
const ROT: u32 = 9u;
const CENTRE: u32 = 27u;
const HALF_FOV: u32 = 31u;
const BLEND_SIZE: u32 = 32u;
const RADIUS: u32 = 33u;
const POLY: u32 = 35u;
const POLY_FOV: u32 = 40u;
const MEI: u32 = 48u;
const FLAGS: u32 = 80u;
const HEAD: u32 = 128u;
// The fields of `fr`.
const F_CENTRE: u32 = 0u;
const F_ROWS: u32 = 9u;      // number of row rotations of lens 0 and lens 1
const F_FLOW: u32 = 11u;     // 1: seam flow
const F_FUSION: u32 = 12u;   // 1: colour fusion
const F_MAPS: u32 = 16u;     // flow du0, dv0, du1, dv1 (GW x GH each), then gains lens 0, lens 1 (3 x GW x GH each)
const GAIN_EPSILON: f32 = 0.001;

fn col_at() -> u32 { return HEAD; }
fn row_at() -> u32 { return HEAD + 2u * params.gw; }
fn alpha_at() -> u32 { return row_at() + 2u * params.gh; }
fn mask_at() -> u32 { return alpha_at() + GW * GH; }
fn flow_at() -> u32 { return F_MAPS; }
fn gain_at() -> u32 { return F_MAPS + 4u * GW * GH; }
fn rows_at() -> u32 { return gain_at() + 6u * GW * GH; }

fn mat(at: u32, v: vec3f) -> vec3f {
    return vec3f(
        t[at] * v.x + t[at + 1u] * v.y + t[at + 2u] * v.z,
        t[at + 3u] * v.x + t[at + 4u] * v.y + t[at + 5u] * v.z,
        t[at + 6u] * v.x + t[at + 7u] * v.y + t[at + 8u] * v.z,
    );
}

fn fmat(at: u32, v: vec3f) -> vec3f {
    return vec3f(
        fr[at] * v.x + fr[at + 1u] * v.y + fr[at + 2u] * v.z,
        fr[at + 3u] * v.x + fr[at + 4u] * v.y + fr[at + 5u] * v.z,
        fr[at + 6u] * v.x + fr[at + 7u] * v.y + fr[at + 8u] * v.z,
    );
}

// Bilinear sample of a map of sx x sy values at t[at..] (or fr[at..] if `frame`), as blend::bilinear.
fn bilinear(frame: bool, at: u32, sx: u32, sy: u32, x_in: f32, y_in: f32, wrap: bool) -> f32 {
    var x = x_in;
    if (wrap) {
        x = x - floor(x / f32(sx)) * f32(sx);
        if (x >= f32(sx)) { x = 0.0; }
    } else {
        x = clamp(x, 0.0, f32(sx - 1u));
    }
    let y = clamp(y_in, 0.0, f32(sy - 1u));
    let x0 = u32(floor(x));
    let y0 = u32(floor(y));
    let fx = x - f32(x0);
    let fy = y - f32(y0);
    var x1 = min(x0 + 1u, sx - 1u);
    if (wrap) { x1 = (x0 + 1u) % sx; }
    let y1 = min(y0 + 1u, sy - 1u);
    var a: f32; var b: f32; var c: f32; var d: f32;
    if (frame) {
        a = fr[at + y0 * sx + x0]; b = fr[at + y0 * sx + x1]; c = fr[at + y1 * sx + x0]; d = fr[at + y1 * sx + x1];
    } else {
        a = t[at + y0 * sx + x0]; b = t[at + y0 * sx + x1]; c = t[at + y1 * sx + x0]; d = t[at + y1 * sx + x1];
    }
    return (a * (1.0 - fx) + b * fx) * (1.0 - fy) + (c * (1.0 - fx) + d * fx) * fy;
}

fn grid_position(d: vec3f) -> vec2f {
    let q = vec3f(-d.z, -d.x, d.y);
    let theta = acos(clamp(q.z / length(q), -1.0, 1.0));
    var phi = atan2(q.y, q.x);
    if (phi < 0.0) { phi = phi + TAU; }
    var c = f32(GW) * (1.0 - phi / TAU);
    c = c - floor(c / f32(GW)) * f32(GW);
    return vec2f(theta * f32(GH - 1u) / PI, c);
}

fn blend_weight_at(d: vec3f, u0: f32, v0: f32, u1: f32, v1: f32) -> f32 {
    let g = grid_position(d);
    let alpha = bilinear(false, alpha_at(), GW, GH, g.y, g.x, true);
    let s = f32(MASK) / t[BLEND_SIZE];
    let m0 = bilinear(false, mask_at(), MASK, MASK, (u0 + 0.5) * s - 0.5, (v0 + 0.5) * s - 0.5, false);
    let m1 = bilinear(false, mask_at() + MASK * MASK, MASK, MASK, (u1 + 0.5) * s - 0.5, (v1 + 0.5) * s - 0.5, false);
    let left = alpha * m0;
    let right = (1.0 - alpha) * m1;
    if (left > 0.0 || right > 0.0) {
        return left / (left + right);
    }
    return alpha;
}

fn lens_ray(l: u32, pos: vec3f) -> vec3f {
    let r = mat(ROT + 9u * l, pos);
    let phi = degrees(atan2(length(r.xy), r.z));
    var o: vec2f;
    if (t[FLAGS] > 0.5) {
        let m = MEI + 16u * l;
        let z = r.z + t[m] * length(r);
        let x = r.x / z;
        let y = r.y / z;
        let r2 = x * x + y * y;
        let k = m + 3u;
        let radial = 1.0 + r2 * (t[k] + r2 * (t[k + 1u] + r2 * (t[k + 2u] + r2 * (t[k + 3u] + r2 * t[k + 4u]))));
        let a = t[k + 5u] + t[k + 7u] * r2;
        let b = t[k + 6u] + t[k + 8u] * r2;
        let xd = x * radial + a * (r2 + 2.0 * x * x) + 2.0 * x * y * b + t[k + 9u] * r2 + t[k + 11u] * r2 * r2;
        let yd = y * radial + b * (r2 + 2.0 * y * y) + 2.0 * x * y * a + t[k + 10u] * r2 + t[k + 12u] * r2 * r2;
        o = vec2f(t[m + 1u] * xd, t[m + 2u] * yd);
    } else {
        let c = POLY;
        let poly = t[c] + phi * (t[c + 1u] + phi * (t[c + 2u] + phi * (t[c + 3u] + phi * t[c + 4u])));
        let rr = poly / t[POLY_FOV] * t[RADIUS + l];
        let theta = atan2(r.y, r.x);
        o = vec2f(rr * cos(theta), rr * sin(theta));
    }
    return vec3f(o.x + t[CENTRE + 2u * l], o.y + t[CENTRE + 2u * l + 1u], phi);
}

// FusionMaps::gains_at for lens l.
fn gains(l: u32, d: vec3f) -> vec3f {
    let q = vec3f(-d.z, -d.x, d.y);
    let theta = acos(clamp(q.z, -1.0, 1.0));
    var phi = atan2(q.y, q.x);
    if (phi < 0.0) { phi = phi + TAU; }
    let r = clamp(theta * f32(GH - 1u) / PI, 0.0, f32(GH - 1u));
    let c = phi * f32(GW) / TAU;
    let r0 = u32(floor(r));
    let c0 = u32(floor(c));
    let fr_ = r - f32(r0);
    let fc = c - f32(c0);
    let r1 = min(r0 + 1u, GH - 1u);
    let base = gain_at() + l * GW * GH * 3u;
    var g: vec3f;
    for (var k = 0u; k < 3u; k++) {
        let a = fr[base + (r0 * GW + c0 % GW) * 3u + k];
        let b = fr[base + (r0 * GW + (c0 + 1u) % GW) * 3u + k];
        let c2 = fr[base + (r1 * GW + c0 % GW) * 3u + k];
        let d2 = fr[base + (r1 * GW + (c0 + 1u) % GW) * 3u + k];
        let top = a * (1.0 - fc) + b * fc;
        let bottom = c2 * (1.0 - fc) + d2 * fc;
        g[k] = top * (1.0 - fr_) + bottom * fr_;
    }
    return g;
}

// row_rotation of lens l at fraction f, applied to pos.
fn row_ray(l: u32, f: f32, pos: vec3f) -> vec3f {
    let n0 = u32(fr[F_ROWS]);
    let n = u32(fr[F_ROWS + l]);
    let first = rows_at() + select(0u, 9u * n0, l == 1u);
    let x = f * f32(n - 1u);
    let i = min(u32(x), n - 2u);
    let w = x - f32(i);
    let a = fmat(first + 9u * i, pos);
    let b = fmat(first + 9u * (i + 1u), pos);
    // The matrices are interpolated linearly: the product with pos is linear in the matrix.
    return a * (1.0 - w) + b * w;
}

// FrameStitcher::grid and the gains of FrameStitcher::fused: one grid point.
@compute @workgroup_size(64)
fn make_grid(@builtin(global_invocation_id) id: vec3<u32>) {
    let k = id.x;
    if k >= params.gw * params.gh { return; }
    let j = k / params.gw;
    let i = k % params.gw;
    let rs = vec2f(t[row_at() + 2u * j], t[row_at() + 2u * j + 1u]);
    let cs = vec2f(t[col_at() + 2u * i], t[col_at() + 2u * i + 1u]);
    let pos = vec3f(-rs.x * cs.x, rs.y, rs.x * cs.y);
    let d = fmat(F_CENTRE, pos);
    let l0 = lens_ray(0u, d);
    let l1 = lens_ray(1u, d);
    var p: array<f32, 13>;
    p[0] = l0.x; p[1] = l0.y; p[2] = l1.x; p[3] = l1.y;
    p[4] = blend_weight_at(d, l0.x, l0.y, l1.x, l1.y);
    p[5] = t[HALF_FOV] - l0.z;
    p[6] = t[HALF_FOV] - l1.z;
    let size = f32(params.size);
    let centre = array<vec3f, 2>(l0, l1);
    for (var l = 0u; l < 2u; l++) {
        if fr[F_ROWS + l] < 2.0 { continue; }
        let f = clamp(centre[l].y / size, 0.0, 1.0);
        let r = lens_ray(l, row_ray(l, f, pos));
        p[2u * l] = r.x;
        p[2u * l + 1u] = r.y;
        p[5u + l] = t[HALF_FOV] - r.z;
    }
    // SeamFlow::shift: 0 at more than 12 degrees from the seam circle.
    if fr[F_FLOW] > 0.5 && abs(d.z) <= 0.20791169081775934 {
        let g = grid_position(d);
        let f = flow_at();
        let s0 = vec2f(bilinear(true, f, GW, GH, g.y, g.x, true), bilinear(true, f + GW * GH, GW, GH, g.y, g.x, true));
        let s1 = vec2f(bilinear(true, f + 2u * GW * GH, GW, GH, g.y, g.x, true), bilinear(true, f + 3u * GW * GH, GW, GH, g.y, g.x, true));
        p[0] += s0.x; p[1] += s0.y; p[2] += s1.x; p[3] += s1.y;
        p[4] = blend_weight_at(d, l0.x + s0.x, l0.y + s0.y, l1.x + s1.x, l1.y + s1.y);
    }
    var g0 = vec3f(1.0);
    var g1 = vec3f(1.0);
    if fr[F_FUSION] > 0.5 {
        g0 = gains(0u, d);
        g1 = gains(1u, d);
    }
    p[7] = g0.x; p[8] = g0.y; p[9] = g0.z; p[10] = g1.x; p[11] = g1.y; p[12] = g1.z;
    for (var n = 0u; n < WIDE; n++) {
        grid[k * WIDE + n] = p[n];
    }
}

fn changed(k: u32) -> bool {
    for (var n = 7u; n < WIDE; n++) {
        if abs(grid[k * WIDE + n] - 1.0) > GAIN_EPSILON { return true; }
    }
    return false;
}

// The active cells of the colour fusion: one cell.
@compute @workgroup_size(64)
fn make_cells(@builtin(global_invocation_id) id: vec3<u32>) {
    let cells = params.gw - 1u;
    let c = id.x;
    if c >= cells * (params.gh - 1u) { return; }
    let j = c / cells;
    let i = c % cells;
    let gw = params.gw;
    let on = fr[F_FUSION] > 0.5 && (changed(j * gw + i) || changed(j * gw + i + 1u) || changed((j + 1u) * gw + i) || changed((j + 1u) * gw + i + 1u));
    cells_on[c] = select(0u, 1u, on);
}

fn byte_at(b: u32) -> f32 {
    return f32((src[b >> 2u] >> ((b & 3u) * 8u)) & 255u);
}

// Bilinear sample of the plane at byte `base`, `size` x `size`, at (u, v). Edges repeat.
fn sample(base: u32, size: u32, u_in: f32, v_in: f32) -> f32 {
    let m = f32(size - 1u);
    let u = clamp(u_in, 0.0, m);
    let v = clamp(v_in, 0.0, m);
    let x = u32(u);
    let y = u32(v);
    let x1 = min(x + 1u, size - 1u);
    let y1 = min(y + 1u, size - 1u);
    let fx = u - f32(x);
    let fy = v - f32(y);
    let p00 = byte_at(base + y * size + x);
    let p10 = byte_at(base + y * size + x1);
    let p01 = byte_at(base + y1 * size + x);
    let p11 = byte_at(base + y1 * size + x1);
    return (p00 * (1.0 - fx) + p10 * fx) * (1.0 - fy) + (p01 * (1.0 - fx) + p11 * fx) * fy;
}

fn blend_weight(valid0: bool, valid1: bool, alpha: f32) -> f32 {
    var w0 = 0.0;
    var w1 = 0.0;
    if valid0 { w0 = alpha; }
    if valid1 { w1 = 1.0 - alpha; }
    if w0 + w1 > 0.0 { return w0 / (w0 + w1); }
    if valid0 { return 1.0; }
    return 0.0;
}

fn g(k: u32, i: u32) -> f32 {
    return grid[k * WIDE + i];
}

struct Wide { p: array<f32, 13> }

// The interpolated grid at luma position (x, y), as grid_line, then along the row.
fn point(x: f32, y: f32) -> Wide {
    let s = f32(params.step);
    let j = min(u32(y / s), params.gh - 2u);
    let fy = y / s - f32(j);
    let i = min(u32(x / s), params.gw - 2u);
    let fx = (x - f32(i) * s) / s;
    var w: Wide;
    for (var k = 0u; k < WIDE; k++) {
        let a = g(j * params.gw + i, k) + (g((j + 1u) * params.gw + i, k) - g(j * params.gw + i, k)) * fy;
        let b = g(j * params.gw + i + 1u, k) + (g((j + 1u) * params.gw + i + 1u, k) - g(j * params.gw + i + 1u, k)) * fy;
        w.p[k] = a + (b - a) * fx;
    }
    return w;
}

fn blend(w: Wide, plane0: u32, plane1: u32, size: u32, chroma: bool) -> f32 {
    var u0 = w.p[0]; var v0 = w.p[1]; var u1 = w.p[2]; var v1 = w.p[3];
    if chroma {
        u0 = u0 * 0.5; v0 = (v0 - 0.5) * 0.5; u1 = u1 * 0.5; v1 = (v1 - 0.5) * 0.5;
    }
    let weight = blend_weight(w.p[5] > 0.0, w.p[6] > 0.0, w.p[4]);
    if weight >= 1.0 { return sample(plane0, size, u0, v0); }
    if weight <= 0.0 { return sample(plane1, size, u1, v1); }
    return sample(plane0, size, u0, v0) * weight + sample(plane1, size, u1, v1) * (1.0 - weight);
}

fn rgb(l: u32, u: f32, v: f32) -> vec3<f32> {
    let size = params.size;
    let half = size / 2u;
    let luma = size * size;
    let chroma = half * half;
    let y = sample(l * luma, size, u, v);
    let cb = sample(2u * luma + l * chroma, half, u * 0.5, (v - 0.5) * 0.5) - 128.0;
    let cr = sample(2u * luma + 2u * chroma + l * chroma, half, u * 0.5, (v - 0.5) * 0.5) - 128.0;
    return vec3<f32>(y + 1.5748 * cr, y - 0.18732 * cb - 0.46812 * cr, y + 1.8556 * cb);
}

fn colour(w: Wide, l: u32) -> vec3<f32> {
    let c = clamp(rgb(l, w.p[2u * l], w.p[2u * l + 1u]), vec3<f32>(0.0), vec3<f32>(255.0));
    let gain = vec3<f32>(w.p[7u + 3u * l], w.p[8u + 3u * l], w.p[9u + 3u * l]);
    return clamp((c + 255.0) * gain - 255.0, vec3<f32>(0.0), vec3<f32>(255.0));
}

fn fused(w: Wide) -> vec3<f32> {
    let weight = blend_weight(w.p[5] > 0.0, w.p[6] > 0.0, w.p[4]);
    var c: vec3<f32>;
    if weight >= 1.0 {
        c = colour(w, 0u);
    } else if weight <= 0.0 {
        c = colour(w, 1u);
    } else {
        c = colour(w, 0u) * weight + colour(w, 1u) * (1.0 - weight);
    }
    let y = 0.2126 * c.x + 0.7152 * c.y + 0.0722 * c.z;
    return vec3<f32>(y, (c.z - y) / 1.8556 + 128.0, (c.x - y) / 1.5748 + 128.0);
}

fn is_active(x: u32, cy: u32) -> bool {
    let s = params.step;
    let cells = params.gw - 1u;
    let rows = params.gh - 1u;
    let i = min(x / s, cells - 1u);
    let j0 = min((2u * cy) / s, rows - 1u);
    let j1 = min((2u * cy + 1u) / s, rows - 1u);
    return cells_on[j0 * cells + i] != 0u || cells_on[j1 * cells + i] != 0u;
}

fn to_byte(v: f32) -> u32 {
    return u32(clamp(v + 0.5, 0.0, 255.0));
}

@compute @workgroup_size(64)
fn luma(@builtin(global_invocation_id) id: vec3<u32>) {
    let x0 = id.x * 4u;
    let y = id.y;
    if x0 >= params.width || y >= params.height { return; }
    let size = params.size;
    var word = 0u;
    for (var k = 0u; k < 4u; k++) {
        let x = x0 + k;
        let w = point(f32(x), f32(y));
        var v: u32;
        if is_active(x, y / 2u) {
            v = to_byte(fused(w).x);
        } else {
            v = u32(blend(w, 0u, size * size, size, false) + 0.5);
        }
        word |= v << (8u * k);
    }
    out[(y * params.width + x0) / 4u] = word;
}

@compute @workgroup_size(64)
fn chroma(@builtin(global_invocation_id) id: vec3<u32>) {
    let cw = params.width / 2u;
    let x0 = id.x * 4u;
    let cy = id.y;
    if x0 >= cw || cy >= params.height / 2u { return; }
    let size = params.size;
    let half = size / 2u;
    let luma = size * size;
    let chroma = half * half;
    var wb = 0u;
    var wr = 0u;
    for (var k = 0u; k < 4u; k++) {
        let x = x0 + k;
        let lx = 2u * x;
        var b: u32;
        var r: u32;
        if is_active(lx, cy) {
            let c0 = fused(point(f32(lx), f32(2u * cy)));
            let c1 = fused(point(f32(lx), f32(2u * cy + 1u)));
            b = to_byte((c0.y + c1.y) / 2.0);
            r = to_byte((c0.z + c1.z) / 2.0);
        } else {
            let w = point(f32(lx), 2.0 * f32(cy) + 0.5);
            b = u32(blend(w, 2u * luma, 2u * luma + chroma, half, true) + 0.5);
            r = u32(blend(w, 2u * luma + 2u * chroma, 2u * luma + 3u * chroma, half, true) + 0.5);
        }
        wb |= b << (8u * k);
        wr |= r << (8u * k);
    }
    let plane = params.width * params.height;
    out[(plane + cy * cw + x0) / 4u] = wb;
    out[(plane + plane / 4u + cy * cw + x0) / 4u] = wr;
}
