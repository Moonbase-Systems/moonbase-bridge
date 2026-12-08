// One shape element per draw: a quad over the box, coverage from a signed distance.
//
// Coordinates are box-local pixels, (0,0) to (width,height), as in the Studio preview. Colors
// are premultiplied sRGB, blended without linearization, like Pixi (ADR-011).

struct Shape {
    // Box-local pixels to clip space: clip = (dot(row0.xy, p) + row0.z, dot(row1.xy, p) + row1.z).
    row0: vec4<f32>,
    row1: vec4<f32>,
    // width, height, corner radius, stroke width
    size: vec4<f32>,
    // kind (0 rectangle, 1 ellipse, 2 triangle), fill (0 none, 1 color, 2 linear, 3 radial), stop count
    mode: vec4<u32>,
    fill: vec4<f32>,
    stroke: vec4<f32>,
    // linear gradient start.xy and end.xy in box pixels
    gradient: vec4<f32>,
    // fill opacity times element opacity, element opacity
    alpha: vec4<f32>,
    stop_colors: array<vec4<f32>, 8>,
    stop_offsets: array<vec4<f32>, 2>,
};

@group(0) @binding(0) var<uniform> shape: Shape;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Varyings {
    // Two triangles over the box, grown by half the stroke and a margin for antialiasing.
    let corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
    );
    let margin = shape.size.w * 0.5 + 2.0;
    let local = corners[index] * (shape.size.xy + 2.0 * margin) - vec2(margin);
    var out: Varyings;
    out.position = vec4(
        dot(shape.row0.xy, local) + shape.row0.z,
        dot(shape.row1.xy, local) + shape.row1.z,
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

fn ellipse(p: vec2<f32>, size: vec2<f32>) -> f32 {
    // First-order distance: the implicit function over its gradient. Exact on the outline.
    let radii = max(size * 0.5, vec2(1e-3));
    let q = (p - size * 0.5) / radii;
    let k = length(q);
    let g = length(q / radii);
    return (k - 1.0) * k / max(g, 1e-6);
}

fn triangle(p: vec2<f32>, size: vec2<f32>) -> f32 {
    // (w/2, 0), (w, h), (0, h): the points Studio draws.
    let p0 = vec2(size.x * 0.5, 0.0);
    let p1 = vec2(size.x, size.y);
    let p2 = vec2(0.0, size.y);
    let e0 = p1 - p0;
    let e1 = p2 - p1;
    let e2 = p0 - p2;
    let v0 = p - p0;
    let v1 = p - p1;
    let v2 = p - p2;
    let pq0 = v0 - e0 * clamp(dot(v0, e0) / dot(e0, e0), 0.0, 1.0);
    let pq1 = v1 - e1 * clamp(dot(v1, e1) / dot(e1, e1), 0.0, 1.0);
    let pq2 = v2 - e2 * clamp(dot(v2, e2) / dot(e2, e2), 0.0, 1.0);
    let s = sign(e0.x * e2.y - e0.y * e2.x);
    let d = min(
        min(vec2(dot(pq0, pq0), s * (v0.x * e0.y - v0.y * e0.x)),
            vec2(dot(pq1, pq1), s * (v1.x * e1.y - v1.y * e1.x))),
        vec2(dot(pq2, pq2), s * (v2.x * e2.y - v2.y * e2.x)),
    );
    return -sqrt(d.x) * sign(d.y);
}

fn stop_offset(i: u32) -> f32 {
    return shape.stop_offsets[i / 4u][i % 4u];
}

fn gradient_color(t_in: f32) -> vec4<f32> {
    let count = shape.mode.z;
    let t = clamp(t_in, 0.0, 1.0);
    if (t <= stop_offset(0u)) {
        return shape.stop_colors[0];
    }
    for (var i = 1u; i < count; i = i + 1u) {
        let at = stop_offset(i);
        if (t <= at) {
            let before = stop_offset(i - 1u);
            let span = max(at - before, 1e-6);
            return mix(shape.stop_colors[i - 1u], shape.stop_colors[i], (t - before) / span);
        }
    }
    return shape.stop_colors[count - 1u];
}

fn fill_color(p: vec2<f32>) -> vec4<f32> {
    switch shape.mode.y {
        case 1u: {
            return shape.fill;
        }
        case 2u: {
            let start = shape.gradient.xy;
            let along = shape.gradient.zw - start;
            let t = dot(p - start, along) / max(dot(along, along), 1e-6);
            return gradient_color(t) * shape.alpha.x;
        }
        case 3u: {
            // Pixi's radial fill in local texture space: an ellipse inscribed in the box.
            let t = length(p / max(shape.size.xy, vec2(1e-3)) - vec2(0.5)) / 0.5;
            return gradient_color(t) * shape.alpha.x;
        }
        default: {
            return vec4(0.0);
        }
    }
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
    let p = in.local;
    var d: f32;
    switch shape.mode.x {
        case 1u: {
            d = ellipse(p, shape.size.xy);
        }
        case 2u: {
            d = triangle(p, shape.size.xy);
        }
        default: {
            d = rounded_rect(p, shape.size.xy, shape.size.z);
        }
    }
    // Pixels per distance unit. The gradient length, not fwidth: fwidth doubles on diagonals.
    let aa = max(length(vec2(dpdx(d), dpdy(d))), 1e-4);
    let fill_cover = clamp(0.5 - d / aa, 0.0, 1.0);
    var color = fill_color(p) * fill_cover;
    let stroke_width = shape.size.w;
    if (stroke_width > 0.0) {
        // Centered on the outline, as Pixi strokes by default.
        let band = abs(d) - stroke_width * 0.5;
        let stroke_cover = clamp(0.5 - band / aa, 0.0, 1.0);
        let stroke = shape.stroke * stroke_cover;
        color = stroke + color * (1.0 - stroke.a);
    }
    return color;
}
