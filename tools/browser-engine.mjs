// The list of browser engines for Linux (ADR-023): crates/bridge-modules/engines/linux-x86_64.json.
// Bridge is built with it, and a signed copy on the branch `browser-engines` offers newer engines to
// Bridges that run already.
//
//   node tools/browser-engine.mjs newest              is there a newer stable engine? Prints JSON
//   node tools/browser-engine.mjs add [version]       download it, measure its files, add it to the list
//   node tools/browser-engine.mjs withdraw <version>  nobody should use this version any more
//   node tools/browser-engine.mjs publish [ref]       show what is new in the list of `ref` (origin/dev), ask,
//                                                     then sign it and push it. --yes: the answer is yes
//
// `publish` runs on the computer of the key's owner. The key is in no repository and never in CI:
// MOONBASE_ENGINE_KEY, or ~/.config/moonbase/bridge-engine/list-signing-key.pem.

import { execFileSync } from 'node:child_process';
import { createHash, createPrivateKey, createPublicKey, sign, verify } from 'node:crypto';
import { createWriteStream, existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline/promises';
import { Readable, Transform } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const LIST = 'crates/bridge-modules/engines/linux-x86_64.json';
const ENGINES = 'crates/bridge-modules/src/engines.rs';
const SERVER = 'https://cef-builds.spotifycdn.com/';
const BRANCH = 'browser-engines';
const PUBLISHED = 'linux-x86_64.json';
const SIGNED_FOR = 'moonbase-bridge browser engines v1\n';

const numbers = (version) => version.split('.').map(Number);

// Negative when `a` is older.
export function compare(a, b) {
  const [left, right] = [numbers(a), numbers(b)];
  return left[0] - right[0] || left[1] - right[1] || left[2] - right[2];
}

// The short version of a build: `158.0.7+g8900448+chromium-158.0.8127.108` is `158.0.7`.
const short = (build) => build.cef_version.split('+')[0];

// The name becomes a path on this computer, so nothing else is taken.
const ARCHIVE = /^cef_binary_[\w.+-]+_linux64_minimal\.tar\.(bz2|xz)$/;

// Stable builds with a small archive. Several branches are published side by side, so the date says
// nothing about which one is newest.
export function stableBuilds(index) {
  const builds = index.linux64.versions
    .filter((build) => build.channel === 'stable' && /^\d+\.\d+\.\d+$/.test(short(build)))
    .flatMap((build) => {
      const file = build.files.find((candidate) => candidate.type === 'minimal');
      return file ? [{ version: short(build), chromium: build.chromium_version, ...file }] : [];
    })
    .sort((a, b) => compare(b.version, a.version));
  if (builds.length === 0) throw new Error('the index has no stable build: its form changed');
  const strange = builds.find((build) => !ARCHIVE.test(build.name));
  if (strange) throw new Error(`an unexpected name of an archive: ${strange.name}`);
  return builds;
}

// The build to add: the newest one, when the list has nothing as new.
export function newerBuild(index, list) {
  const [newest] = stableBuilds(index);
  return newest && compare(newest.version, list.versions[0].version) > 0 ? newest : null;
}

export function addVersion(list, entry) {
  if (list.versions.some((known) => known.version === entry.version)) {
    throw new Error(`${entry.version} is in the list already`);
  }
  const versions = [...list.versions, entry].sort((a, b) => compare(b.version, a.version));
  return { ...list, serial: list.serial + 1, versions };
}

export function withdrawVersion(list, version) {
  const entry = list.versions.find((known) => known.version === version);
  if (!entry || entry.withdrawn) throw new Error(`${version} is not in the list, or withdrawn already`);
  if (list.versions.filter((known) => !known.withdrawn).length === 1) {
    throw new Error(`${version} is the only engine: add another one first`);
  }
  const versions = list.versions.map((known) => (known === entry ? { ...known, withdrawn: true } : known));
  return { ...list, serial: list.serial + 1, versions };
}

// Throws unless Bridges with the list `before` can take `after`.
export function checkFollows(before, after) {
  if (after.serial <= before.serial) throw new Error(`the serial ${after.serial} is not above ${before.serial}`);
  for (const old of before.versions) {
    const now = after.versions.find((entry) => entry.version === old.version);
    if (!now) throw new Error(`${old.version} is gone: withdraw it instead, a Bridge that runs it needs its sums`);
    const same = JSON.stringify([old.archive, old.folder, old.files]);
    if (JSON.stringify([now.archive, now.folder, now.files]) !== same) throw new Error(`${old.version} has other files`);
  }
}

// What a person reads before the key signs `after`. Throws when an engine does not come from CEF.
export function describeChanges(before, after) {
  const elsewhere = after.versions.find((entry) => !entry.archive.url.startsWith(SERVER));
  if (elsewhere) throw new Error(`${elsewhere.version} is not on ${SERVER}: ${elsewhere.archive.url}`);
  const lines = after.versions.flatMap((entry) => {
    const old = before?.versions.find((known) => known.version === entry.version);
    if (!old) {
      const { url, size, sha256 } = entry.archive;
      return [`new       ${entry.version}${entry.withdrawn ? ' (withdrawn)' : ''}`, `  ${url}`, `  ${size} bytes, sha256 ${sha256}`];
    }
    return ['withdrawn', 'minBridge', 'maxBridge', 'chromium']
      .filter((field) => (old[field] ?? null) !== (entry[field] ?? null))
      .map((field) => `changed   ${entry.version}: ${field} ${old[field] ?? null} -> ${entry[field] ?? null}`);
  });
  return [`serial    ${before?.serial ?? 'none'} -> ${after.serial}`, ...lines].join('\n');
}

async function agreed(yes) {
  if (yes) return true;
  if (!process.stdin.isTTY) throw new Error('nobody to ask: read the changes above, then add --yes');
  const terminal = createInterface({ input: process.stdin, output: process.stdout });
  const answer = await terminal.question('Sign and publish this for every Bridge on Linux? Type yes: ');
  terminal.close();
  return answer.trim() === 'yes';
}

export function signList(text, key) {
  const signature = sign(null, Buffer.from(SIGNED_FOR + text), key).toString('hex');
  return `${JSON.stringify({ list: text, signature }, null, 2)}\n`;
}

// The list in a published file. Throws unless the key of `publicKey` (32 bytes) signed it.
export function openSigned(published, publicKey) {
  const prefix = Buffer.from('302a300506032b6570032100', 'hex');
  const key = createPublicKey({ key: Buffer.concat([prefix, publicKey]), format: 'der', type: 'spki' });
  const { list, signature } = JSON.parse(published);
  if (!verify(null, Buffer.from(SIGNED_FOR + list), key, Buffer.from(signature, 'hex'))) {
    throw new Error('the signature is wrong');
  }
  return JSON.parse(list);
}

// The public key Bridge is built with.
export function builtInKey(source) {
  const bytes = source.match(/LIST_KEY: \[u8; 32\] = \[([^\]]+)\]/)?.[1].match(/0x[0-9a-f]{2}/g) ?? [];
  if (bytes.length !== 32) throw new Error('no LIST_KEY in engines.rs');
  return Buffer.from(bytes.map(Number));
}

