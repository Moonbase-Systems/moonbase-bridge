// The per-pixel color steps over a layer: chroma key, luma key, color correction, 3D table (lut),
// duotone. They
// work on the straight color; the result is premultiplied again with the alpha they leave.

struct Grade {
    // Chroma key (0 off, 1 chroma, 2 color), luma key (0 off, 1 on, 2 inverted), color
    // correction on, duotone on.
    mode: vec4<f32>,
    // The key color and the similarity.
    key: vec4<f32>,
    // Chroma smoothness and spill, luma threshold and smoothness.
    edges: vec4<f32>,
    // Brightness, contrast, saturation, temperature.
    adjust: vec4<f32>,
    // The rows of the hue matrix; the last value of the third is the gamma.
    hue0: vec4<f32>,
    hue1: vec4<f32>,
    hue2: vec4<f32>,
    // The duotone's color of black and its amount, then its color of white.
    duo_shadow: vec4<f32>,
    duo_highlight: vec4<f32>,
    // The table's intensity (0 off) and lattice points per axis.
    lut: vec4<f32>,
    // Where the table starts, and one over its length, per channel.
    domain_min: vec4<f32>,
    domain_scale: vec4<f32>,
};

@group(0) @binding(0) var<uniform> grade: Grade;
@group(1) @binding(0) var texels: texture_2d<f32>;
// The lattice of the table: red along x, green along y, blue along z.
@group(2) @binding(0) var table: texture_3d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // One triangle over the whole target.
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// GLSL's smoothstep, and its step where the edges meet or cross.
fn ramp(low: f32, high: f32, x: f32) -> f32 {
    if (high <= low) {
        return step(low, x);
    }
    return smoothstep(low, high, x);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3(0.2126, 0.7152, 0.0722));
}

fn cbcr(c: vec3<f32>) -> vec2<f32> {
    return vec2(
        dot(c, vec3(-0.114572, -0.385428, 0.5)),
        dot(c, vec3(0.5, -0.454153, -0.045847)),
    );
}

fn lattice(at: vec3<i32>) -> vec3<f32> {
    return textureLoad(table, at, 0).rgb;
}

// Trilinear interpolation of the table at `c`, between the eight lattice points around it.
fn looked_up(c: vec3<f32>) -> vec3<f32> {
    let last = grade.lut.y - 1.0;
    let p = clamp((c - grade.domain_min.rgb) * grade.domain_scale.rgb, vec3(0.0), vec3(1.0)) * last;
    let low = vec3<i32>(min(floor(p), vec3(last - 1.0)));
    let f = p - vec3<f32>(low);
    let near = mix(
        mix(lattice(low), lattice(low + vec3(1, 0, 0)), f.x),
        mix(lattice(low + vec3(0, 1, 0)), lattice(low + vec3(1, 1, 0)), f.x),
        f.y,
    );
    let far = mix(
        mix(lattice(low + vec3(0, 0, 1)), lattice(low + vec3(1, 0, 1)), f.x),
        mix(lattice(low + vec3(0, 1, 1)), lattice(low + vec3(1, 1, 1)), f.x),
        f.y,
    );
    return mix(near, far, f.z);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let texel = textureLoad(texels, vec2<i32>(position.xy), 0);
    var a = texel.a;
    var c = vec3(0.0);
    if (a > 0.0) {
        c = texel.rgb / a;
    }

    if (grade.mode.x == 1.0) {
        let d = distance(cbcr(c), cbcr(grade.key.rgb));
        let t = 0.5 * grade.key.w;
        let keep = ramp(t, t + 0.5 * grade.edges.x, d);
        let clean = ramp(t, t + 0.5 * grade.edges.y, d);
        c = mix(vec3(luma(c)), c, clean);
        a *= keep;
    } else if (grade.mode.x == 2.0) {
        let d = distance(c, grade.key.rgb) / sqrt(3.0);
        a *= ramp(grade.key.w, grade.key.w + grade.edges.x, d);
    }

    if (grade.mode.y != 0.0) {
        var keep = ramp(grade.edges.z, grade.edges.z + grade.edges.w, luma(c));
        if (grade.mode.y == 2.0) {
            keep = 1.0 - keep;
        }
        a *= keep;
    }

    if (grade.mode.z != 0.0) {
        c += vec3(grade.adjust.x);
        c = (c - vec3(0.5)) * (1.0 + grade.adjust.y) + vec3(0.5);
        c = mix(vec3(luma(c)), c, 1.0 + grade.adjust.z);
        c = vec3(dot(grade.hue0.xyz, c), dot(grade.hue1.xyz, c), dot(grade.hue2.xyz, c));
        c += grade.adjust.w * vec3(0.1, 0.0, -0.1);
        c = clamp(c, vec3(0.0), vec3(1.0));
        // pow(0, y) is not defined by every driver.
        c = select(pow(c, vec3(1.0 / grade.hue2.w)), vec3(0.0), c <= vec3(0.0));
    }

    if (grade.lut.x > 0.0) {
        c = mix(c, clamp(looked_up(c), vec3(0.0), vec3(1.0)), grade.lut.x);
    }

    if (grade.mode.w != 0.0) {
        let tone = mix(grade.duo_shadow.rgb, grade.duo_highlight.rgb, luma(c));
        c = mix(c, tone, grade.duo_shadow.w);
    }

    return vec4(c * a, a);
}
