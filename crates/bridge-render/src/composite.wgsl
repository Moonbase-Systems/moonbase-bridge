// The layer of an element with effects, drawn into the frame as one quad with the element's
// blend mode, or, before its edge effects, into another surface of the layer. Layer texels are output pixels, premultiplied. By where a pixel is in the element
// box, the vignette darkens it and the feather and the mask take from its alpha; then comes the
// element's opacity. The mask is a picture over the box: its red channel times its alpha, as
// Pixi's alpha mask reads it, and nothing outside the box, or the opposite when inverted.

struct Layer {
    // The layer in output pixels: x, y, width, height.
    rect: vec4<f32>,
    // What is drawn into, in output pixels: x, y, width, height.
    target_rect: vec4<f32>,
    // Mask on, mask channel is alpha.
    flags: vec4<f32>,
    // Output pixels to box pixels.
    row0: vec4<f32>,
    row1: vec4<f32>,
    // Box width and height, mask inverted, element opacity.
    boxed: vec4<f32>,
    // Vignette strength, size and softness; feather amount.
    shade: vec4<f32>,
};

@group(0) @binding(0) var<uniform> layer: Layer;
@group(1) @binding(0) var texels: texture_2d<f32>;
@group(2) @binding(0) var mask: texture_2d<f32>;
@group(2) @binding(1) var mask_sampler: sampler;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    // Output pixels.
    @location(0) at: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Varyings {
    let corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
    );
    let at = layer.rect.xy + corners[index] * layer.rect.zw;
    var out: Varyings;
    let clip = (at - layer.target_rect.xy) / layer.target_rect.zw;
    out.position = vec4(clip.x * 2.0 - 1.0, 1.0 - clip.y * 2.0, 0.0, 1.0);
    out.at = at;
    return out;
}

// GLSL's smoothstep, and its step where the edges meet or cross.
fn ramp(low: f32, high: f32, x: f32) -> f32 {
    if (high <= low) {
        return step(low, x);
    }
    return smoothstep(low, high, x);
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
    let last = vec2<i32>(layer.rect.zw) - vec2<i32>(1);
    var texel = textureLoad(texels, clamp(vec2<i32>(floor(in.at - layer.rect.xy)), vec2<i32>(0), last), 0);
    let local = vec2(
        dot(layer.row0.xy, in.at) + layer.row0.z,
        dot(layer.row1.xy, in.at) + layer.row1.z,
    );
    let uv = local / layer.boxed.xy;
    let strength = layer.shade.x;
    if (strength > 0.0) {
        // 0 in the center, 1 in a corner.
        let d = length((uv - vec2(0.5)) * 2.0) / sqrt(2.0);
        let edge = 1.0 - layer.shade.y;
        let dark = 1.0 - strength * ramp(edge, edge + max(layer.shade.z, 0.001), d);
        texel = vec4(texel.rgb * dark, texel.a);
    }
    if (layer.shade.w > 0.0) {
        let to_edge = min(local, layer.boxed.xy - local);
        texel *= ramp(0.0, layer.shade.w, min(to_edge.x, to_edge.y));
    }
    if (layer.flags.x != 0.0) {
        let inside = all(uv >= vec2(0.0)) && all(uv <= vec2(1.0));
        let sample = textureSampleLevel(mask, mask_sampler, uv, 0.0);
        var cover = select(sample.a * sample.r, sample.a, layer.flags.y == 1.0);
        if (layer.boxed.z == 1.0) {
            cover = 1.0 - cover;
        }
        texel *= select(layer.boxed.z, cover, inside);
    }
    return texel * layer.boxed.w;
}
