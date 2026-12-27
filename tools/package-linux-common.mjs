// Shared by package-linux.mjs (builds a package) and check-package-linux.mjs (checks one):
// the list of files, a reproducible tar.gz, what an ELF program needs, and PNG icons from our .ico.
import { deflateSync, gunzipSync, gzipSync } from 'node:zlib';

export const APP_ID = 'pl.moonbasestudio.Bridge';
export const ICON_SIZES = [16, 32, 48, 64, 256];
export const BINARY = 'moonbase-bridge';
// Shows web pages in a process of its own. The engine it runs is for x64 only, so the arm64 package has none.
export const HELPER = 'moonbase-bridge-browser';
export const HELPER_ARCH = 'x64';
export const UNIT = 'moonbase-bridge.service';

// Every file of a package, relative to its folder. SHA256SUMS lists all but itself.
export const linuxFiles = (arch) => [
  BINARY,
  ...(arch === HELPER_ARCH ? [HELPER] : []),
  'install.sh',
  `${APP_ID}.desktop`,
  UNIT,
  ...ICON_SIZES.map((n) => `icons/${n}x${n}/${APP_ID}.png`),
  'README.txt',
  'THIRD-PARTY-NOTICES.txt',
  'LICENSE-MIT.txt',
  'LICENSE-APACHE.txt',
  'licenses/Rust-COPYRIGHT-library.html',
  'SHA256SUMS',
];
export const EXECUTABLES = new Set([BINARY, HELPER, 'install.sh']);

export const ARCHES = {
  x64: { machine: 62, interpreter: '/lib64/ld-linux-x86-64.so.2', target: 'x86_64-unknown-linux-gnu' },
  arm64: { machine: 183, interpreter: '/lib/ld-linux-aarch64.so.1', target: 'aarch64-unknown-linux-gnu' },
};

// The newest glibc a package may need: Ubuntu 24.04, Fedora 40, Debian 13.
export const MAX_GLIBC = '2.39';

// The shared libraries the program may be linked against. A new one must be added here on purpose,
// with install.sh and the README saying where it comes from. ld-linux is the loader itself.
export const ALLOWED_LIBS = new Set([
  'libc.so.6',
  'libm.so.6',
  'libgcc_s.so.1',
  'libpipewire-0.3.so.0',
  'ld-linux-x86-64.so.2',
  'ld-linux-aarch64.so.1',
]);

// The helper needs the engine, which Bridge downloads, and a few of the above. The engine must be asked
// for first: it replaces functions of the C library and ends the program when that one comes before it.
export const ENGINE_LIB = 'libcef.so';

export const compareVersions = (a, b) => {
  const x = a.split('.').map(Number);
  const y = b.split('.').map(Number);
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    if ((x[i] ?? 0) !== (y[i] ?? 0)) return (x[i] ?? 0) - (y[i] ?? 0);
  }
  return 0;
};

// What a 64-bit little-endian ELF program needs: machine, loader, libraries, run paths, the newest
// GLIBC version it cannot start without, and whether it still has a symbol table.
export function elfInfo(b) {
  if (b.length < 64 || b.toString('latin1', 0, 4) !== '\x7fELF') throw new Error('not an ELF file');
  if (b[4] !== 2 || b[5] !== 1) throw new Error('not a 64-bit little-endian ELF file');
  const u16 = (o) => b.readUInt16LE(o);
  const u32 = (o) => b.readUInt32LE(o);
  const u64 = (o) => Number(b.readBigUInt64LE(o));
  const text = (o) => b.toString('latin1', o, b.indexOf(0, o));

  let interpreter = '';
  const [phoff, phsize, phnum] = [u64(32), u16(54), u16(56)];
  for (let i = 0; i < phnum; i++) {
    const p = phoff + i * phsize;
    if (u32(p) === 3) interpreter = text(u64(p + 8));
  }

  const [shoff, shsize, shnum] = [u64(40), u16(58), u16(60)];
  const sections = Array.from({ length: shnum }, (_, i) => {
    const s = shoff + i * shsize;
    return { type: u32(s + 4), offset: u64(s + 24), size: u64(s + 32), link: u32(s + 40), info: u32(s + 44) };
  });

  const needed = [];
  const runPaths = [];
  for (const s of sections.filter((x) => x.type === 6)) {
    const strings = sections[s.link].offset;
    for (let o = s.offset; o < s.offset + s.size && u64(o) !== 0; o += 16) {
      const tag = u64(o);
      if (tag === 1) needed.push(text(strings + u64(o + 8)));
      if (tag === 15 || tag === 29) runPaths.push(text(strings + u64(o + 8)));
    }
  }

  let glibc = '0';
  for (const s of sections.filter((x) => x.type === 0x6ffffffe)) {
    const strings = sections[s.link].offset;
    let entry = s.offset;
    for (let i = 0; i < s.info; i++) {
      let aux = entry + u32(entry + 8);
      for (let j = 0; j < u16(entry + 2); j++) {
        // A weak version (flag 2) does not stop the loader.
        const version = text(strings + u32(aux + 8)).match(/^GLIBC_(\d+(?:\.\d+)+)$/)?.[1];
        if (version && !(u16(aux + 4) & 2) && compareVersions(version, glibc) > 0) glibc = version;
        aux += u32(aux + 12);
      }
      entry += u32(entry + 12);
    }
  }

  return {
    machine: u16(18),
    interpreter,
    needed,
    runPaths,
    glibc,
    symbols: sections.some((s) => s.type === 2),
  };
}

