// The photo stitch on the GPU (see photo_gpu.rs). One invocation makes 4 output pixels of one row: 12 bytes, thus
// 3 full words. The steps are the steps of `stitch_row` in stitch.rs, in f32.

struct P {
    width: u32,
    height: u32,
    first_row: u32,
    rows: u32,
}

@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> src0: array<u32>;
@group(0) @binding(2) var<storage, read> src1: array<u32>;
@group(0) @binding(3) var<storage, read> t: array<f32>;
@group(0) @binding(4) var<storage, read_write> out: array<u32>;

const PI: f32 = 3.14159265358979;
const TAU: f32 = 6.28318530717959;
const GW: u32 = 200u;
const GH: u32 = 100u;
const MASK: u32 = 800u;
// The fields of the head of the table `t` (see `table` in photo_gpu.rs).
const LEVEL: u32 = 0u;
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

fn col_at() -> u32 { return HEAD; }
fn row_at() -> u32 { return HEAD + 2u * p.width; }
fn alpha_at() -> u32 { return row_at() + 2u * p.height; }
fn mask_at() -> u32 { return alpha_at() + GW * GH; }
fn flow_at() -> u32 { return mask_at() + 2u * MASK * MASK; }
fn gain_at() -> u32 { return flow_at() + 4u * GW * GH; }

fn mat(at: u32, v: vec3f) -> vec3f {
    return vec3f(
        t[at] * v.x + t[at + 1u] * v.y + t[at + 2u] * v.z,
        t[at + 3u] * v.x + t[at + 4u] * v.y + t[at + 5u] * v.z,
        t[at + 6u] * v.x + t[at + 7u] * v.y + t[at + 8u] * v.z,
    );
}

// Bilinear sample of a map of sx x sy values at t[at..], as blend::bilinear.
fn bilinear(at: u32, sx: u32, sy: u32, x_in: f32, y_in: f32, wrap: bool) -> f32 {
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
    let a = t[at + y0 * sx + x0];
    let b = t[at + y0 * sx + x1];
    let c = t[at + y1 * sx + x0];
    let d = t[at + y1 * sx + x1];
    return (a * (1.0 - fx) + b * fx) * (1.0 - fy) + (c * (1.0 - fx) + d * fx) * fy;
}

// (row, column) of the camera-frame direction d on the 200 x 100 grid (blend::grid_position).
fn grid_position(d: vec3f) -> vec2f {
    let q = vec3f(-d.z, -d.x, d.y);
    let theta = acos(clamp(q.z / length(q), -1.0, 1.0));
    var phi = atan2(q.y, q.x);
    if (phi < 0.0) { phi = phi + TAU; }
    var c = f32(GW) * (1.0 - phi / TAU);
    c = c - floor(c / f32(GW)) * f32(GW);
    return vec2f(theta * f32(GH - 1u) / PI, c);
}

// Blend::weight.
fn blend_weight_at(d: vec3f, u0: f32, v0: f32, u1: f32, v1: f32) -> f32 {
    let g = grid_position(d);
    let alpha = bilinear(alpha_at(), GW, GH, g.y, g.x, true);
    let s = f32(MASK) / t[BLEND_SIZE];
    let m0 = bilinear(mask_at(), MASK, MASK, (u0 + 0.5) * s - 0.5, (v0 + 0.5) * s - 0.5, false);
    let m1 = bilinear(mask_at() + MASK * MASK, MASK, MASK, (u1 + 0.5) * s - 0.5, (v1 + 0.5) * s - 0.5, false);
    let left = alpha * m0;
    let right = (1.0 - alpha) * m1;
    if (left > 0.0 || right > 0.0) {
        return left / (left + right);
    }
    return alpha;
}

// LensModel::lens_ray: (u, v, phi in degrees) of the output direction `pos` in lens l.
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

fn byte_of(l: u32, i: u32) -> f32 {
    var w: u32;
    if (l == 0u) { w = src0[i >> 2u]; } else { w = src1[i >> 2u]; }
    return f32((w >> ((i & 3u) * 8u)) & 255u);
}

