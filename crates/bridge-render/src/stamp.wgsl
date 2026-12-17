// A texture drawn into a text texture: the stroke and the ink as they are, the shadow as the
// ink's alpha in one color. All premultiplied.

struct Stamp {
    // x, y, width, height in target pixels
    rect: vec4<f32>,
    // premultiplied color of a tinted stamp
    color: vec4<f32>,
    // target width, height, tint on
    target_size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> stamp: Stamp;
@group(1) @binding(0) var texels: texture_2d<f32>;
@group(1) @binding(1) var linear_sampler: sampler;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Varyings {
    let corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
    );
    let at = stamp.rect.xy + corners[index] * stamp.rect.zw;
    var out: Varyings;
    out.position = vec4(
        at.x / stamp.target_size.x * 2.0 - 1.0,
        1.0 - at.y / stamp.target_size.y * 2.0,
        0.0,
        1.0,
    );
    out.uv = corners[index];
    return out;
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
    let texel = textureSample(texels, linear_sampler, in.uv);
    return select(texel, stamp.color * texel.a, stamp.target_size.z == 1.0);
}
