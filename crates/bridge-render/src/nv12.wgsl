// NV12 to RGB for camera frames: a luma plane and an interleaved chroma plane at half size,
// drawn into a BGRA texture the rest of the renderer samples like any screen.

@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;

struct Params {
    // kr, kb, luma offset, luma scale.
    matrix_and_luma: vec4<f32>,
    // chroma scale, unused.
    chroma: vec4<f32>,
}

@group(0) @binding(2) var<uniform> params: Params;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // One triangle that covers the target.
    let corners = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4<f32>(corners[index], 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let y = textureLoad(luma, pixel, 0).r;
    let uv = textureLoad(chroma, pixel / 2, 0).rg;
    let kr = params.matrix_and_luma.x;
    let kb = params.matrix_and_luma.y;
    let kg = 1.0 - kr - kb;
    let luma_value = (y - params.matrix_and_luma.z) * params.matrix_and_luma.w;
    let cb = (uv.x - 128.0 / 255.0) * params.chroma.x;
    let cr = (uv.y - 128.0 / 255.0) * params.chroma.x;
    let red = luma_value + 2.0 * (1.0 - kr) * cr;
    let blue = luma_value + 2.0 * (1.0 - kb) * cb;
    let green = (luma_value - kr * red - kb * blue) / kg;
    return vec4<f32>(clamp(vec3<f32>(red, green, blue), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