const readList = () => JSON.parse(readFileSync(path.join(ROOT, LIST), 'utf8'));
const writeList = (list) => writeFileSync(path.join(ROOT, LIST), `${JSON.stringify(list, null, 2)}\n`);

async function readIndex() {
  const response = await fetch(`${SERVER}index.json`);
  if (!response.ok) throw new Error(`index.json: ${response.status}`);
  return response.json();
}

async function download(build, file) {
  const response = await fetch(SERVER + encodeURIComponent(build.name));
  if (!response.ok) throw new Error(`${build.name}: ${response.status}`);
  const [sha1, sha256] = [createHash('sha1'), createHash('sha256')];
  const measure = new Transform({
    transform(chunk, _, done) {
      sha1.update(chunk);
      sha256.update(chunk);
      done(null, chunk);
    },
  });
  await pipeline(Readable.fromWeb(response.body), measure, createWriteStream(file));
  const { size } = statSync(file);
  // The index is the only place where the project says what its files are.
  if (size !== build.size || sha1.digest('hex') !== build.sha1) throw new Error(`${build.name} does not match the index`);
  return { url: SERVER + encodeURIComponent(build.name), sha256: sha256.digest('hex'), size };
}

async function add(version) {
  const [index, list] = [await readIndex(), readList()];
  const build = version ? stableBuilds(index).find((known) => known.version === version) : newerBuild(index, list);
  if (!build) throw new Error(version ? `no stable build ${version}` : 'the newest stable build is in the list');
  const work = mkdtempSync(path.join(process.env.MOONBASE_WORK_DIR ?? tmpdir(), 'browser-engine-'));
  try {
    const file = path.join(work, build.name);
    console.error(`downloading ${build.name}`);
    const archive = await download(build, file);
    const folder = build.name.replace(/\.tar\.\w+$/, '');
    const run = ['run', '--locked', '--release', '-p', 'bridge-modules', '--example', 'measure_engine', '--', file, folder];
    const files = JSON.parse(execFileSync('cargo', run, { cwd: ROOT, stdio: ['ignore', 'pipe', 'inherit'] }));
    const entry = { version: build.version, chromium: build.chromium, withdrawn: false, minBridge: null };
    writeList(addVersion(list, { ...entry, archive, folder, files }));
    console.log(`${build.version} (Chromium ${build.chromium}) is in ${LIST}. Now run: just test-browser`);
  } finally {
    rmSync(work, { recursive: true });
  }
}

