# Moonbase Bridge

## Local execution engine for Moonbase Studio

Moonbase Bridge is a separate process that the operator downloads and runs next to [Moonbase Studio](https://github.com/Moonbase-Systems/moonbase-studio-web). It has no operator window; on Windows it shows an icon in the tray. Studio edits the project document. Bridge executes it.

- It opens cameras, microphones, screens, and media files.
- It renders **one Program Output** in `scene.elements` order.
- FFmpeg publishes that same picture and the program mix over **RTMP**.
- It reports session state, devices, and runtime numbers (FPS, bitrate, latency, CPU, memory) back to Studio.

Studio works on its own (**Standalone**): edit, undo, and save. With Bridge running it switches to **Connected**, and streaming, the program frame, monitoring, and the director become available. Losing Studio does not stop a running program. Losing Bridge does not stop editing. Losing one source does not stop the program.

From stage 11, Bridge also runs the automatic director: it picks one of the scenes the operator marked in Studio, from microphone levels and camera frames. The director does not write the project. Its failure turns automatic switching off and does not stop the program.

> **Status (25 December 2026):** [release 0.3.0](https://github.com/Moonbase-Systems/moonbase-bridge/releases/latest) for Windows x64 is out (contract 1.17). The code is at contract 1.23. On Windows Bridge renders and mixes the program, streams, records, plays web pages and runs the director. On Linux everything is built and passes automated tests; it has not been tried with real devices and desktops yet. What is left is in [`docs/plan.md`](./docs/plan.md) (Polish). Work is tracked in Linear, project **Moonbase Bridge**.
>
> **New to the code?** Start with the map: [`docs/README.md`](./docs/README.md).

## Supported platforms

| OS | Architectures | Notes |
| --- | --- | --- |
| Windows 10 / 11 | x64 | Released. `ffmpeg.exe` ships with the package. arm64 is only built by CI on `main` |
| Linux | x64, arm64 | Package ready, not released yet. glibc 2.39 or newer, PipeWire, Vulkan, `ffmpeg` |

The two systems do **not** have the same features. On Linux web pages need an engine that Bridge downloads when Studio asks for it (340 MB, x64 only). Screens and windows are picked in the dialog of the desktop there, not from a list, and updates are installed by hand. The Linux plan is in [`docs/linux-plan.md`](./docs/linux-plan.md), and the trials on a real desktop that are still to be done are in [`docs/linux-trial.md`](./docs/linux-trial.md) (both Polish). Device ids are platform-specific, so a project moved between Windows and Linux needs its cameras assigned again.

## Install on Linux

Needs glibc 2.39 or newer (Ubuntu 24.04, Fedora 40, Debian 13, current Arch), PipeWire, a Vulkan driver and `ffmpeg` 6.0 or newer with `libx264` and `aac`. On Fedora take `ffmpeg` from [RPM Fusion](https://rpmfusion.org/Configuration): `ffmpeg-free` cannot encode with libx264.

```bash
tar -xzf moonbase-bridge-<version>-linux-x64.tar.gz
cd moonbase-bridge-<version>-linux-x64
./install.sh             # no sudo; --service runs it as a systemd user service
```

It installs into `~/.local`, downloads nothing and says what the system lacks. Web pages need one more download, from Studio, and on Ubuntu a permission (see `README.txt` in the package). Run it again from a newer package to upgrade. `~/.local/share/moonbase-bridge/install.sh --uninstall` removes it; data and recordings stay, and `--purge` removes the data too, never recordings.

## Development

### Requirements

- [rustup](https://rustup.rs). The toolchain version comes from [`rust-toolchain.toml`](./rust-toolchain.toml).
- Tools:

  ```bash
  # Arch Linux
  sudo pacman -S --needed just taplo-cli typos cargo-deny cargo-nextest committed

  # Anywhere else (or cargo install --locked ...)
  cargo binstall just taplo-cli typos-cli cargo-deny cargo-nextest committed

  # Git hooks
  cargo binstall prek

  # Third-party notices (`just notices`), exactly this version
  cargo install --locked cargo-about --version 0.9.3 --features cli
  ```

- On Linux, the PipeWire headers and libclang (the bindings are generated while building):

  ```bash
  # Arch Linux
  sudo pacman -S --needed pipewire clang pkgconf

  # Debian and Ubuntu
  sudo apt install libpipewire-0.3-dev libclang-dev pkg-config
  ```

  The Linux program needs `libpipewire-0.3.so.0` to start; a desktop with PipeWire has it.
- On Linux, to use cameras the user that runs Bridge must be able to open `/dev/video*`. A desktop with systemd gives this to whoever is signed in at the computer. Elsewhere join the `video` group: `sudo usermod -aG video "$USER"`, then sign in again. Without access the camera is not listed and the log says why.

### Running

```bash
# debug build with debug logs
just run

# release build
just build
./target/release/moonbase-bridge --help
```

### Studio connection

Bridge listens on `127.0.0.1:9473`. Use that address, not `localhost`: `localhost` can resolve to IPv6, and Bridge does not bind `::1`.

- `GET http://127.0.0.1:9473/health` returns the contract version and the package version. It does not open a session.
- `GET ws://127.0.0.1:9473/ws` is the WebSocket for commands and events.
- `GET /program.mjpeg`, `/preview.mjpeg` and `/sources/{sourceId}.mjpeg`, `.rgba` or `.jpg` are pictures of Program, of the next scene and of one source.
- `POST /assets/missing` and `PUT /assets/{sha256}` bring the project's files to Bridge.

The details are in [`docs/contract.md`](./docs/contract.md).

### Streaming

Bridge publishes with `ffmpeg` (ADR-003). It looks for `--ffmpeg` / `MOONBASE_BRIDGE_FFMPEG`, then `ffmpeg` next to its own executable, then `PATH`. At start it test-encodes with each H.264 encoder the system may have (NVENC, QSV, AMF on Windows; NVENC, VA-API on Linux; `libx264` everywhere) and reports the ones that work in `capabilities.encoders`. Without a working `ffmpeg`, `stream.start` answers `not_supported`. The stream carries Program Output and the program mix. `--test-pattern` sends a test pattern instead.

- Linux: `sudo apt install ffmpeg` (6.0 or newer). VA-API uses the first card under `/dev/dri` that encodes; `--vaapi-device` / `MOONBASE_BRIDGE_VAAPI_DEVICE` names another, such as `/dev/dri/renderD129`.
- Windows from WSL: `just fetch-ffmpeg-win` downloads a pinned build; `just run-win` copies it next to the `.exe`.

The RTMP address, key, bitrate, and encoder come from the project (`settings.output`, set in Studio under Options → Transmission). The key never appears in logs. While the stream runs, Bridge sends `runtime.stats` once a second.

`--simulate-output` (`MOONBASE_BRIDGE_SIMULATE_OUTPUT`) pretends to publish without `ffmpeg`: `stream.start` goes live after half a second and nothing leaves the machine.

`--port` or `MOONBASE_BRIDGE_PORT` changes the port. A browser may open the socket only when its `Origin` is allowed. The default list is `http://localhost:3000` and `http://127.0.0.1:3000`; released packages are built with `https://app.moonbasestudio.pl` instead. An explicit `--origin` (repeat the flag) or a comma-separated `MOONBASE_BRIDGE_ORIGIN` replaces the defaults. Clients that omit `Origin`, such as curl, are accepted. A page in the browser cannot omit it. There is no token: the socket is loopback-only, and the check stops another website, not another process on the machine.

```bash
curl -s http://127.0.0.1:9473/health
```

Studio finds Bridge on its own. Start both and open the editor:

```bash
just run-win
```

```bash
pnpm dev   # in moonbase-studio-web
```

The **Bridge** dot in the Studio top bar turns green after the handshake, and its tooltip names the Bridge version and OS. It goes dark within seconds when Bridge stops, and comes back without a reload when Bridge starts again. Red means another contract major: update Bridge. `PUBLIC_BRIDGE_URL` in Studio changes the address.

### Local RTMP for streaming tests

MediaMTX in Docker receives what Bridge (or FFmpeg) publishes. Full steps in [`docs/rtmp-dev.md`](./docs/rtmp-dev.md).

```bash
just rtmp-up            # start ingest on 127.0.0.1:1935
just rtmp-publish-test  # test pattern from FFmpeg, without Bridge
just rtmp-play          # watch in ffplay
just rtmp-down          # stop the server
```

Default publish URL: `rtmp://127.0.0.1:1935/live/moonbase`.

Logs go to stderr and to a daily file:

- Windows: `%LOCALAPPDATA%\Moonbase\Bridge\logs`
- Linux: `$XDG_STATE_HOME/moonbase/bridge/logs` (usually `~/.local/state/...`)

Use `--log-dir` / `MOONBASE_BRIDGE_LOG_DIR` and `--log-filter` / `MOONBASE_BRIDGE_LOG` to change them. On Linux you can run Bridge as a user service, see [`docs/moonbase-bridge.service`](./docs/moonbase-bridge.service).

### The Linux desktop

- Tray icon: a StatusNotifierItem. GNOME shows it only with the AppIndicator extension; without a tray host Bridge runs without an icon. While a stream or recording is live, Quit and Restart are submenus, so cutting it off takes a second click.
- Updates: Bridge checks GitHub and opens the release page. It never downloads or installs.
- "Start at login" writes `~/.config/autostart/moonbase-bridge.desktop`. It is off for a Bridge that runs as the `moonbase-bridge.service` user unit.
- Global hotkeys need the GlobalShortcuts portal (KDE Plasma, GNOME 48 or newer). The system assigns the keys and may ask in a dialog.

### Windows from WSL

WSL cannot see cameras, screens, or WASAPI devices, so device work is tested on Windows. You keep one clone in WSL, cross-compile with [cargo-xwin](https://github.com/rust-cross/cargo-xwin), and start the `.exe` from the WSL shell. WSL interop runs it as a normal Windows process. Until stage 11 no clang was needed. Since stage 11 `ring` (the TLS of the package download) compiles C, so `cargo xwin` needs `clang` and `llvm` on `PATH` (once: `sudo apt install clang lld llvm`). Checked with Ubuntu clang 18.1.3: `just build-win` passes and no separate `clang-cl` is needed. The first build downloads the MSVC CRT and Windows SDK into `~/.cache/cargo-xwin`, which means you accept the Microsoft license.

```bash
rustup target add x86_64-pc-windows-msvc
cargo install --locked cargo-xwin watchexec-cli
```

| Recipe | What it does |
| --- | --- |
| `just watch-win` | rebuilds and restarts Bridge on Windows on every change in `crates/` |
| `just run-win` | builds and starts Bridge on Windows once, with debug logs |
| `just stop-win` | kills **every** `moonbase-bridge.exe` on Windows (`taskkill`), also an installed one. `run-win` and `watch-win` do it first |
| `just test-win` | runs the tests as Windows binaries |
| `just logs-win` | follows the newest log file in `%LOCALAPPDATA%\Moonbase\Bridge\logs` |
| `just build-win-release` | Windows release binary |

The same recipes are VS Code tasks (`Terminal → Run Task → Bridge: …`). `Bridge: watch on Windows` is the default build task (`Ctrl+Shift+B`).

Bridge on Windows listens on `127.0.0.1`. A browser on Windows reaches it directly. The Studio dev server in WSL is reachable from Windows at `http://localhost:3000` through WSL2 localhost forwarding.

Windows locks a running `.exe`, so a build fails with "Access is denied" while an old instance runs. `run-win` and `watch-win` stop it first. Otherwise run `just stop-win`.

For a native debugger (breakpoints in Media Foundation code), clone the repository on the Windows drive, for example `C:\dev\moonbase-bridge`, and build there with rustup and the Visual Studio Build Tools. Do not build a clone in `/mnt/c` from WSL. It is very slow.

### Release package

The Windows x64 package (exe, `ffmpeg.exe`, notices, README) is built from WSL. How to make and publish a release is in [`docs/releasing.md`](./docs/releasing.md), and the reasons behind the package in [`docs/stage-10-release.md`](./docs/stage-10-release.md). Nothing is published by these recipes.

```bash
just package-win https://studio.example  # real package: Studio's origin is compiled in
just package-win                         # -dev package: works only with http://localhost:3000
just notices                             # write THIRD-PARTY-NOTICES.txt (needs cargo-about)
```

The installer (`setup.exe`, NSIS, per-user, no administrator rights) is built on Linux from the zip. It needs `sudo apt-get install -y nsis=3.09-4ubuntu1 7zip`. The notes are in [`docs/stage-11-installer.md`](./docs/stage-11-installer.md).

```bash
just installer-win https://studio.example        # setup.exe and .sha256 in target/package, from the newest zip there
just installer-check-win https://studio.example  # install, upgrade and remove the check variant on Windows (ports 9773, 9873)
```

The whole local flow, with the production origin:

```bash
just package-win https://app.moonbasestudio.pl && just installer-win https://app.moonbasestudio.pl && just smoke-win https://app.moonbasestudio.pl && just installer-check-win https://app.moonbasestudio.pl
```

`MOONBASE_BRIDGE_DEFAULT_ORIGINS` is the build-time variable the recipe sets. It replaces the dev origins inside the exe. `--origin` and `MOONBASE_BRIDGE_ORIGIN` still win at run time. Each origin must be exactly what a browser sends: no trailing slash, no path. The output is in `target/package/`, and `tools/check-package.mjs` checks it. A version tag (`v*`) starts [`release.yaml`](./.github/workflows/release.yaml), which should make a draft release from the repository variable `STUDIO_ORIGIN`. The variable is not set, so the workflow stops in Preflight and releases are built locally.

The Linux package is built on Linux, for the architecture of the computer:

```bash
just package-linux https://studio.example  # without an origin: a -dev package
just smoke-linux https://studio.example    # install, start, upgrade and remove in a temporary HOME
```

### Checks

```bash
just lint      # rustfmt, clippy (-D warnings), taplo, typos, notices, tool tests
just test      # nextest + doc tests
just deny      # licenses, advisories, bans, sources
just schema    # regenerate schema/*.json from bridge-contract
just project-fixtures  # regenerate project fixtures from moonbase-studio-web
just lint-fix  # apply automatic fixes
```

### Git hooks

[prek](https://github.com/j178/prek) runs the hooks from [`prek.toml`](./prek.toml). Install them once per clone:

```bash
prek install
```

| Stage | Hooks |
| --- | --- |
| pre-commit | whitespace and end-of-file fixes, TOML/YAML syntax, merge markers, typos, `cargo fmt`, `taplo fmt` |
| commit-msg | [committed](https://github.com/crate-ci/committed): Conventional Commits, same rules as `@commitlint/config-conventional` in the TypeScript repositories |
| pre-push | `cargo clippy -D warnings`, `cargo nextest` |

### CI

[`.github/workflows/ci.yaml`](./.github/workflows/ci.yaml) runs on pull requests and on `main`:

- lint on Linux and Windows
- Conventional Commits check on pull request commits
- `cargo deny`
- tests on Linux and Windows
- the rules for web pages on Linux with the real engine, kept in the cache
- third-party notices regenerated with cargo-about and compared

On `main` it also builds release packages on native runners for `linux-x64`, `linux-arm64`, `windows-x64`, and `windows-arm64`, and uploads them as workflow artifacts.

## Project setup

### Directory structure

```bash
crates
├── bridge-contract  # Studio ↔ Bridge contract, platform-neutral
├── bridge-project   # read-only ProjectFile model, fixtures from Studio
├── bridge-session   # session, RTMP and recording state machines
├── bridge-server    # HTTP and WebSocket on 127.0.0.1
├── bridge-platform  # cameras, screens, windows, web pages, audio devices, hotkeys
├── bridge-render    # wgpu compositor, Program Output, previews
├── bridge-audio     # program mix, effects, meters, headphone monitor
├── bridge-encoder   # ffmpeg child processes: stream, recording, decoding
├── bridge-director  # automatic director
├── bridge-modules   # download of the optional packages: face model, browser engine of Linux
├── bridge-faces     # face detection (ONNX Runtime)
├── bridge-tray      # tray icon and updates (Windows, Linux)
├── bridge-pages     # rules for web pages, messages and frames of the Linux browser helper
├── moonbase-bridge-browser  # the browser helper of Linux (CEF)
└── moonbase-bridge  # the executable: CLI, logging, wiring
schema               # JSON Schema generated from bridge-contract (`just schema`)
tools                # Node scripts: checks on Windows, packages, installer, notices
packaging            # icons, installer script, package files, release notes template
docs
├── README.md        # map of the project: start here
├── architecture.md  # crates, platform boundaries, data flow
├── contract.md      # handshake, commands, events, states
├── decisions.md     # architecture decision records
├── releasing.md     # how to make a release
├── plan.md          # progress and what is left (Polish)
└── stage-*.md       # how each stage was built and measured (mostly Polish)
```

The project document format is owned by Studio (`ProjectFile`, Studio writes `formatVersion` 5, in `moonbase-studio-web`). Bridge reads formats 4 and 5 (`SUPPORTED_FORMAT_VERSIONS` in `bridge-project`) and never writes it.

### Stack

| Area | Choice |
| --- | --- |
| Async runtime and local transport | Tokio, Axum (HTTP + WebSocket on 127.0.0.1), Serde |
| Rendering | wgpu (D3D12 on Windows, Vulkan on Linux), glyphon for text |
| Cameras | Media Foundation (`windows` crate). Linux: V4L2 (`v4l`) |
| Screen capture | Windows.Graphics.Capture (`windows` crate). Linux: xdg-desktop-portal ScreenCast and PipeWire (`ashpd`, `pipewire`) |
| Web pages | Microsoft Edge WebView2, captured by Windows.Graphics.Capture. Linux: Chromium Embedded Framework (`cef`) in a process of its own, downloaded only on request |
| Audio | WASAPI (`windows` crate), on Linux PipeWire (`pipewire`), and an in-house DSP chain (EQ, compressor, limiter, gate) |
| Face detection | ONNX Runtime and UltraFace, downloaded only on request |
| Encoding and RTMP | an `ffmpeg` child process fed with raw frames and PCM |

The reasons are in [`docs/decisions.md`](./docs/decisions.md).

### VS Code helpers

Recommended extensions are in [`.vscode/extensions.json`](./.vscode/extensions.json). rust-analyzer runs clippy on save.

## License

Moonbase Bridge is licensed under either of [MIT](./LICENSE-MIT) or [Apache-2.0](./LICENSE-APACHE), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.

The `ffmpeg.exe` shipped in the Windows package is a separate program under the GPLv3 (see `THIRD-PARTY-NOTICES.txt`).
