# Element effects

What `element.effects[]` means, for both renderers: the Pixi preview in Studio and Program Output in Bridge (`bridge-render`). Both sides implement the formulas below. Where the two could differ, this file decides.

Status: wave A is drawn by both sides on `feature/element-effects` (contract 1.26). Wave B is at the end of this file. Wave B (`lut`, `backdrop-blur`, effect presets) is described at the end and not built yet.

## Rules

- An element has at most one effect of each type that counts: the first enabled one in `effects[]`. Later ones of the same type are ignored. Studio's inspector does not let the operator add a second one.
- The order in `effects[]` does not matter. The pipeline order below is fixed.
- A disabled effect (`enabled: false`) does nothing.
- A parameter outside its range is clamped to the range. A non-finite number makes the effect do nothing, and so does a color that is not exactly `#rrggbb` (any case).
- Parameters that change nothing (neutral color correction, a strength, width or opacity of 0, a pixelate size of 1) need no layer.
- An element partly or wholly outside the frame still casts its shadow, glow and outline into the frame.
- Color math is done on sRGB-encoded values in 0..1 without linearization, as the rest of the compositor does. Layer texels are premultiplied. "Straight" below means unpremultiplied: `c = rgb / a` (and `c = 0` when `a = 0`). After a color step the result is premultiplied again with the alpha of that moment.
- `luma(c) = 0.2126 r + 0.7152 g + 0.0722 b`.
- `smoothstep(e0, e1, x)` is the GLSL one. When `e1 <= e0` it is `step(e0, x)` (0 below `e0`, 1 at and above).
- Lengths are output pixels unless stated otherwise.

## Pipeline

An element with any live effect is drawn into its own layer in output pixels (as today for blur and mask). The steps, in order:

1. Content, with crop, fit, corner radius, flip. Element opacity is NOT applied yet (see "Opacity" below).
2. `chroma-key` or `luma-key` (both may be on; chroma first).
3. `color-correction`.
4. `sharpen`.
5. `pixelate`.
6. `blur`.
7. `vignette`.
8. `feather`.
9. `mask`.
10. Edge effects, each drawn from the alpha of the result of step 9, under it, in this order from the bottom: `shadow`, `glow`, `outline`. Then the result of step 9 on top.
11. Element opacity multiplies everything from step 10, and the layer is composited with the element's blend mode.

Opacity: today Bridge puts the opacity into the layer texels before blur and mask. Multiplying at the end gives the same picture for blur and mask (both are linear in the texel), so existing tests must stay green. For the key and color steps it must be at the end, otherwise a half-transparent element would be keyed differently.

The layer grows by the padding the steps need: blur as today, shadow by `ceil(2 * blur + max(|offsetX|, |offsetY|))`, glow by `ceil(2 * blur)`, outline by `ceil(width)`. Paddings add up where one step feeds another (blur, then edge effects).

## Types and parameters

Existing types keep their names and fields. New fields are optional and have the default given, so an older project file still reads.

| Type | Parameters (range, default) |
| --- | --- |
| `chroma-key` | `keyColor` (`#rrggbb`, `#00ff00`), `similarity` (0..1, 0.4), `smoothness` (0..1, 0.1), `spill` (0..1, 0.1), `mode` (`chroma` or `color`, default `chroma`; new) |
| `luma-key` (new) | `threshold` (0..1, 0.1), `smoothness` (0..1, 0.1), `inverted` (bool, false) |
| `color-correction` | `brightness` (−1..1, 0), `contrast` (−1..1, 0), `saturation` (−1..1, 0), `hue` (−180..180 degrees, 0), `gamma` (0.1..3, 1), `temperature` (−1..1, 0) |
| `sharpen` | `strength` (0..2, 0.5) |
| `pixelate` (new) | `size` (1..256, 12) |
| `blur` | `radius` (0..200, 4). Unchanged: Pixi `BlurFilter` strength |
| `vignette` (new) | `strength` (0..1, 0.5), `size` (0..1, 0.5), `softness` (0..1, 0.5) |
| `feather` (new) | `amount` (0..500, 24) |
| `mask` | `sourceId`, `mode` (`alpha`; `luminance` is not drawn), `inverted` (bool) |
| `shadow` | `color` (`#000000`), `offsetX` (−500..500, 4), `offsetY` (−500..500, 4), `blur` (0..200, 8), `opacity` (0..1, 0.5) |
| `glow` (new) | `color` (`#ffffff`), `blur` (0..200, 12), `strength` (0..4, 1.5), `opacity` (0..1, 1) |
| `outline` | `color` (`#ffffff`), `width` (0..32, 2), `opacity` (0..1, 1) |

Which element types take which effects (Studio, `allowedEffectTypesForElement`): `text` and `shape` take `color-correction`, `sharpen`, `pixelate`, `blur`, `shadow`, `glow`, `outline`. `audioVisual` takes none. Every other visual type takes all of them.

## Formulas

