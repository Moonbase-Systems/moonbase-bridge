// The frame under the box of an element with `backdrop-blur`, replaced by its blurred copy by
// the coverage of the box times the element's opacity. The box is antialiased as that of a
// shape.

struct Backdrop {
    // Box-local pixels to clip space, as in shape.wgsl.
    row0: vec4<f32>,
    row1: vec4<f32>,
    // Box width and height, corner radius, opacity.
    size: vec4<f32>,
    // The top left corner of the blurred copy in frame pixels.
    origin: vec4<f32>,
};

@group(0) @binding(0) var<uniform> backdrop: Backdrop;
@group(1) @binding(0) var blurred: texture_2d<f32>;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Varyings {
    // Two triangles over the box, grown by a margin for antialiasing.
    let corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
    );
    let margin = 2.0;
    let local = corners[index] * (backdrop.size.xy + 2.0 * margin) - vec2(margin);
    var out: Varyings;
    out.position = vec4(
        dot(backdrop.row0.xy, local) + backdrop.row0.z,
        dot(backdrop.row1.xy, local) + backdrop.row1.z,
        0.0,
        1.0,
    );
    out.local = local;
    return out;
}

fn rounded_rect(p: vec2<f32>, size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius, min(size.x, size.y) * 0.5);
    let q = abs(p - size * 0.5) - size * 0.5 + vec2(r);
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
    let d = rounded_rect(in.local, backdrop.size.xy, backdrop.size.z);
    let aa = max(length(vec2(dpdx(d), dpdy(d))), 1e-4);
    let cover = clamp(0.5 - d / aa, 0.0, 1.0);
    let last = vec2<i32>(textureDimensions(blurred)) - vec2<i32>(1);
    let at = vec2<i32>(in.position.xy - backdrop.origin.xy);
    let texel = textureLoad(blurred, clamp(at, vec2<i32>(0), last), 0);
    // The frame is opaque, so this over it is the mix of the two.
    return vec4(texel.rgb, 1.0) * (cover * backdrop.size.w);
}