const BLOCK = 512;

// A ustar archive of `entries` ({ name, mode, data } for a file, { name, mode } with a name ending
// in / for a folder), owned by root, every time `mtime`, compressed without a name or a time.
export function tarGz(entries, mtime) {
  const chunks = [];
  for (const { name, mode, data } of entries) {
    if (Buffer.byteLength(name) > 100) throw new Error(`name too long for the archive: ${name}`);
    const dir = name.endsWith('/');
    const size = dir ? 0 : data.length;
    const h = Buffer.alloc(BLOCK);
    const octal = (value, at, length) => h.write(value.toString(8).padStart(length - 1, '0') + '\0', at, 'latin1');
    h.write(name, 0, 'utf8');
    octal(mode, 100, 8);
    octal(0, 108, 8);
    octal(0, 116, 8);
    octal(size, 124, 12);
    octal(mtime, 136, 12);
    h.fill(' ', 148, 156);
    h.write(dir ? '5' : '0', 156, 'latin1');
    h.write('ustar\x0000', 257, 'latin1');
    h.write('root', 265, 'latin1');
    h.write('root', 297, 'latin1');
    h.write(h.reduce((sum, byte) => sum + byte, 0).toString(8).padStart(6, '0') + '\0 ', 148, 'latin1');
    chunks.push(h);
    if (size) chunks.push(data, Buffer.alloc((BLOCK - (size % BLOCK)) % BLOCK));
  }
  chunks.push(Buffer.alloc(2 * BLOCK));
  return gzipSync(Buffer.concat(chunks), { level: 9 });
}

export function readTarGz(archive) {
  const b = gunzipSync(archive);
  const entries = [];
  const text = (at, length) => b.toString('utf8', at, at + length).replace(/\0.*$/s, '');
  for (let o = 0; o + BLOCK <= b.length && b[o] !== 0; ) {
    const number = (at, length) => parseInt(text(o + at, length).trim() || '0', 8);
    const size = number(124, 12);
    entries.push({
      name: (text(o + 345, 155) ? `${text(o + 345, 155)}/` : '') + text(o, 100),
      mode: number(100, 8),
      uid: number(108, 8),
      gid: number(116, 8),
      mtime: number(136, 12),
      type: text(o + 156, 1) || '0',
      data: b.subarray(o + BLOCK, o + BLOCK + size),
    });
    o += BLOCK + Math.ceil(size / BLOCK) * BLOCK;
  }
  return entries;
}

const CRC = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let i = 0; i < 8; i++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
const crc32 = (data) => (data.reduce((c, byte) => CRC[(c ^ byte) & 255] ^ (c >>> 8), 0xffffffff) ^ 0xffffffff) >>> 0;

function chunk(type, data) {
  const out = Buffer.alloc(12 + data.length);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, 'latin1');
  data.copy(out, 8);
  out.writeUInt32BE(crc32(out.subarray(4, 8 + data.length)), 8 + data.length);
  return out;
}

// The picture of one size in an .ico, as a PNG file. Entries are PNG already or 32-bit DIBs with
// BGRA rows from the bottom up.
export function icoPng(ico, size) {
  for (let i = 0; i < ico.readUInt16LE(4); i++) {
    const at = 6 + 16 * i;
    if ((ico[at] || 256) !== size) continue;
    const data = ico.subarray(ico.readUInt32LE(at + 12), ico.readUInt32LE(at + 12) + ico.readUInt32LE(at + 8));
    if (data.toString('latin1', 1, 4) === 'PNG') return data;
    if (data.readUInt32LE(0) !== 40 || data.readUInt16LE(14) !== 32) throw new Error(`icon ${size}: not a 32-bit DIB`);
    const rows = Buffer.alloc(size * (1 + size * 4));
    for (let y = 0; y < size; y++) {
      const from = 40 + (size - 1 - y) * size * 4;
      for (let x = 0; x < size; x++) {
        const [blue, green, red, alpha] = data.subarray(from + x * 4, from + x * 4 + 4);
        rows.set([red, green, blue, alpha], y * (1 + size * 4) + 1 + x * 4);
      }
    }
    const header = Buffer.alloc(13);
    header.writeUInt32BE(size, 0);
    header.writeUInt32BE(size, 4);
    header.set([8, 6], 8);
    return Buffer.concat([
      Buffer.from('\x89PNG\r\n\x1a\n', 'latin1'),
      chunk('IHDR', header),
      chunk('IDAT', deflateSync(rows, { level: 9 })),
      chunk('IEND', Buffer.alloc(0)),
    ]);
  }
  throw new Error(`the icon has no ${size}x${size} picture`);
}
