struct View {
    yaw: f32,
    pitch: f32,
    // The tangent of half the field of view, in x and y.
    tan: vec2f,
    // 1: the planes Y, U and V (full range, BT.709). 0: `y` has the colours.
    yuv: u32,
}

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var pixels: sampler;
@group(0) @binding(2) var y: texture_2d<f32>;
@group(0) @binding(3) var u: texture_2d<f32>;
@group(0) @binding(4) var v: texture_2d<f32>;

struct Corner {
    @builtin(position) position: vec4f,
    @location(0) at: vec2f,
}

// One triangle that covers the view.
@vertex
fn corner(@builtin(vertex_index) i: u32) -> Corner {
    let at = vec2f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0);
    return Corner(vec4f(at, 0.0, 1.0), at);
}

@fragment
fn pixel(corner: Corner) -> @location(0) vec4f {
    // x to the right, y up, z to the front.
    let d = normalize(vec3f(corner.at * view.tan, 1.0));
    let up = d.y * cos(view.pitch) + d.z * sin(view.pitch);
    let front = d.z * cos(view.pitch) - d.y * sin(view.pitch);
    let pi = radians(180.0);
    let at = vec2f(
        0.5 + (atan2(d.x, front) + view.yaw) / (2.0 * pi),
        0.5 - asin(clamp(up, -1.0, 1.0)) / pi,
    );
    let first = textureSampleLevel(y, pixels, at, 0.0);
    if view.yuv == 0u {
        return vec4f(first.rgb, 1.0);
    }
    return vec4f(colour(first.r, at), 1.0);
}

// The colour of the place `at` with the luminance `luma`.
fn colour(luma: f32, at: vec2f) -> vec3f {
    let cb = textureSampleLevel(u, pixels, at, 0.0).r - 128.0 / 255.0;
    let cr = textureSampleLevel(v, pixels, at, 0.0).r - 128.0 / 255.0;
    let rgb = luma + vec3f(1.5748 * cr, -0.1873 * cb - 0.4681 * cr, 1.8556 * cb);
    return clamp(rgb, vec3f(0.0), vec3f(1.0));
}

struct LensCorner {
    @builtin(position) position: vec4f,
    // The place in the picture of lens 0 and in that of lens 1: 0 to 1.
    @location(0) at: vec4f,
    // Of lens 0.
    @location(1) weight: f32,
}

// A corner of the mesh.
@vertex
fn lens_corner(
    @location(0) position: vec2f,
    @location(1) at: vec4f,
    @location(2) weight: f32,
) -> LensCorner {
    return LensCorner(vec4f(position, 0.0, 1.0), at, weight);
}

// The colour of a lens. The texture has the two lens pictures, lens 0 on top.
fn lens(at: vec2f, number: f32) -> vec3f {
    // One pixel from the edge: else the colour of the other lens comes in.
    let edge = 2.0 / f32(textureDimensions(y).y);
    let inside = clamp(at, vec2f(edge), vec2f(1.0 - edge));
    let place = vec2f(inside.x, (inside.y + number) / 2.0);
    return colour(textureSampleLevel(y, pixels, place, 0.0).r, place);
}

@fragment
fn lens_pixel(corner: LensCorner) -> @location(0) vec4f {
    if corner.weight >= 1.0 {
        return vec4f(lens(corner.at.xy, 0.0), 1.0);
    }
    if corner.weight <= 0.0 {
        return vec4f(lens(corner.at.zw, 1.0), 1.0);
    }
    let both = mix(lens(corner.at.zw, 1.0), lens(corner.at.xy, 0.0), corner.weight);
    return vec4f(both, 1.0);
}
