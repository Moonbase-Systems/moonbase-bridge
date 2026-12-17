// The layer of an element with effects, drawn into the frame as one quad with the element's
// blend mode. Layer texels are output pixels, premultiplied, with the element's opacity already
// in them. The mask is a picture over the element box: its red channel times its alpha, as
// Pixi's alpha mask reads it, and nothing outside the box.

struct Layer {
    // The layer in output pixels: x, y, width, height.
    rect: vec4<f32>,
    // Output width and height, mask on, mask channel is alpha.
    frame: vec4<f32>,
    // Output pixels to box pixels.
    row0: vec4<f32>,
    row1: vec4<f32>,
    // Box width and height.
    boxed: vec4<f32>,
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
    out.position = vec4(at.x / layer.frame.x * 2.0 - 1.0, 1.0 - at.y / layer.frame.y * 2.0, 0.0, 1.0);
    out.at = at;
    return out;
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
    let last = vec2<i32>(layer.rect.zw) - vec2<i32>(1);
    let texel = textureLoad(texels, clamp(vec2<i32>(floor(in.at - layer.rect.xy)), vec2<i32>(0), last), 0);
    if (layer.frame.z == 0.0) {
        return texel;
    }
    let local = vec2(
        dot(layer.row0.xy, in.at) + layer.row0.z,
        dot(layer.row1.xy, in.at) + layer.row1.z,
    );
    let uv = local / layer.boxed.xy;
    let inside = all(uv >= vec2(0.0)) && all(uv <= vec2(1.0));
    let sample = textureSampleLevel(mask, mask_sampler, uv, 0.0);
    let cover = select(sample.a * sample.r, sample.a, layer.frame.w == 1.0);
    return texel * select(0.0, cover, inside);
}
