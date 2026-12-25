import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test, { after } from 'node:test';
import { inflateSync } from 'node:zlib';

import { checkLinuxPackage } from './check-package-linux.mjs';
import { DEV_ORIGINS, sha256File } from './package-common.mjs';
import { HELPER, compareVersions, elfInfo, icoPng, linuxFiles, readTarGz } from './package-linux-common.mjs';
import { archive, fillScript, packageFiles } from './package-linux.mjs';

const tmp = mkdtempSync(path.join(os.tmpdir(), 'package-linux-test-'));
after(() => rmSync(tmp, { recursive: true, force: true }));
const ORIGIN = 'https://studio.example';
let counter = 0;

// A small ELF: a loader, the needed libraries and the GLIBC versions, then `extra` bytes.
function fakeElf({ machine = 62, interpreter = '/lib64/ld-linux-x86-64.so.2', needed = ['libc.so.6'], versions = [['GLIBC_2.2.5', 0], ['GLIBC_2.39', 0]], extra = ORIGIN, symtab = false } = {}) {
  let strings = '\0';
  const string = (s) => {
    const at = strings.length;
    strings += `${s}\0`;
    return at;
  };
  const dynamic = Buffer.alloc(16 * (needed.length + 1));
  needed.forEach((lib, i) => {
    dynamic.writeBigUInt64LE(1n, 16 * i);
    dynamic.writeBigUInt64LE(BigInt(string(lib)), 16 * i + 8);
  });
  const verneed = Buffer.alloc(16 + 16 * versions.length);
  verneed.writeUInt16LE(versions.length, 2);
  verneed.writeUInt32LE(16, 8);
  versions.forEach(([version, flags], i) => {
    verneed.writeUInt16LE(flags, 16 + 16 * i + 4);
    verneed.writeUInt32LE(string(version), 16 + 16 * i + 8);
    verneed.writeUInt32LE(i + 1 < versions.length ? 16 : 0, 16 + 16 * i + 12);
  });
  const interp = Buffer.from(`${interpreter}\0`);
  const program = Buffer.alloc(56);
  program.writeUInt32LE(3, 0);

  const parts = [Buffer.from(strings), dynamic, verneed, interp];
  const offsets = [];
  let at = 64 + program.length;
  for (const part of parts) {
    offsets.push(at);
    at += part.length;
  }
  program.writeBigUInt64LE(BigInt(offsets[3]), 8);
  const sections = [[0, 0, 0, 0, 0], [3, 0, strings.length, 0, 0], [6, 1, dynamic.length, 1, 0], [0x6ffffffe, 2, verneed.length, 1, 1]];
  if (symtab) sections.push([2, 0, 0, 1, 0]);
  const table = Buffer.alloc(64 * sections.length);
  sections.forEach(([type, part, size, link, info], i) => {
    table.writeUInt32LE(type, 64 * i + 4);
    table.writeBigUInt64LE(BigInt(offsets[part]), 64 * i + 24);
    table.writeBigUInt64LE(BigInt(size), 64 * i + 32);
    table.writeUInt32LE(link, 64 * i + 40);
    table.writeUInt32LE(info, 64 * i + 44);
  });
  const header = Buffer.alloc(64);
  header.write('\x7fELF\x02\x01\x01', 0, 'latin1');
  header.writeUInt16LE(machine, 18);
  header.writeBigUInt64LE(64n, 32);
  header.writeUInt16LE(56, 54);
  header.writeUInt16LE(1, 56);
  header.writeBigUInt64LE(BigInt(at), 40);
  header.writeUInt16LE(64, 58);
  header.writeUInt16LE(sections.length, 60);
  return Buffer.concat([header, program, ...parts, table, Buffer.from(extra, 'latin1')]);
}

const sysroot = path.join(tmp, 'sysroot');
mkdirSync(path.join(sysroot, 'share/doc/rust'), { recursive: true });
writeFileSync(path.join(sysroot, 'share/doc/rust/COPYRIGHT-library.html'), '<html>');

// Builds a package with the real packaging files and a fake binary, then returns its problems.
function problems({ elf = {}, helperElf = {}, origins = ORIGIN, change = () => {}, repack = archive, rename = (n) => n, sum = true } = {}) {
  const dir = path.join(tmp, String(counter++));
  mkdirSync(dir);
  const exe = path.join(dir, 'exe');
  writeFileSync(exe, fakeElf({ extra: origins || DEV_ORIGINS, ...elf }));
  let helper;
  if ((elf.machine ?? 62) === 62) {
    helper = path.join(dir, 'helper');
    writeFileSync(helper, fakeElf({ needed: ['libcef.so', 'libgcc_s.so.1', 'libc.so.6'], extra: 'pages', ...helperElf }));
  }
  const { files, arch } = packageFiles({ exe, helper, origins, version: '0.1.0', sysroot });
  change(files);
  const name = rename(`moonbase-bridge-0.1.0-linux-${arch}${origins ? '' : '-dev'}`);
  const tar = path.join(dir, `${name}.tar.gz`);
  writeFileSync(tar, repack(name, files, 1_700_000_000));
  if (sum) writeFileSync(`${tar}.sha256`, `${sha256File(tar)}  ${name}.tar.gz\n`);
  return checkLinuxPackage({ tar, origins }).join('\n');
}