Per-pixel steps work on the straight color `c` and alpha `a` of the layer texel.

### chroma-key, mode `chroma`

```
cbcr(c) = ( -0.114572 r - 0.385428 g + 0.5 b,  0.5 r - 0.454153 g - 0.045847 b )
d = length(cbcr(c) - cbcr(key))
t = 0.5 * similarity
keep  = smoothstep(t, t + 0.5 * smoothness, d)
clean = smoothstep(t, t + 0.5 * spill, d)
c' = mix(vec3(luma(c)), c, clean)
a' = a * keep
```

### chroma-key, mode `color`

```
d = length(c - key) / sqrt(3)
keep = smoothstep(similarity, similarity + smoothness, d)
c' = c,  a' = a * keep
```

`spill` is ignored.

### luma-key

```
keep = smoothstep(threshold, threshold + smoothness, luma(c))
if inverted: keep = 1 - keep
a' = a * keep
```

Dark pixels go transparent; `inverted` removes the bright ones.

### color-correction

In this order, each on the result of the one before:

```
c = c + brightness
c = (c - 0.5) * (1 + contrast) + 0.5
c = mix(vec3(luma(c)), c, 1 + saturation)
c = hue_rotate(c, hue)
c = c + temperature * vec3(0.1, 0, -0.1)
c = pow(clamp(c, 0, 1), vec3(1 / gamma))
```

`hue_rotate` turns the color around the gray axis by the angle, with the matrix below (`k = 1/3`, `s = sqrt(1/3) * sin(angle)`, `co = cos(angle)`):

```
m = [ co + (1-co)k,   (1-co)k - s,    (1-co)k + s ]
    [ (1-co)k + s,    co + (1-co)k,   (1-co)k - s ]
    [ (1-co)k - s,    (1-co)k + s,    co + (1-co)k ]
c = m * c
```

Alpha does not change.

### sharpen

On premultiplied texels `p` (rgba), with the four direct neighbors one layer pixel away, clamped to the layer edge:

```
rgb' = p.rgb + strength * (4 * p.rgb - n.rgb - s.rgb - e.rgb - w.rgb)
rgb' = clamp(rgb', 0, p.a),  a' = p.a
```

### pixelate

The frame is cut into `size` × `size` blocks that start at the output frame's top left corner (not at the element). Every pixel of a block takes the layer texel at `floor((floor(x / size) + 0.5) * size)` on each axis (for an even size the pixel just right of and below the exact middle), clamped to the layer. `size` is rounded to a whole pixel and is at least 1.

### vignette

`uv` is the pixel's place in the element box, 0..1 on both axes, following the element's rotation and scale.

```
d = length((uv - 0.5) * 2) / sqrt(2)          // 0 in the center, 1 in a corner
edge = 1 - size                                // size 1 darkens from the center out
f = smoothstep(edge, edge + max(softness, 0.001), d)
c' = c * (1 - strength * f),  a' = a
```

### feather

`q` is the pixel's place in the element box in box units (0..width, 0..height), following rotation and scale; `m = min(q.x, width - q.x, q.y, height - q.y)` is the distance to the nearest box edge.

```
a' = a * smoothstep(0, amount, m)      // amount 0 changes nothing
```

Premultiplied color scales with the alpha.

### mask

As today: the mask picture stretched over the element box, coverage = red × alpha of the mask texel, nothing outside the box. `inverted: true` uses `1 - coverage` inside the box and keeps everything outside the box. `luminance` is not drawn by either side: such a mask is skipped and a later alpha mask counts.

### shadow

```
A = alpha of the layer after step 9
S = gaussian_blur(A shifted by (offsetX, offsetY), sigma = blur)      // BlurKernel::gaussian
shadow texel (premultiplied) = color * (S * opacity), alpha S * opacity
```

The offset is in output pixels and does not turn with the element. The blur is the one text shadows already use.

### glow

```
G = gaussian_blur(A, sigma = blur)
g = clamp(G * strength, 0, 1) * opacity
glow texel = color * g, alpha g
```

### outline

```
O = max over k in 0..15 and r in {width, width / 2} of A(p + r * (cos(2πk/16), sin(2πk/16)))   // bilinear
outline texel = color * (O * opacity), alpha O * opacity
```

Shadow, glow and outline are composited source-over, bottom to top, then the layer itself source-over on them.

## Who says what is drawn

Bridge lists the effect types Program Output draws in `bridge.hello`: `capabilities.effects`, an array of type strings, added in the next contract minor. A Bridge without the field draws `blur` and `mask` only (alpha, not inverted), which is what Bridge did before.

Studio draws every type of this file in the Pixi preview. In the inspector an enabled effect has one of three states:

- drawn: Pixi draws it and the connected Bridge lists its type, or no Bridge is connected;
- preview only (`tylko podgląd`): Pixi draws it, a Bridge is connected and does not list its type;
- not drawn (`nieaktywny`): neither side draws it (`mask` with `luminance`).