const git = (args, options = {}) => execFileSync('git', args, { cwd: ROOT, encoding: 'utf8', ...options }).trim();

async function publish(ref, yes) {
  const keyFile =
    process.env.MOONBASE_ENGINE_KEY ?? path.join(homedir(), '.config/moonbase/bridge-engine/list-signing-key.pem');
  if (!existsSync(keyFile)) throw new Error(`no key at ${keyFile}`);
  git(['fetch', '--quiet', 'origin']);
  // What was reviewed and merged, not what lies in this folder.
  const text = execFileSync('git', ['show', `${ref}:${LIST}`], { cwd: ROOT, encoding: 'utf8' });
  const publicKey = builtInKey(git(['show', `${ref}:${ENGINES}`]));
  const list = JSON.parse(text);
  const there = git(['ls-remote', '--heads', 'origin', BRANCH]) !== '';
  const parent = there ? git(['rev-parse', `origin/${BRANCH}`]) : null;
  const before = parent && openSigned(git(['show', `${parent}:${PUBLISHED}`]), publicKey);
  if (before) checkFollows(before, list);
  console.log(describeChanges(before, list));
  if (!(await agreed(yes))) throw new Error('nothing was published');

  const signed = signList(text, createPrivateKey(readFileSync(keyFile)));
  // Bridge must be able to read it with the key it was built with.
  openSigned(signed, publicKey);
  // A commit with this one file, without touching the working folder.
  const blob = git(['hash-object', '-w', '--stdin'], { input: signed });
  const tree = git(['mktree'], { input: `100644 blob ${blob}\t${PUBLISHED}\n` });
  const message = `chore: browser engines, serial ${list.serial}`;
  const commit = git(['commit-tree', tree, ...(parent ? ['-p', parent] : []), '-m', message]);
  // Without the hooks: they build and test Bridge, and there is nothing of it in this commit.
  git(['push', '--quiet', '--no-verify', 'origin', `${commit}:refs/heads/${BRANCH}`]);
  console.log(`published: serial ${list.serial}, newest engine ${list.versions[0].version}`);
}

async function main(args) {
  const yes = args.includes('--yes');
  const [command, argument] = args.filter((arg) => arg !== '--yes');
  switch (command) {
    case 'newest': {
      const build = newerBuild(await readIndex(), readList());
      console.log(JSON.stringify(build && { version: build.version, chromium: build.chromium }));
      return;
    }
    case 'add':
      return add(argument);
    case 'withdraw':
      return writeList(withdrawVersion(readList(), argument));
    case 'publish':
      return publish(argument ?? 'origin/dev', yes);
    default:
      throw new Error('usage: browser-engine.mjs newest | add [version] | withdraw <version> | publish [ref] [--yes]');
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