test('reads what a program needs, and leaves weak versions out', () => {
  const info = elfInfo(fakeElf({ needed: ['libm.so.6', 'libc.so.6'], versions: [['GLIBC_2.9', 0], ['GLIBC_2.34', 0], ['GLIBC_2.39', 2], ['GLIBC_ABI_DT_RELR', 0]] }));
  assert.deepEqual(info.needed, ['libm.so.6', 'libc.so.6']);
  assert.equal(info.glibc, '2.34');
  assert.equal(info.interpreter, '/lib64/ld-linux-x86-64.so.2');
  assert.ok(compareVersions('2.9', '2.34') < 0);
  assert.throws(() => elfInfo(Buffer.from('MZ')), /not an ELF/);
});

test('a good package of each architecture, and a dev package', () => {
  assert.equal(problems(), '');
  assert.equal(problems({ elf: { machine: 183, interpreter: '/lib/ld-linux-aarch64.so.1' } }), '');
  assert.equal(problems({ origins: '' }), '');
});

test('the same input gives the same archive, which tar can unpack', () => {
  const files = new Map([['moonbase-bridge', Buffer.from('x')], ['icons/a/b.png', Buffer.alloc(513, 1)]]);
  const one = archive('top', files, 5);
  assert.deepEqual(one, archive('top', new Map([...files].reverse()), 5));
  assert.deepEqual(readTarGz(one).map((e) => e.name), ['top/', 'top/icons/', 'top/icons/a/', 'top/icons/a/b.png', 'top/moonbase-bridge']);
  const tar = path.join(tmp, 'plain.tar.gz');
  writeFileSync(tar, one);
  assert.match(execFileSync('tar', ['-tzf', tar], { encoding: 'utf8' }), /top\/icons\/a\/b\.png/);
});

test('rejects a binary that does not fit', () => {
  for (const [elf, message] of [
    [{ needed: ['libc.so.6', 'libssl.so.3'] }, /needs libssl\.so\.3, which is not on the list/],
    [{ versions: [['GLIBC_2.40', 0]] }, /needs glibc 2\.40, newer than 2\.39/],
    [{ interpreter: '/nix/store/x/ld.so' }, /wants the loader/],
    [{ symtab: true }, /not stripped/],
    [{ extra: 'nothing' }, /does not contain the origins/],
    [{ extra: `${ORIGIN} http://localhost:3000` }, /localhost:3000 in a real package/],
    [{ extra: `${ORIGIN} /home/someone/x.rs` }, /contains a home path: \/home\/someone/],
  ]) {
    assert.match(problems({ elf }), message);
  }
  assert.throws(() => problems({ elf: { machine: 3 } }), /unknown machine/);
  for (const [helperElf, message] of [
    // Chromium ends the program when the C library comes before it.
    [{ needed: ['libc.so.6', 'libcef.so'] }, /moonbase-bridge-browser: asks for libc\.so\.6 before libcef\.so/],
    [{ needed: ['libcef.so', 'libgtk-3.so.0'] }, /moonbase-bridge-browser: needs libgtk-3\.so\.0/],
    [{ symtab: true }, /moonbase-bridge-browser: still has its symbol table/],
  ]) {
    assert.match(problems({ helperElf }), message);
  }
  assert.match(problems({ elf: { needed: ['libcef.so', 'libc.so.6'] } }), /moonbase-bridge: needs libcef\.so/);
});

test('rejects a package that does not fit', () => {
  assert.match(problems({ change: (f) => f.delete('README.txt') }), /missing file: README\.txt/);
  assert.match(problems({ change: (f) => f.set('secret.env', Buffer.from('x')) }), /unexpected file: secret\.env/);
  assert.match(problems({ change: (f) => f.set('README.txt', Buffer.from('x')) }), /SHA256SUMS does not match README\.txt/);
  assert.match(problems({ change: (f) => f.set('moonbase-bridge.service', Buffer.from('x')) }), /differs from the file/);
  assert.match(problems({ change: (f) => f.set('install.sh', Buffer.from('#!/bin/sh\n')) }), /install\.sh has GLIBC='undefined'/);
  assert.match(problems({ rename: (n) => n.replace('x64', 'arm64') }), /is not arm64/);
  assert.match(problems({ rename: (n) => `${n}-dev` }), /must not be named -dev/);
  assert.match(problems({ rename: () => 'bridge' }), /the name is not/);
  assert.match(problems({ sum: false }), /\.sha256 is missing/);
});

test('the list of files and the script placeholders', () => {
  for (const arch of ['x64', 'arm64']) assert.equal(new Set(linuxFiles(arch)).size, linuxFiles(arch).length);
  // The engine of web pages is for x64 only.
  assert.ok(linuxFiles('x64').includes(HELPER) && !linuxFiles('arm64').includes(HELPER));
  assert.equal(fillScript("V='{{VERSION}}' A='{{ARCH}}' G='{{GLIBC}}'", { version: '1', arch: 'x64', glibc: '2.39' }), "V='1' A='x64' G='2.39'");
});

test('turns a 32-bit icon entry into a PNG with the rows the right way up', () => {
  const dib = Buffer.alloc(40 + 16);
  dib.writeUInt32LE(40, 0);
  dib.writeUInt16LE(32, 14);
  // Bottom row first: blue, green. Then the top row: red, clear.
  dib.set([255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 0], 40);
  const head = Buffer.alloc(22);
  head.writeUInt16LE(1, 4);
  head.set([2, 2], 6);
  head.writeUInt32LE(dib.length, 14);
  head.writeUInt32LE(22, 18);
  const png = icoPng(Buffer.concat([head, dib]), 2);
  assert.equal(png.readUInt32BE(16), 2);
  const rows = inflateSync(png.subarray(41, 41 + png.readUInt32BE(33)));
  assert.deepEqual([...rows], [0, 255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 255, 0, 255]);
  assert.throws(() => icoPng(Buffer.concat([head, dib]), 48), /no 48x48/);
});
