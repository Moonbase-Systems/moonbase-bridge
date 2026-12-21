import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { AMBER, DARK, GREEN, GREY, RED, SMALL_SIZES, WHITE, allIcons, crc32, decodeIco, render } from './icon-win.mjs';

const px = (img, x, y) => [...img.rgba.subarray((y * img.width + x) * 4, (y * img.width + x) * 4 + 3)];
const near = (a, b, tol = 3) => a.every((v, i) => Math.abs(v - b[i]) <= tol);

test('crc32 matches the known check value', () => {
  assert.equal(crc32(Buffer.from('123456789')), 0xcbf43926);
});

test('the normal icon has the favicon colours at known places', () => {
  const img = { width: 256, rgba: render(256) };
  assert.ok(near(px(img, 128, 128), WHITE));
  assert.ok(near(px(img, 10, 10), GREEN));
  assert.ok(near(px(img, 245, 245), GREEN));
  assert.ok(near(px(img, 128, 20), DARK));
  assert.ok(near(px(img, 200, 40), DARK));
});

test('state icons differ where expected', () => {
  const at = (state, x, y) => px({ width: 64, rgba: render(64, state) }, x, y);
  assert.ok(near(at('update', 52, 52), AMBER));
  assert.ok(near(at('live', 52, 52), RED));
  assert.ok(near(at('error', 32, 32), GREY));
  assert.ok(near(at('error', 3, 3), GREY));
  assert.ok(near(at('normal', 52, 52), DARK));
});

test('every file decodes to the expected sizes and the same pixels as the renderer', () => {
  const files = allIcons();
  assert.deepEqual(Object.keys(files).sort(), [
    'moonbase-bridge-error.ico',
    'moonbase-bridge-live.ico',
    'moonbase-bridge-setup.ico',
    'moonbase-bridge-update.ico',
    'moonbase-bridge.ico',
  ]);
  const states = { 'moonbase-bridge.ico': 'normal', 'moonbase-bridge-update.ico': 'update', 'moonbase-bridge-live.ico': 'live', 'moonbase-bridge-error.ico': 'error', 'moonbase-bridge-setup.ico': 'normal' };
  for (const [name, data] of Object.entries(files)) {
    const images = decodeIco(data);
    const sizes = images.map((i) => i.width);
    assert.deepEqual(sizes, name === 'moonbase-bridge.ico' ? [...SMALL_SIZES, 256] : SMALL_SIZES, name);
    for (const img of images) {
      assert.equal(img.height, img.width);
      assert.equal(img.png, img.width === 256, `${name} ${img.width}`);
      assert.ok(img.rgba.equals(render(img.width, states[name])), `${name} ${img.width}`);
    }
  }
});

test('the committed icons are up to date', () => {
  const dir = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'packaging', 'icons');
  for (const [name, data] of Object.entries(allIcons())) {
    assert.ok(readFileSync(path.join(dir, name)).equals(data), `${name}: run node tools/icon-win.mjs`);
  }
});
