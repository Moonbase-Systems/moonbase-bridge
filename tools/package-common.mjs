// Shared by package-win.mjs (builds a package) and check-package.mjs (checks one).
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';

export const DEV_ORIGINS = 'http://localhost:3000,http://127.0.0.1:3000';

// Every file of a package, relative to its folder. SHA256SUMS lists all but itself.
export const PACKAGE_FILES = [
  'moonbase-bridge.exe',
  'ffmpeg.exe',
  'stop-bridge.cmd',
  'README.txt',
  'THIRD-PARTY-NOTICES.txt',
  'LICENSE-MIT.txt',
  'LICENSE-APACHE.txt',
  'licenses/FFmpeg-LICENSE.txt',
  'licenses/Rust-COPYRIGHT-library.html',
  'SHA256SUMS',
];

export const sha256 = (data) => createHash('sha256').update(data).digest('hex');
export const sha256File = (file) => sha256(readFileSync(file));

const LOOPBACK = new Set(['localhost', '127.0.0.1', '[::1]']);

// Bridge compares origins byte for byte, so each one must be exactly what a browser sends.
export function checkOrigins(list) {
  if (!list) throw new Error('no origin given');
  for (const origin of list.split(',')) {
    let url;
    try {
      url = new URL(origin);
    } catch {
      throw new Error(`not an origin: "${origin}"`);
    }
    if (url.origin !== origin) {
      throw new Error(`"${origin}" is not an origin; use "${url.origin}" (no path, no trailing slash)`);
    }
    const local = url.protocol === 'http:' && LOOPBACK.has(url.hostname);
    if (url.protocol !== 'https:' && !local) {
      throw new Error(`"${origin}" must be https, or http on localhost`);
    }
  }
  return list.split(',');
}

// Machine, subsystem and the names of the DLLs a PE file imports, in the normal and the delay-load table.
export function peInfo(b) {
  const pe = b.readUInt32LE(0x3c);
  if (b.toString('latin1', pe, pe + 4) !== 'PE\0\0') throw new Error('not a PE file');
  const count = b.readUInt16LE(pe + 6), opt = pe + 24, first = opt + b.readUInt16LE(pe + 20);
  if (b.readUInt16LE(opt) !== 0x20b) throw new Error('not a PE32+ file');
  const sections = Array.from({ length: count }, (_, i) => {
    const s = first + 40 * i;
    return { va: b.readUInt32LE(s + 12), size: Math.max(b.readUInt32LE(s + 8), b.readUInt32LE(s + 16)), raw: b.readUInt32LE(s + 20) };
  });
  const at = (rva) => {
    const s = sections.find((x) => rva >= x.va && rva < x.va + x.size);
    if (!s) throw new Error('address outside every section');
    return rva - s.va + s.raw;
  };
  const imports = [];
  for (const [index, size, nameAt] of [[1, 20, 12], [13, 32, 4]]) {
    const rva = b.readUInt32LE(opt + 112 + 8 * index);
    if (!rva) continue;
    for (let o = at(rva); b.readUInt32LE(o + nameAt) !== 0; o += size) {
      const s = at(b.readUInt32LE(o + nameAt));
      imports.push(b.toString('latin1', s, b.indexOf(0, s)).toLowerCase());
    }
  }
  return { machine: b.readUInt16LE(pe + 4), subsystem: b.readUInt16LE(opt + 68), imports };
}