## Checks that both sides agree

- Studio keeps the formulas above as pure TypeScript functions (`models/effects/effect-math.ts`) with unit tests. They are the reference for the GLSL of the Pixi filters.
- `pnpm bridge:fixtures` writes `effects.golden.json` next to the other fixtures: for each per-pixel effect a list of `{ parameters, input: [r,g,b,a], output: [r,g,b,a] }` (straight color, 0..1) computed by those functions.
- `bridge-render` tests draw each golden input as a solid layer, read the pixel back and compare with tolerance 2/255 per channel. Blurred results (blur, shadow, glow) are checked to 3/255, because the passes round at 8 bits.
- Neighborhood effects (sharpen, pixelate, shadow, glow, outline, vignette, feather) are tested on each side against the formula written out in the test, as the blur test does today.

## Wave B

Status: being built. Until a side draws a type it does not list it (Bridge in `capabilities.effects`, Studio in what the preview draws).

### New types

| Type | Parameters (range, default) |
| --- | --- |
| `lut` | `assetId` (an asset of type `other` whose file is a `.cube` 3D LUT), `intensity` (0..1, 1) |
| `duotone` | `shadowColor` (`#rrggbb`, `#1b1464`), `highlightColor` (`#rrggbb`, `#ffd166`), `amount` (0..1, 1) |
| `backdrop-blur` | `radius` (0..200, 24) |

Every visual element type takes `backdrop-blur` and `duotone` (text and shape too). `lut` is for the types that take `color-correction`, so text and shape take it as well.

### Pipeline

The order of the per-pixel steps becomes: `chroma-key`, `luma-key`, `color-correction`, `lut`, `duotone`, `sharpen`, then as before. `backdrop-blur` is not a step of the element's layer: it changes the frame under the element before the element is composited (see below).

### lut

The file is an Adobe/Resolve `.cube` text file with `LUT_3D_SIZE N` (2 ≤ N ≤ 65), optional `TITLE`, `DOMAIN_MIN` and `DOMAIN_MAX` (defaults 0 0 0 and 1 1 1), comment lines starting with `#`, then N³ lines of three numbers, red changing fastest, then green, then blue. `LUT_3D_INPUT_RANGE min max` is accepted as `DOMAIN_MIN` (min, min, min) and `DOMAIN_MAX` (max, max, max). Each keyword may appear once, before the first row of numbers; lines are trimmed, blank lines are skipped, CRLF and a leading UTF-8 BOM are fine. Table values outside 0..1 are allowed. A file with any other keyword (`LUT_1D_SIZE` and the like), with both `DOMAIN_*` and `LUT_3D_INPUT_RANGE`, with `DOMAIN_MAX` not above `DOMAIN_MIN` on a channel, a row that is not three finite numbers, a wrong number of rows, or N outside the range is not a LUT: the effect does nothing (Studio refuses such a file when the operator picks it). A missing or not yet loaded file also makes the effect do nothing, and nothing else of the element is held back.

```
p = clamp((c - DOMAIN_MIN) / (DOMAIN_MAX - DOMAIN_MIN), 0, 1) * (N - 1)      // per channel
L = trilinear interpolation of the table at p (lattice point (i, j, k) is row i + N * j + N * N * k)
c' = mix(c, clamp(L, 0, 1), intensity),  a' = a
```

Both sides may keep the table in 8 bits per channel; the check tolerance stays 2/255.

### duotone

```
t = luma(c)
c' = mix(c, mix(shadowColor, highlightColor, t), amount),  a' = a
```

An unreadable color makes the effect do nothing.

### backdrop-blur

Just before the element is composited, the part of the frame under the element's box (the box with its corner radius, rotation, scale and flip; not the element's alpha) is replaced by a blurred copy of the frame as drawn so far:

```
B = gaussian_blur(frame so far, sigma = radius)       // BlurKernel::gaussian; samples outside the frame repeat the edge pixel
k = coverage of the box at this pixel (antialiased as the box of a shape) * element opacity * group opacity
frame' = mix(frame, B, k)
```

Then the element (its layer with all other effects, or drawn directly) is composited as usual. `feather` and `mask` do not shape the blurred region. During a scene transition "the frame so far" is that scene's own picture. An element wholly outside the frame needs no work. A radius of 0 changes nothing.

### Presets (Studio only)

The inspector's `Zestawy` menu saves the effects of the selected element (every effect with its parameters and enabled state, without ids; `mask` and `lut` are left out because they point at a source or a file of one project) under a name, and applies a saved or built-in preset to another element: the element's effects are replaced by the preset's, without the types that element may not take, keeping the element's own `mask` and `lut`. Built-in presets: black and white (`color-correction` with saturation −1), sepia (`duotone` `#2b1a0e` → `#f5e6c8`), duotone (the defaults), glass (`backdrop-blur` 24). User presets are stored the way audio presets are. Nothing of this reaches Bridge.
