// The edge effects of a layer, drawn from its alpha: shadow at the bottom, then glow, then
// outline, and the layer itself on them, all source-over. Texels are premultiplied.

struct Edges {
    // Color and opacity of each; an opacity of 0 is no effect.
    shadow: vec4<f32>,
    glow: vec4<f32>,
    outline: vec4<f32>,
    // Shadow offset in pixels, glow strength, outline width.
    amount: vec4<f32>,
};

@group(0) @binding(0) var<uniform> edges: Edges;
@group(1) @binding(0) var layer: texture_2d<f32>;
@group(1) @binding(1) var linear_sampler: sampler;
// The layer blurred for the shadow and for the glow.
@group(2) @binding(0) var shadow_blurred: texture_2d<f32>;
@group(3) @binding(0) var glow_blurred: texture_2d<f32>;

const TAU: f32 = 6.283185307179586;
// Directions of the outline's ring.
const DIRECTIONS: i32 = 16;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // One triangle over the whole target.
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// The alpha at `at`, in pixels of the layer, between texels; nothing outside the layer.
fn alpha_at(texels: texture_2d<f32>, at: vec2<f32>) -> f32 {
    let uv = at / vec2<f32>(textureDimensions(texels));
    if (any(uv < vec2(0.0)) || any(uv > vec2(1.0))) {
        return 0.0;
    }
    return textureSampleLevel(texels, linear_sampler, uv, 0.0).a;
}

fn painted(color: vec3<f32>, alpha: f32) -> vec4<f32> {
    return vec4(color * alpha, alpha);
}

fn over(top: vec4<f32>, under: vec4<f32>) -> vec4<f32> {
    return top + under * (1.0 - top.a);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let at = position.xy;
    var out = vec4(0.0);
    if (edges.shadow.a > 0.0) {
        let s = alpha_at(shadow_blurred, at - edges.amount.xy);
        out = painted(edges.shadow.rgb, s * edges.shadow.a);
    }
    if (edges.glow.a > 0.0) {
        let g = clamp(alpha_at(glow_blurred, at) * edges.amount.z, 0.0, 1.0);
        out = over(painted(edges.glow.rgb, g * edges.glow.a), out);
    }
    if (edges.outline.a > 0.0) {
        let width = edges.amount.w;
        var most = 0.0;
        for (var k = 0; k < DIRECTIONS; k++) {
            let angle = TAU * f32(k) / f32(DIRECTIONS);
            let direction = vec2(cos(angle), sin(angle));
            most = max(most, alpha_at(layer, at + direction * width));
            most = max(most, alpha_at(layer, at + direction * width * 0.5));
        }
        out = over(painted(edges.outline.rgb, most * edges.outline.a), out);
    }
    return over(textureLoad(layer, vec2<i32>(at), 0), out);
}
