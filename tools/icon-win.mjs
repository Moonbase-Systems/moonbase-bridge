// Draws the Moonbase Bridge icons (Studio's favicon shapes) without any dependency.
//   node tools/icon-win.mjs [--out packaging/icons] [--preview <folder>]
// 32-bpp BMP entries (with AND mask) for 16..64 px, a PNG entry for 256 px, 8x8 supersampling.
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { deflateSync, inflateSync } from 'node:zlib';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SS = 8;
const hex = (s) => [1, 3, 5].map((i) => parseInt(s.slice(i, i + 2), 16));

export const DARK = hex('#050004');
export const GREEN = hex('#22ff86');
export const WHITE = hex('#ffffff');
export const GREY = hex('#808080');
export const AMBER = hex('#ffb020');
export const RED = hex('#ff3b30');

export const SMALL_SIZES = [16, 20, 24, 32, 40, 48, 64];
export const STATES = { normal: null, update: AMBER, live: RED, error: null };

// The favicon on a 32-unit grid: rectangles of the two brackets, then the circle.
const RECTS = [[0, 0, 12, 2], [0, 0, 2, 12], [20, 30, 12, 2], [30, 20, 2, 12]];

// Colour of the sample at (x, y) in 0..1 units, as [r, g, b].
function sample(x, y, size, state) {
  const mark = state === 'error' ? GREY : null;
  const px = 1 / size;
  const badge = STATES[state];
  if (badge) {
    const r = 0.2;
    const d = Math.hypot(x - (1 - r - px), y - (1 - r - px));
    if (d <= r) return badge;
    if (d <= r + px) return DARK;
  }
  const u = x * 32;
  const v = y * 32;
  if (Math.hypot(u - 16, v - 16) <= 6) return mark ?? WHITE;
  for (const [rx, ry, rw, rh] of RECTS) {
    if (u >= rx && u < rx + rw && v >= ry && v < ry + rh) return mark ?? GREEN;
  }
  return DARK;
}

// Top-down RGBA pixels (alpha always 255: the icon is a full dark square).
export function render(size, state = 'normal') {
  const rgba = Buffer.alloc(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const sum = [0, 0, 0];
      for (let j = 0; j < SS; j++) {
        for (let i = 0; i < SS; i++) {
          const c = sample((x + (i + 0.5) / SS) / size, (y + (j + 0.5) / SS) / size, size, state);
          sum[0] += c[0];
          sum[1] += c[1];
          sum[2] += c[2];
        }
      }
      const o = (y * size + x) * 4;
      for (let k = 0; k < 3; k++) rgba[o + k] = Math.round(sum[k] / (SS * SS));
      rgba[o + 3] = 255;
    }
  }
  return rgba;
}

const crcTable = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
export function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const head = Buffer.alloc(8);
  head.writeUInt32BE(data.length, 0);
  head.write(type, 4, 'latin1');
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([head.subarray(4), data])), 0);
  return Buffer.concat([head, data, crc]);
}

// An RGBA PNG (8 bit, filter 0).
export function png(size, rgba) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  const raw = Buffer.alloc(size * (size * 4 + 1));
  for (let y = 0; y < size; y++) rgba.copy(raw, y * (size * 4 + 1) + 1, y * size * 4, (y + 1) * size * 4);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw, { level: 9 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

// The DIB of an icon entry: BITMAPINFOHEADER (height doubled), bottom-up BGRA, AND mask.
export function bmp(size, rgba) {
  const maskRow = Math.ceil(size / 32) * 4;
  const head = Buffer.alloc(40);
  head.writeUInt32LE(40, 0);
  head.writeInt32LE(size, 4);
  head.writeInt32LE(size * 2, 8);
  head.writeUInt16LE(1, 12);
  head.writeUInt16LE(32, 14);
  head.writeUInt32LE(size * size * 4 + maskRow * size, 20);
  const pixels = Buffer.alloc(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const s = (y * size + x) * 4;
      const d = ((size - 1 - y) * size + x) * 4;
      pixels[d] = rgba[s + 2];
      pixels[d + 1] = rgba[s + 1];
      pixels[d + 2] = rgba[s];
      pixels[d + 3] = rgba[s + 3];
    }
  }
  return Buffer.concat([head, pixels, Buffer.alloc(maskRow * size)]);
}

