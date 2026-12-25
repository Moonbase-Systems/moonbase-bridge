// packaging/linux/install.sh, run with temporary home folders. Every program it asks about the system is a
// fake on PATH, and PATH holds nothing else but a few basic tools, so the real systemd, ffmpeg and
// home of this computer are never touched.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test, { after } from 'node:test';
import { fileURLToPath } from 'node:url';

import { APP_ID, HELPER, ICON_SIZES, UNIT } from './package-linux-common.mjs';
import { fillScript } from './package-linux.mjs';
import { filesUnder } from './smoke-linux.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const tmp = mkdtempSync(path.join(os.tmpdir(), 'install-linux-'));
after(() => rmSync(tmp, { recursive: true, force: true }));
const skip = process.platform !== 'linux';

const which = (tool) => spawnSync('sh', ['-c', `command -v ${tool}`], { encoding: 'utf8' }).stdout.trim();
const TOOLS = ['sh', 'sed', 'awk', 'cp', 'mv', 'rm', 'mkdir', 'rmdir', 'chmod', 'cat', 'find', 'grep', 'readlink', 'tail', 'dirname'];
const ENCODERS = ' V....D libx264              libx264 H.264\n A....D aac                  AAC\n';
// The libraries that the script looks for, and `ldconfig -p` that knows Vulkan and `libs`.
const ENGINE_LIBS = readFileSync(path.join(root, 'packaging/linux/install.sh'), 'utf8').match(/^ENGINE_LIBS='([^']+)'$/m)[1].split(/\s+/);
const ldconfig = (libs) => ['libvulkan.so.1', ...libs].map((lib) => `echo "  ${lib} (libc6,x86-64) => /lib/${lib}"`).join('\n');
let counter = 0;

