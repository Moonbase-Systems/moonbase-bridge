// One picture per draw: the fitted and cropped content inside the element box.
//
// Coordinates are box-local pixels, (0,0) to (width,height). The quad covers the part of the
// content rectangle inside the box; the rounded box clips it with an antialiased edge. Texels
// are premultiplied sRGB, blended without linearization, like Pixi (ADR-011).

struct Picture {
    // Box-local pixels to clip space, as in shape.wgsl.
    row0: vec4<f32>,
    row1: vec4<f32>,
    // width, height, corner radius, opacity
    size: vec4<f32>,
    // content rectangle in box pixels: x, y, width, height
    content: vec4<f32>,
    // part of the texture: u, v, width, height
    uv: vec4<f32>,
    // smoothing (1 linear, 0 nearest)
    mode: vec4<u32>,
};

@group(0) @binding(0) var<uniform> picture: Picture;
@group(1) @binding(0) var texels: texture_2d<f32>;
@group(1) @binding(1) var linear_sampler: sampler;
@group(1) @binding(2) var nearest_sampler: sampler;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Varyings {
    let corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
    );
    // Content clipped to the box; whatever lies outside never shows.
    let low = max(picture.content.xy, vec2(0.0));
    let high = min(picture.content.xy + picture.content.zw, picture.size.xy);
    let local = mix(low, max(high, low), corners[index]);
    var out: Varyings;
    out.position = vec4(
        dot(picture.row0.xy, local) + picture.row0.z,
        dot(picture.row1.xy, local) + picture.row1.z,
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
    let p = in.local;
    let at = (p - picture.content.xy) / max(picture.content.zw, vec2(1e-6));
    let uv = picture.uv.xy + clamp(at, vec2(0.0), vec2(1.0)) * picture.uv.zw;
    let smooth_texel = textureSample(texels, linear_sampler, uv);
    let sharp_texel = textureSample(texels, nearest_sampler, uv);
    let texel = select(sharp_texel, smooth_texel, picture.mode.x == 1u);

    // Only rounded corners need an antialiased clip; a square box edge is the quad edge.
    var cover = 1.0;
    if (picture.size.z > 0.0) {
        let d = rounded_rect(p, picture.size.xy, picture.size.z);
        let aa = max(length(vec2(dpdx(d), dpdy(d))), 1e-4);
        cover = clamp(0.5 - d / aa, 0.0, 1.0);
    }
    return texel * (picture.size.w * cover);
}