// An .ico file: `sizes` are BMP entries, `pngSizes` PNG entries.
export function ico(state, sizes, pngSizes = []) {
  const images = [
    ...sizes.map((s) => [s, bmp(s, render(s, state))]),
    ...pngSizes.map((s) => [s, png(s, render(s, state))]),
  ];
  const head = Buffer.alloc(6 + 16 * images.length);
  head.writeUInt16LE(1, 2);
  head.writeUInt16LE(images.length, 4);
  let offset = head.length;
  images.forEach(([s, data], i) => {
    const o = 6 + 16 * i;
    head[o] = s >= 256 ? 0 : s;
    head[o + 1] = s >= 256 ? 0 : s;
    head.writeUInt16LE(1, o + 4);
    head.writeUInt16LE(32, o + 6);
    head.writeUInt32LE(data.length, o + 8);
    head.writeUInt32LE(offset, o + 12);
    offset += data.length;
  });
  return Buffer.concat([head, ...images.map(([, d]) => d)]);
}

// Reads an .ico back: [{ width, height, rgba (top-down), png }].
export function decodeIco(file) {
  const count = file.readUInt16LE(4);
  const out = [];
  for (let i = 0; i < count; i++) {
    const o = 6 + 16 * i;
    const len = file.readUInt32LE(o + 8);
    const data = file.subarray(file.readUInt32LE(o + 12), file.readUInt32LE(o + 12) + len);
    if (data.readUInt32BE(0) === 0x89504e47) {
      const w = data.readUInt32BE(16);
      const h = data.readUInt32BE(20);
      const idat = [];
      for (let p = 8; p < data.length; ) {
        const n = data.readUInt32BE(p);
        if (data.toString('latin1', p + 4, p + 8) === 'IDAT') idat.push(data.subarray(p + 8, p + 8 + n));
        p += 12 + n;
      }
      const raw = inflateSync(Buffer.concat(idat));
      const rgba = Buffer.alloc(w * h * 4);
      for (let y = 0; y < h; y++) raw.copy(rgba, y * w * 4, y * (w * 4 + 1) + 1, (y + 1) * (w * 4 + 1));
      out.push({ width: w, height: h, rgba, png: true });
    } else {
      const w = data.readInt32LE(4);
      const h = data.readInt32LE(8) / 2;
      const rgba = Buffer.alloc(w * h * 4);
      for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
          const s = 40 + ((h - 1 - y) * w + x) * 4;
          const d = (y * w + x) * 4;
          rgba[d] = data[s + 2];
          rgba[d + 1] = data[s + 1];
          rgba[d + 2] = data[s];
          rgba[d + 3] = data[s + 3];
        }
      }
      out.push({ width: w, height: h, rgba, png: false });
    }
  }
  return out;
}

// File name -> content of every icon of the package.
export function allIcons() {
  return {
    'moonbase-bridge.ico': ico('normal', SMALL_SIZES, [256]),
    'moonbase-bridge-update.ico': ico('update', SMALL_SIZES),
    'moonbase-bridge-live.ico': ico('live', SMALL_SIZES),
    'moonbase-bridge-error.ico': ico('error', SMALL_SIZES),
    'moonbase-bridge-setup.ico': ico('normal', SMALL_SIZES),
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const arg = (name) => {
    const i = process.argv.indexOf(name);
    return i > 0 ? process.argv[i + 1] : null;
  };
  const out = path.resolve(arg('--out') ?? path.join(root, 'packaging', 'icons'));
  mkdirSync(out, { recursive: true });
  for (const [name, data] of Object.entries(allIcons())) writeFileSync(path.join(out, name), data);
  const preview = arg('--preview');
  if (preview) {
    mkdirSync(preview, { recursive: true });
    writeFileSync(path.join(preview, 'icon-256.png'), png(256, render(256)));
    for (const state of Object.keys(STATES)) {
      writeFileSync(path.join(preview, `state-${state}-32.png`), png(32, render(32, state)));
    }
  }
}
