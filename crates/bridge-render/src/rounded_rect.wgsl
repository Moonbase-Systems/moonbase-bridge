// The rounded box of shape.wgsl, quad.wgsl and backdrop.wgsl, which are compiled after this
// file.

// Signed distance from `p` to the outline, negative inside.
fn rounded_rect(p: vec2<f32>, size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius, min(size.x, size.y) * 0.5);
    let q = abs(p - size * 0.5) - size * 0.5 + vec2(r);
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// Distance units of `rounded_rect` per pixel at `p`, for antialiasing. Not from dpdx(d): the
// distance has a kink on the diagonal of a corner, and most hardware takes one difference for a
// 2x2 block of pixels, across the kink, which leaves a fully covered corner pixel at 0.85. The
// gradient of the distance is known, and `p` is linear over the quad.
fn rounded_rect_aa(p: vec2<f32>, size: vec2<f32>, radius: f32) -> f32 {
    let x = dpdx(p);
    let y = dpdy(p);
    let r = min(radius, min(size.x, size.y) * 0.5);
    let offset = p - size * 0.5;
    let q = abs(offset) - size * 0.5 + vec2(r);
    // Toward the nearer side, or out from the center of a corner's circle.
    var out = select(vec2(0.0, 1.0), vec2(1.0, 0.0), q.x > q.y);
    if (q.x > 0.0 && q.y > 0.0) {
        out = normalize(q);
    }
    let n = out * select(vec2(-1.0), vec2(1.0), offset >= vec2(0.0));
    return max(length(vec2(dot(n, x), dot(n, y))), 1e-4);
}