// A package folder, a HOME with a space, and fake system programs.
function setup({ version = '0.1.0', homeName = 'my home', helper = true, fakes = {} } = {}) {
  const dir = path.join(tmp, String(counter++));
  const pkg = path.join(dir, 'the package');
  const home = path.join(dir, homeName);
  const bin = path.join(dir, 'fakes');
  for (const d of [pkg, home, bin, path.join(pkg, 'licenses'), ...ICON_SIZES.map((n) => path.join(pkg, `icons/${n}x${n}`))]) {
    mkdirSync(d, { recursive: true });
  }
  const template = readFileSync(path.join(root, 'packaging/linux/install.sh'), 'utf8');
  writeFileSync(path.join(pkg, 'install.sh'), fillScript(template, { version, arch: 'x64', glibc: '2.39' }), { mode: 0o755 });
  // A real program that runs for a while when asked to, so that "Bridge runs" can be tried.
  // The shell, not `sleep`: where the coreutils are one program, a copy with another name ends at once.
  copyFileSync(realpathSync(which('sh')), path.join(pkg, 'moonbase-bridge'));
  if (helper) copyFileSync(realpathSync(which('sh')), path.join(pkg, HELPER));
  copyFileSync(path.join(root, 'packaging/linux', `${APP_ID}.desktop`), path.join(pkg, `${APP_ID}.desktop`));
  copyFileSync(path.join(root, 'docs', UNIT), path.join(pkg, UNIT));
  for (const n of ICON_SIZES) writeFileSync(path.join(pkg, `icons/${n}x${n}/${APP_ID}.png`), 'png');
  for (const f of ['README.txt', 'THIRD-PARTY-NOTICES.txt', 'LICENSE-MIT.txt', 'LICENSE-APACHE.txt', 'licenses/Rust-COPYRIGHT-library.html']) {
    writeFileSync(path.join(pkg, f), f);
  }

  const calls = path.join(dir, 'systemctl.log');
  const programs = {
    id: 'echo 1000',
    uname: 'echo x86_64',
    getconf: 'echo "glibc 2.39"',
    ldd: 'echo "  libc.so.6 => /lib/libc.so.6"',
    ldconfig: ldconfig(ENGINE_LIBS),
    // The answer of this computer about user namespaces must not decide.
    cat: `case "$1" in /proc/*) echo 0 ;; *) exec '${which('cat')}' "$@" ;; esac`,
    ffmpeg: `case "$1" in -version) echo "ffmpeg version 6.1.1-3 Copyright" ;; *) printf '%s' '${ENCODERS}' ;; esac`,
    // Nothing is active or enabled unless a test says so.
    systemctl: `echo "$*" >>'${calls}'\ncase "$2" in is-active | is-enabled) exit 1 ;; esac`,
    ...fakes,
  };
  for (const tool of TOOLS) symlinkSync(which(tool), path.join(bin, tool));
  for (const [name, body] of Object.entries(programs)) {
    rmSync(path.join(bin, name), { force: true });
    if (body !== null) writeFileSync(path.join(bin, name), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
  }

  const run = (args = [], env = {}, script = path.join(pkg, 'install.sh')) => {
    const result = spawnSync(path.join(bin, 'sh'), [script, ...args], {
      env: { HOME: home, PATH: bin, ...env },
      encoding: 'utf8',
    });
    return { status: result.status, out: result.stdout, err: result.stderr, all: result.stdout + result.stderr };
  };
  const ok = (...args) => {
    const result = run(...args);
    assert.equal(result.status, 0, result.all);
    return result;
  };
  const systemctl = () => (existsSync(calls) ? readFileSync(calls, 'utf8').trim().split('\n') : []);
  const at = (...p) => path.join(home, ...p);
  return { dir, pkg, home, bin, run, ok, at, systemctl };
}

const INSTALLED = (data) => [
  `${data}/applications/${APP_ID}.desktop`,
  ...ICON_SIZES.map((n) => `${data}/icons/hicolor/${n}x${n}/apps/${APP_ID}.png`),
  `${data}/moonbase-bridge/install.sh`,
  `${data}/moonbase-bridge/VERSION`,
];

test('installs for one user: binary, menu entry and icons, and no service', { skip }, () => {
  const t = setup();
  t.ok();
  for (const f of ['.local/bin/moonbase-bridge', `.local/bin/${HELPER}`, ...INSTALLED('.local/share')]) assert.ok(existsSync(t.at(f)), f);
  assert.equal(statSync(t.at('.local/bin', HELPER)).mode & 0o777, 0o755);
  assert.equal(statSync(t.at('.local/bin/moonbase-bridge')).mode & 0o777, 0o755);
  const desktop = readFileSync(t.at('.local/share/applications', `${APP_ID}.desktop`), 'utf8');
  assert.ok(desktop.includes(`\nExec="${t.at('.local/bin/moonbase-bridge')}"\n`), desktop);
  assert.deepEqual(t.systemctl(), []);
  assert.ok(!existsSync(t.at('.config')), 'neither an autostart entry nor a unit');
});

test('follows XDG_DATA_HOME and XDG_CONFIG_HOME, and ignores relative ones', { skip }, () => {
  const t = setup();
  const env = { XDG_DATA_HOME: t.at('my data/'), XDG_CONFIG_HOME: t.at('my config') };
  t.ok(['--service'], env);
  for (const f of INSTALLED('my data')) assert.ok(existsSync(t.at(f)), f);
  assert.ok(existsSync(t.at('my config/systemd/user', UNIT)));
  const relative = setup();
  relative.ok([], { XDG_DATA_HOME: 'data' });
  assert.ok(existsSync(relative.at(INSTALLED('.local/share')[0])));
});

test('escapes the Exec path as Bridge does for its autostart entry', { skip }, () => {
  // The same characters as in the test of crates/bridge-tray/src/linux/autostart.rs.
  const t = setup({ homeName: 'x $H`"\\%f' });
  t.ok();
  const desktop = readFileSync(t.at('.local/share/applications', `${APP_ID}.desktop`), 'utf8');
  const exec = desktop.split('\n').find((l) => l.startsWith('Exec='));
  assert.equal(exec, `Exec="${t.dir}/x \\\\$H\\\\\`\\\\"\\\\\\\\%%f/.local/bin/moonbase-bridge"`);
});

test('speaks Polish when the locale is Polish', { skip }, () => {
  const t = setup();
  assert.match(t.ok([], { LANG: 'pl_PL.UTF-8' }).out, /Zainstalowano/);
  assert.match(t.ok([], { LANG: 'pl_PL.UTF-8', LC_ALL: 'C' }).out, /is upgraded/);
  assert.match(t.ok(['--help'], { LC_MESSAGES: 'pl_PL' }).out, /Użycie/);
});

test('refuses unsafe places and computers the program cannot run on, and writes nothing', { skip }, () => {
  const cases = [
    [{}, [], { HOME: '' }, /HOME is empty/],
    [{}, [], { HOME: '/' }, /must not be \//],
    [{}, [], { HOME: 'here' }, /not an absolute path/],
    [{ fakes: { id: 'echo 0' } }, [], {}, /do not run as root/],
    [{ fakes: { uname: 'echo aarch64' } }, [], {}, /for x64 and this computer is aarch64/],
    [{ fakes: { getconf: 'echo "glibc 2.35"' } }, [], {}, /you have glibc 2\.35 and 2\.39/],
    [{ fakes: { getconf: 'exit 1' } }, [], {}, /cannot find glibc/],
    [{ fakes: { ldd: 'echo "  libpipewire-0.3.so.0 => not found"' } }, [], {}, /sudo apt install libpipewire[\s\S]*sudo dnf install pipewire-libs[\s\S]*sudo pacman -S pipewire/],
    [{}, ['--purge'], {}, /only with --uninstall/],
    [{}, ['--what'], {}, /unknown option/],
  ];
  for (const [options, args, env, message] of cases) {
    const t = setup(options);
    const result = t.run(args, env);
    assert.notEqual(result.status, 0, result.all);
    assert.match(result.err, message);
    assert.deepEqual(filesUnder(t.home), []);
  }
  setup({ fakes: { id: 'echo 0' } }).ok(['--allow-root']);
  setup({ fakes: { getconf: 'echo "glibc 2.41"' } }).ok();
});

test('warns about ffmpeg and Vulkan and installs anyway', { skip }, () => {
  const help = /sudo apt install ffmpeg[\s\S]*sudo pacman -S ffmpeg[\s\S]*rpmfusion-free-release-\$\(rpm -E %fedora\)[\s\S]*sudo dnf/;
  const without = (encoders, version = '6.1.1') => ({
    ffmpeg: `case "$1" in -version) echo "ffmpeg version ${version} Copyright" ;; *) printf '%s' '${encoders}' ;; esac`,
  });
  for (const [fakes, message] of [
    [{ ffmpeg: null }, /ffmpeg is missing/],
    [without(' A....D aac  AAC\n'), /lacks the encoders: libx264\./],
    [without(''), /lacks the encoders: libx264 aac\./],
    [without(ENCODERS, '4.4.2'), /4\.4\.2 is too old/],
    [without(ENCODERS, 'N-1234-gabc'), /cannot read the version/],
    [{ ldconfig: 'echo "  libc.so.6 => /lib/libc.so.6"' }, /Vulkan[\s\S]*apt install libvulkan1/],
  ]) {
    const t = setup({ fakes });
    const result = t.ok();
    assert.match(result.err, message);
    if (!/version|old|Vulkan/.test(String(message))) assert.match(result.err, help);
    assert.ok(existsSync(t.at('.local/bin/moonbase-bridge')));
  }
  assert.equal(setup({ fakes: without(ENCODERS, 'n7.1.1') }).ok().err, '');
});

test('says what the engine of web pages lacks, and installs anyway', { skip }, () => {
  const some = ENGINE_LIBS.filter((lib) => !['libnss3.so', 'libasound.so.2'].includes(lib));
  const lacking = setup({ fakes: { ldconfig: ldconfig(some) } }).ok().err;
  assert.match(lacking, /libraries for web pages are missing: libasound\.so\.2 libnss3\.so\n[\s\S]*apt install libnss3[\s\S]*dnf install nss[\s\S]*pacman -S nss/);
  const restricted = { cat: `case "$1" in /proc/*) echo 1 ;; *) exec '${which('cat')}' "$@" ;; esac` };
  assert.match(setup({ fakes: restricted }).ok().err, /does not allow the engine of web pages its sandbox[\s\S]*README\.txt/);
  // The package for arm64 has no helper, so there is nothing to say and nothing to install.
  const t = setup({ helper: false, fakes: { ...restricted, ldconfig: ldconfig([]) } });
  assert.equal(t.ok().err, '');
  assert.ok(!existsSync(t.at('.local/bin', HELPER)));
});

test('--service installs and starts the unit, without an autostart entry', { skip }, () => {
  const t = setup({ homeName: '100% mine' });
  mkdirSync(t.at('.config/autostart'), { recursive: true });
  writeFileSync(t.at('.config/autostart/moonbase-bridge.desktop'), 'entry');
  t.ok(['--service']);
  const unit = readFileSync(t.at('.config/systemd/user', UNIT), 'utf8');
  assert.ok(unit.includes(`\nExecStart="${t.dir}/100%% mine/.local/bin/moonbase-bridge"\n`), unit);
  assert.ok(unit.includes('WantedBy=default.target'));
  assert.ok(!existsSync(t.at('.config/autostart/moonbase-bridge.desktop')));
  assert.deepEqual(t.systemctl(), ['--user daemon-reload', `--user enable ${UNIT}`, `--user start ${UNIT}`]);
});

test('--service says so when systemd refuses, and refuses a path a unit cannot carry', { skip }, () => {
  const t = setup({ fakes: { systemctl: 'exit 1' } });
  const result = t.run(['--service']);
  assert.equal(result.status, 1);
  assert.match(result.err, /could not enable the service/);
  assert.ok(existsSync(t.at('.local/bin/moonbase-bridge')));
  const odd = setup({ homeName: 'a$b' });
  assert.match(odd.run(['--service']).err, /cannot carry this path/);
  assert.deepEqual(filesUnder(odd.home), []);
  assert.match(setup({ fakes: { systemctl: null } }).run(['--service']).err, /there is no systemctl/);
});

test('an upgrade keeps the service and only says to restart it', { skip }, () => {
  const t = setup({ version: '0.2.0', fakes: { systemctl: 'exit 0' } });
  const log = path.join(t.dir, 'calls');
  t.ok(['--service']);
  writeFileSync(path.join(t.bin, 'systemctl'), `#!/bin/sh\necho "$*" >>'${log}'\n`, { mode: 0o755 });
  writeFileSync(t.at('.config/systemd/user', UNIT), '# Installed by install.sh of Moonbase Bridge.\nold\n');
  const result = t.ok();
  assert.match(result.out, /upgraded to 0\.2\.0/);
  assert.match(result.out, /systemctl --user restart moonbase-bridge\.service/);
  assert.match(readFileSync(t.at('.config/systemd/user', UNIT), 'utf8'), /ExecStart=/);
  assert.doesNotMatch(readFileSync(log, 'utf8'), /restart|enable |start /);
});

test('replaces the program while it runs', { skip }, async () => {
  const t = setup();
  t.ok();
  const bin = t.at('.local/bin/moonbase-bridge');
  // Reads commands until its input is closed.
  const running = spawn(bin, [], { stdio: ['pipe', 'ignore', 'inherit'] });
  try {
    await new Promise((resolve) => running.once('spawn', resolve));
    const before = statSync(bin).ino;
    const result = t.ok();
    assert.match(result.out, /The old version still runs/);
    assert.notEqual(statSync(bin).ino, before);
    // Still recognised once its file has been replaced.
    assert.match(t.ok().out, /The old version still runs/);
    const purge = t.run(['--uninstall', '--purge']);
    assert.notEqual(purge.status, 0);
    assert.match(purge.err, /Bridge is running/);
    assert.ok(existsSync(bin));
    assert.match(t.ok(['--uninstall']).err, /still running/);
    assert.equal(running.exitCode, null, 'the program ran all the time');
  } finally {
    running.kill();
  }
});

// What Bridge makes while it is used.
function use(t) {
  const files = {
    '.local/share/moonbase/bridge/hotkeys.json': '{}',
    '.local/share/moonbase/bridge/portal-tokens.json': '{}',
    '.local/share/moonbase/bridge/assets/ab/file': 'x',
    '.local/share/moonbase/bridge/inside/kept.mkv': 'recording',
    '.local/state/moonbase/bridge/logs/bridge.log': 'x',
    '.config/autostart/moonbase-bridge.desktop': 'entry',
    'Filmy moje/Moonbase/show.mkv': 'recording',
    '.config/user-dirs.dirs': 'XDG_VIDEOS_DIR="$HOME/Filmy moje"\n',
    '.local/share/other/keep': 'x',
  };
  for (const [f, text] of Object.entries(files)) {
    mkdirSync(path.dirname(t.at(f)), { recursive: true });
    writeFileSync(t.at(f), text);
  }
}

test('--uninstall removes what was installed and leaves data and recordings', { skip }, () => {
  const t = setup();
  t.ok(['--service']);
  use(t);
  // The installed copy of the script, without the package.
  rmSync(path.join(t.pkg, 'moonbase-bridge'));
  const result = t.ok(['--uninstall'], {}, t.at('.local/share/moonbase-bridge/install.sh'));
  assert.ok(t.systemctl().includes(`--user disable --now ${UNIT}`));
  assert.ok(result.out.includes(t.at('.local/share/moonbase/bridge')));
  assert.ok(result.out.includes(t.at('Filmy moje/Moonbase')), result.out);
  assert.deepEqual(filesUnder(t.home), [
    '.config/user-dirs.dirs',
    '.local/share/moonbase/bridge/assets/ab/file',
    '.local/share/moonbase/bridge/hotkeys.json',
    '.local/share/moonbase/bridge/inside/kept.mkv',
    '.local/share/moonbase/bridge/portal-tokens.json',
    '.local/share/other/keep',
    '.local/state/moonbase/bridge/logs/bridge.log',
    'Filmy moje/Moonbase/show.mkv',
  ]);
});

test('--purge removes data and logs, never a recording', { skip }, () => {
  const t = setup();
  t.ok();
  use(t);
  const result = t.ok(['--uninstall', '--purge']);
  assert.match(result.err, /recordings are left in/);
  assert.deepEqual(filesUnder(t.home), [
    '.config/user-dirs.dirs',
    '.local/share/moonbase/bridge/inside/kept.mkv',
    '.local/share/other/keep',
    'Filmy moje/Moonbase/show.mkv',
  ]);
});

test('--uninstall leaves a unit it did not write', { skip }, () => {
  const t = setup();
  t.ok();
  mkdirSync(t.at('.config/systemd/user'), { recursive: true });
  writeFileSync(t.at('.config/systemd/user', UNIT), '[Service]\nExecStart=/opt/x\n');
  t.ok();
  assert.equal(readFileSync(t.at('.config/systemd/user', UNIT), 'utf8'), '[Service]\nExecStart=/opt/x\n');
  assert.match(t.ok(['--uninstall']).out, /did not write/);
  assert.ok(existsSync(t.at('.config/systemd/user', UNIT)));
});