// Bilinear sample of lens l at (u, v); a neighbour outside the lens crop is black.
fn sample(l: u32, u: f32, v: f32) -> vec3f {
    let h = i32(p.height);
    let x0f = floor(u);
    let y0f = floor(v);
    let fx = u - x0f;
    let fy = v - y0f;
    let x0 = i32(x0f);
    let y0 = i32(y0f);
    var acc = vec3f(0.0);
    for (var k = 0; k < 4; k++) {
        let dx = k & 1;
        let dy = k >> 1;
        let x = x0 + dx;
        let y = y0 + dy;
        if (x < 0 || x >= h || y < 0 || y >= h) { continue; }
        var w = fx;
        if (dx == 0) { w = 1.0 - fx; }
        if (dy == 0) { w = w * (1.0 - fy); } else { w = w * fy; }
        let i = (u32(y) * p.height + u32(x)) * 3u;
        acc = acc + vec3f(byte_of(l, i), byte_of(l, i + 1u), byte_of(l, i + 2u)) * w;
    }
    return acc;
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
    let fr = r - f32(r0);
    let fc = c - f32(c0);
    let r1 = min(r0 + 1u, GH - 1u);
    let base = gain_at() + l * GW * GH * 3u;
    var g: vec3f;
    for (var k = 0u; k < 3u; k++) {
        let a = t[base + (r0 * GW + c0 % GW) * 3u + k];
        let b = t[base + (r0 * GW + (c0 + 1u) % GW) * 3u + k];
        let c2 = t[base + (r1 * GW + c0 % GW) * 3u + k];
        let d2 = t[base + (r1 * GW + (c0 + 1u) % GW) * 3u + k];
        let top = a * (1.0 - fc) + b * fc;
        let bottom = c2 * (1.0 - fc) + d2 * fc;
        g[k] = top * (1.0 - fr) + bottom * fr;
    }
    return g;
}

fn pixel(x: u32, y: u32) -> vec3f {
    let rs = vec2f(t[row_at() + 2u * y], t[row_at() + 2u * y + 1u]);
    let cs = vec2f(t[col_at() + 2u * x], t[col_at() + 2u * x + 1u]);
    let pos = vec3f(-rs.x * cs.x, rs.y, rs.x * cs.y);
    let d = mat(LEVEL, pos);
    let l0 = lens_ray(0u, pos);
    let l1 = lens_ray(1u, pos);
    var uv0 = l0.xy;
    var uv1 = l1.xy;
    let valid0 = l0.z <= t[HALF_FOV];
    let valid1 = l1.z <= t[HALF_FOV];
    var alpha = blend_weight_at(d, uv0.x, uv0.y, uv1.x, uv1.y);
    // SeamFlow::shift: the flow is 0 at more than 12 degrees from the seam circle (sin 12 degrees).
    if (t[FLAGS + 1u] > 0.5 && abs(d.z) <= 0.20791169081775934) {
        let g = grid_position(d);
        let f = flow_at();
        uv0 = uv0 + vec2f(bilinear(f, GW, GH, g.y, g.x, true), bilinear(f + GW * GH, GW, GH, g.y, g.x, true));
        uv1 = uv1 + vec2f(bilinear(f + 2u * GW * GH, GW, GH, g.y, g.x, true), bilinear(f + 3u * GW * GH, GW, GH, g.y, g.x, true));
        if (valid0 && valid1) {
            alpha = blend_weight_at(d, uv0.x, uv0.y, uv1.x, uv1.y);
        }
    }
    var a = vec3f(0.0);
    var b = vec3f(0.0);
    if (valid0) { a = sample(0u, uv0.x, uv0.y); }
    if (valid1) { b = sample(1u, uv1.x, uv1.y); }
    if (t[FLAGS + 2u] > 0.5) {
        a = clamp((a + 255.0) * gains(0u, d) - 255.0, vec3f(0.0), vec3f(255.0));
        b = clamp((b + 255.0) * gains(1u, d) - 255.0, vec3f(0.0), vec3f(255.0));
    }
    let w0 = select(0.0, alpha, valid0);
    let w1 = select(0.0, 1.0 - alpha, valid1);
    var w = 0.0;
    if (w0 + w1 > 0.0) { w = w0 / (w0 + w1); } else if (valid0) { w = 1.0; }
    return floor(a * w + b * (1.0 - w) + 0.5);
}

@compute @workgroup_size(64)
fn stitch(@builtin(global_invocation_id) id: vec3u) {
    let quads = p.width / 4u;
    if (id.x >= quads || id.y >= p.rows) { return; }
    let y = p.first_row + id.y;
    var bytes: array<u32, 12>;
    for (var k = 0u; k < 4u; k++) {
        let c = min(pixel(id.x * 4u + k, y), vec3f(255.0));
        bytes[k * 3u] = u32(c.x);
        bytes[k * 3u + 1u] = u32(c.y);
        bytes[k * 3u + 2u] = u32(c.z);
    }
    let o = (id.y * p.width * 3u + id.x * 12u) / 4u;
    for (var w = 0u; w < 3u; w++) {
        out[o + w] = bytes[w * 4u] | (bytes[w * 4u + 1u] << 8u) | (bytes[w * 4u + 2u] << 16u) | (bytes[w * 4u + 3u] << 24u);
    }
}
