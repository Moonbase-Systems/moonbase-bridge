// One pass of the blur along one axis: Pixi's 5-tap kernel at offsets -2..2 steps. Taps are
// clamped to the texture, half a texel inside its edge. Texels are premultiplied, so the sum
// stays premultiplied.

struct Blur {
    // Distance between taps, in texture coordinates.
    step: vec4<f32>,
    // Lowest and highest texture coordinate a tap may read.
    clamp: vec4<f32>,
};

@group(0) @binding(0) var<uniform> blur: Blur;
@group(1) @binding(0) var texels: texture_2d<f32>;
@group(1) @binding(1) var linear_sampler: sampler;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Varyings {
    // One triangle over the whole target.
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    var out: Varyings;
    out.position = vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    out.uv = uv;
    return out;
}

fn tap(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(texels, linear_sampler, clamp(uv, blur.clamp.xy, blur.clamp.zw), 0.0);
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
    let step = blur.step.xy;
    return (tap(in.uv - 2.0 * step) + tap(in.uv + 2.0 * step)) * 0.153388
        + (tap(in.uv - step) + tap(in.uv + step)) * 0.221461
        + tap(in.uv) * 0.250301;
}
