// The neighborhood steps over a layer: sharpen and pixelate. Texels are premultiplied.

struct Filtering {
    // Sharpen strength, pixelate block side in pixels.
    amount: vec4<f32>,
    // The layer's top left corner in output pixels.
    origin: vec4<f32>,
};

@group(0) @binding(0) var<uniform> filtering: Filtering;
@group(1) @binding(0) var texels: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // One triangle over the whole target.
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// The texel at `at`, clamped to the edge of the layer.
fn texel(at: vec2<i32>) -> vec4<f32> {
    let last = vec2<i32>(textureDimensions(texels)) - vec2<i32>(1);
    return textureLoad(texels, clamp(at, vec2<i32>(0), last), 0);
}

@fragment
fn fs_sharpen(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(position.xy);
    let p = texel(at);
    let around = texel(at + vec2(0, -1)) + texel(at + vec2(0, 1))
        + texel(at + vec2(1, 0)) + texel(at + vec2(-1, 0));
    let rgb = p.rgb + filtering.amount.x * (4.0 * p.rgb - around.rgb);
    return vec4(clamp(rgb, vec3(0.0), vec3(p.a)), p.a);
}

// Blocks start at the top left corner of the output frame. Each takes the texel under its center.
@fragment
fn fs_pixelate(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let size = filtering.amount.y;
    let center = (floor((filtering.origin.xy + position.xy) / size) + vec2(0.5)) * size;
    return texel(vec2<i32>(floor(center - filtering.origin.xy)));
}
