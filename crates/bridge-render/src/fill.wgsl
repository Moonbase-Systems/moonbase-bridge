// A solid premultiplied rectangle in pixel space, y down. Used for a text box's background
// and for underline / strikethrough, which are drawn around the glyphs, not as glyphs.

struct Fill {
    // x, y, width, height in texture pixels
    rect: vec4<f32>,
    // premultiplied sRGB
    color: vec4<f32>,
    // texture width, height
    size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> fill: Fill;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
    );
    let local = fill.rect.xy + corners[index] * fill.rect.zw;
    let clip = vec2<f32>(
        local.x / fill.size.x * 2.0 - 1.0,
        1.0 - local.y / fill.size.y * 2.0,
    );
    return vec4<f32>(clip, 0.0, 1.0);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return fill.color;
}
