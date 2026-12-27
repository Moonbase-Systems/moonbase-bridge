# Map of the project

Start here when you do not know the code. This page says where things are and which document to trust. State: 25 December 2026, contract 1.21 on `dev`, release 0.3.0 (contract 1.17) published for Windows x64.

Order for a first read: this page, [architecture.md](./architecture.md), [contract.md](./contract.md), then the decision ([decisions.md](./decisions.md)) of the area you change. The stage documents hold the details, the measurements and the reasons.

## Crates

Paths are relative to `crates/`. Dependencies go one way: `bridge-contract` depends on none of the others, `bridge-project` only on it, and `moonbase-bridge` wires everything.

| Crate | What it does | Start reading at |
| --- | --- | --- |
| `bridge-contract` | Types of every command, event and error, and the contract version. `schema/` is generated from it | `src/version.rs`, `command.rs`, `event.rs`, `hello.rs` (feature names), `state.rs`. JSON examples: `tests/examples/` |
| `bridge-project` | Read-only model of Studio's `ProjectFile` (formats 4 and 5) and its validation | `src/project.rs`, `scene.rs`, `source.rs`, `audio.rs`, `studio.rs`, `validate.rs`. Fixtures written by Studio: `tests/fixtures/studio/` |
| `bridge-session` | Session, RTMP and recording state machines without I/O, and `SessionApp`, which runs their effects | `src/session.rs` (pure), `driver.rs`, `recording.rs`, `live_mix.rs` (`mixer.set`), `films.rs`, `overlay.rs` |
| `bridge-server` | HTTP and WebSocket on `127.0.0.1`, `Origin` and `Host` checks, events to every tab | `src/server.rs` (routes), `socket.rs`, `publisher.rs`, `preview.rs`, `assets.rs` |
| `bridge-platform` | Everything that touches a device: cameras, screens, windows, web pages, microphones, system audio, headphones, hotkeys | `src/manager.rs` (`SourceManager`), `live.rs`, `frame.rs`, `clock.rs`, `audio_manager.rs`, `browser.rs`; Windows code in `src/windows/`, Linux code in `src/linux/` |
| `bridge-render` | `wgpu` compositor and the Program loop, element effects, transitions, scene preview | `src/program.rs` (loop, `FrameBus`), `gpu.rs`, `layout.rs`, `effects.rs` (parameters, blur), `layers.rs` (effect passes), `backdrop.rs` (`backdrop-blur`), `lut.rs` (`.cube` files), `transition.rs`, `scene_preview.rs`, `recovery.rs` |
| `bridge-audio` | Program mix, effects, meters, headphone monitor, overlay sounds | `src/plan.rs`, `graph.rs`, `engine.rs`, `mixer.rs`, `sound.rs`, `drift.rs`, `pcm.rs`, `monitor.rs`, `overlay.rs`, `effects/` |
| `bridge-encoder` | `ffmpeg` as a child process: stream, recording, encoder probe, and decoding of films and audio files | `src/output.rs`, `process.rs` (frame writer), `args.rs`, `avsync.rs`, `recorder.rs`, `target.rs` (hides the key), `decode/` |
| `bridge-director` | Host of the director plugin: finds it, runs it, guards its cuts | `src/runner.rs` (thread), `handle.rs`, `registry.rs`, `manifest.rs`, `process.rs`, `child.rs`, `values.rs`, `board.rs`, `stage.rs`; tests `tests/host.rs` with `examples/fake_director.rs` |
| `bridge-modules` | Download, check and install of the optional packages: the face model, and the browser engine of Linux | `src/catalog.rs` (addresses and hashes), `engines.rs` (versions of the browser engine), `fetch.rs`, `install.rs`, `service.rs` |
| `bridge-faces` | Face detection with ONNX Runtime and UltraFace | `src/lib.rs`, `detector.rs` |
| `bridge-tray` | Tray icon, its menu and one-click updates (Windows) | `src/controller.rs`, `menu.rs`, `update.rs`, `install.rs`, `win/` |
| `bridge-pages` | What Bridge and the browser helper of Linux share: rules for addresses, messages, frames | `src/address.rs`, `wire.rs`, `frames.rs` |
| `moonbase-bridge-browser` | The helper that shows web pages on Linux (CEF) | `src/engine.rs`, `page.rs`, `rules.rs`, `check.rs`, `build.rs` (stub of the engine) |
| `moonbase-bridge` | The program: options, logs, start, wiring | `src/main.rs`, `cli.rs`, `previews.rs`, `levels.rs`, `stats.rs`, `benchmark.rs`, `desktop.rs` (tray), `director_frames.rs`, `director_sound.rs`, `hotkeys.rs` |

Outside `crates/`:

| Place | What is there |
| --- | --- |
| `schema/` | JSON Schema for Studio, written by `just schema`. Never edit it by hand |
| `tools/` | Node scripts without npm packages. `av-check.mjs` tests a real Bridge on Windows (picture, sound, recording, pages); `simulation-check.mjs` runs a director plugin on a simulated studio; `package-win`, `installer-win`, `smoke-win`, `installer-check-win` make and check a Windows release, `package-linux`, `check-package-linux`, `smoke-linux` a Linux one; `notices.mjs` writes the licence notices; `pins.mjs` holds pinned versions |
| `packaging/` | Icons, installer script (`windows/installer/installer.nsi`), Linux install script (`linux/install.sh`), files for the packages, notices, release notes template |
| `.github/workflows/` | `ci.yaml` (pull requests to `main` or `dev`, and `main`), `release.yaml` (tags `v*`, see [releasing.md](./releasing.md)) |
| `justfile` | Every command. `just` lists them |

## Main flows

1. **Command:** Studio → `bridge-server/src/socket.rs` → `App::handle` in `moonbase-bridge/src/main.rs` → `bridge-session/src/driver.rs` (`SessionApp`) → `session.rs` → `publisher.rs` → event to every tab.
2. **Picture:** capture session (`bridge-platform/src/manager.rs`) → `LiveSource` → `bridge-render/src/program.rs` → `FrameBus` → frame writer (`bridge-encoder/src/process.rs`) → `ffmpeg` → RTMP.
3. **Sound:** audio session (`bridge-platform/src/audio_manager.rs`, files: `bridge-encoder/src/decode/`) → `drift.rs` → `engine.rs` and `graph.rs` → `PcmBus` (`pcm.rs`) → the same frame writer, which picks the frame that goes with the sound (`bridge-encoder/src/avsync.rs`).
4. **Recording:** the same `FrameBus` and a second `PcmBus` → `bridge-encoder/src/recorder.rs` → its own `ffmpeg` → `.mkv`.
5. **Live fader:** `mixer.set` → `bridge-session/src/live_mix.rs` (values over the document) → `bridge-audio/src/control.rs` → the mixer. The document and its revision do not change.
6. **Previews:** `/program.mjpeg`, `/preview.mjpeg`, `/sources/{id}.mjpeg`, `.rgba` and `.jpg` → `bridge-server/src/preview.rs` → `moonbase-bridge/src/previews.rs`.
7. **Films and images:** Studio sends bytes with `PUT /assets/{sha256}` → `bridge-server/src/assets.rs` → decoder (`bridge-encoder/src/decode/`) or texture (`bridge-render/src/textures.rs`, which also reads the `.cube` tables of the `lut` effect).
8. **Director:** levels (`moonbase-bridge/src/levels.rs`) → `bridge-director/src/runner.rs` → the plugin's stdin; camera pictures over `/director/cameras` (`bridge-server/src/cameras.rs`, `director_frames.rs`); microphone sound over `/director/microphones` (`bridge-audio/src/sound.rs` and `decimate.rs`, `bridge-server/src/microphones.rs`, `director_sound.rs`); the plugin's `cut` → `runner.rs` → `SessionApp::set_program_scene`, the same path as `program.setScene`.
9. **Web page:** `bridge-platform/src/windows/browser.rs` (WebView2 on its own thread) → Windows graphics capture → `LiveSource`. Rules for the page: `browser_guard.rs`. On Linux: `bridge-platform/src/linux/browser.rs` → helper `moonbase-bridge-browser` (CEF) → shared memory → `LiveSource`, rules in `moonbase-bridge-browser/src/rules.rs`.
10. **Update:** `bridge-tray/src/controller.rs` → `releases/latest` on GitHub → download with SHA-256 → `setup.exe /S /LAUNCH=1 /WAITPID=…`.

## Where to look

| Question | Code | Document |
| --- | --- | --- |
| What does a command or event mean? | `bridge-contract/src/` | [contract.md](./contract.md) |
| Which contract version has a feature? | `bridge-contract/src/version.rs`, `hello.rs` | [contract.md](./contract.md), first section |
| Why was it built this way? | | [decisions.md](./decisions.md), then the stage document |
| What does an element effect look like? | `bridge-render/src/{effects,layers,backdrop,lut}.rs`, `*.wgsl` | [element-effects.md](./element-effects.md), binding for Studio and Bridge |
| Command line options | `moonbase-bridge/src/cli.rs` (`--help`) | [README](../README.md) |
| Cameras, screens, windows | `bridge-platform/src/windows/{camera,capture,window_capture}.rs` | [stage-8-devices.md](./stage-8-devices.md) |
| Frame rate of screen capture | `bridge-platform/src/capture_pace.rs` | [stage-8-devices.md](./stage-8-devices.md), last section |
| Layout must match the editor | `bridge-render/src/{layout,geometry,order}.rs` | [stage-7-render.md](./stage-7-render.md), ADR-011 |
| Sound and picture apart | `bridge-encoder/src/avsync.rs`, `bridge-audio/src/pcm.rs` | [stage-9-audio.md](./stage-9-audio.md), step K |
| Sound of a film, pause, restart | `bridge-platform/src/{film,visual_sound,video_key}.rs` | [stage-10-visual-audio.md](./stage-10-visual-audio.md) |
| A page on Program | `bridge-platform/src/windows/browser*.rs`, on Linux `src/linux/browser.rs` and `moonbase-bridge-browser/` | [stage-10-browser.md](./stage-10-browser.md), ADR-014, ADR-022 |
| Stream address, key, failure reasons | `bridge-encoder/src/{target,classify,output}.rs` | [stage-6-encoder.md](./stage-6-encoder.md) |
| Recording folder, disk space | `bridge-encoder/src/{recorder,recording_file,disk}.rs` | [stage-10-recording.md](./stage-10-recording.md), ADR-013 |
| Setup wizard measurement | `moonbase-bridge/src/benchmark.rs` | [stage-10-benchmark.md](./stage-10-benchmark.md) |
| Trying the whole path without hardware | `bridge-platform/src/simulated_studio.rs`, `bridge-encoder/src/simulated_camera.rs`, `tools/simulation-check.mjs` | [simulation.md](./simulation.md) |
| Why the director switched | The plugin decides; Bridge logs `the director switches Program` and copies the plugin's stderr to its log | [director-plugins.md](./director-plugins.md), ADR-025. An example plugin: [examples/director-plugin-python](./examples/director-plugin-python); one that reads the sound: [examples/director-plugin-audio-python](./examples/director-plugin-audio-python) |
| Global hotkeys | `bridge-platform/src/windows/hotkeys.rs`, `moonbase-bridge/src/hotkeys.rs` | [stage-11-director.md](./stage-11-director.md), ADR-018 |
| Tray and updates | `bridge-tray/`, `moonbase-bridge/src/desktop.rs` | [stage-11-tray.md](./stage-11-tray.md), ADR-017 |
| Installer | `packaging/windows/installer/`, `tools/installer-*.mjs` | [stage-11-installer.md](./stage-11-installer.md), ADR-015 |
| Linux package | `packaging/linux/`, `tools/*-linux*.mjs` | [releasing.md](./releasing.md), ADR-021 |
| What is left to do | | [plan.md](./plan.md), section 11 |

## Documents

**Current** (keep them true when the code changes):

| Document | Language | Content |
| --- | --- | --- |
| [architecture.md](./architecture.md) | English | Crates, threads, data flow, what survives which failure |
| [contract.md](./contract.md) | English | The whole conversation with Studio |
| [decisions.md](./decisions.md) | English | ADR-001 to ADR-025 |
| [releasing.md](./releasing.md) | English | How to make a release |
| [plan.md](./plan.md) | Polish | What is done and what is left |
| [rtmp-dev.md](./rtmp-dev.md) | Polish | Local RTMP server for tests |
| [preview-pipeline.md](./preview-pipeline.md) | Polish | How a source preview reaches the editor, with measurements |
| [director-plugins.md](./director-plugins.md) | English | The standard of a director plugin: folder, manifest, messages, camera pictures, microphone sound, guards |
| [simulation.md](./simulation.md) | English | `--simulate-studio`: a recorded studio as cameras and microphones, the pack format, `just simulation-check` |
| [stage-12-director-plugins.md](./stage-12-director-plugins.md) | Polish | Plan and state of the move to plugins |
| [stage-11-director.md](./stage-11-director.md) | Polish | Hotkeys and scene preview; its director and face package are replaced by stage 12 |
| [stage-11-director-trial.md](./stage-11-director-trial.md) | Polish | The trial of the built-in director with people and cameras. It was never done, and that director is gone |
| [stage-11-installer.md](./stage-11-installer.md), [stage-11-tray.md](./stage-11-tray.md) | Polish | Installer, tray, updates, release records |
| [stage-10-browser.md](./stage-10-browser.md) | English, results in Polish | Web pages: engine, rules, measurements |

**Historical records.** They tell how a stage was planned, built and measured. The decisions in them still hold unless a later document says otherwise, but "today" in them means the day they were written: [stage-4-5-project-session.md](./stage-4-5-project-session.md), [stage-6-encoder.md](./stage-6-encoder.md), [stage-7-render.md](./stage-7-render.md), [stage-8-devices.md](./stage-8-devices.md), [stage-9-audio.md](./stage-9-audio.md), [stage-10-transitions.md](./stage-10-transitions.md), [stage-10-recording.md](./stage-10-recording.md), [stage-10-visual-audio.md](./stage-10-visual-audio.md), [stage-10-benchmark.md](./stage-10-benchmark.md), [stage-10-release.md](./stage-10-release.md). All are Polish.

**Linux:** [linux-plan.md](./linux-plan.md) (Polish) says what was built and why. [linux-trial.md](./linux-trial.md) (Polish) lists the trials on a real desktop.

[moonbase-bridge.service](./moonbase-bridge.service) is an example systemd unit for Linux.

A new Polish document needs a line in `typos.toml`, or `just lint` fails.

## Build, test, release

The [README](../README.md) has the requirements and all recipes. In short:

| Goal | Command |
| --- | --- |
| Run on Linux | `just run` (WSL has no devices, portal or PipeWire) |
| Run on Windows from WSL | `just run-win`, logs: `just logs-win` |
| Checks before a push | `just lint`, `just test`, `just deny` |
| After a change in `bridge-contract` | `just schema`, then regenerate the types in Studio |
| Tests as Windows programs | `just test-win`, `just lint-win` |
| Test a real Bridge on Windows | `just rtmp-up`, then `just av-check-win` or one case: `just av-check-win browser` |
| Web pages on Linux, with the real engine | `just test-browser` (every rule), `just check-browser-linux` (a real Bridge) |
| A new browser engine for Linux | [stage-10-browser.md](./stage-10-browser.md#changing-the-engine): `just browser-engine add`, `just publish-browser-engines` |
| Two-hour runs | `just av-check-win record-long --minutes 120 --fps 30 --size 1920x1080` (also `video-sound-long`, `sync-long`; they run only by name) |
| Release | [releasing.md](./releasing.md) |

## Traps

- **`run-win`, `watch-win` and `stop-win` kill every `moonbase-bridge.exe`**, also the installed one that may be streaming.
- **A second Bridge needs its own port** and should not take the operator's things: `--port N --no-monitor --no-tray --no-hotkeys`. Used ports: 9473 the operator's Bridge, 9573 `av-check`, 9673 `smoke-win`, 9773 and 9873 `installer-check-win`.
- **Start the `.exe` from the Windows drive.** Windows keeps camera consent per program path and refuses cameras to a program started from `\\wsl.localhost`. `run-win` copies it to `%LOCALAPPDATA%\Moonbase\Bridge\dev`.
- **From Windows, MediaMTX in WSL is `rtmp://<WSL_IP>:1935/live`**, not `127.0.0.1`. `just rtmp-up` recreates the container and cuts the streams that go to it.
- **`just fetch-ffmpeg-win` fails in a fresh checkout**: the pinned FFmpeg build is gone from its server. Set `FFMPEG_WIN_URL` to an archived copy ([releasing.md](./releasing.md)).
- **FFmpeg differs**: 8.1.4 on Windows, often 6.1 in WSL. Some tests skip on the older one.
- **The Studio repository must be next to this one.** `just project-fixtures` runs in `../moonbase-studio-web` and writes fixtures here, and Studio's scripts read `../moonbase-bridge`. With git worktrees, keep the two worktrees side by side.
- **Two branches can pick the same contract number.** Look at `CONTRACT_VERSION` on `dev` before you choose one. Stage 11 had to move from 1.14–1.16 to 1.15–1.17 when it was merged.
- **Each worktree has its own `target/`**, many GB. Delete it when the branch is finished.
- **A test can fail only because the computer is busy**: `program_preview_sends_two_jpegs_and_releases_the_renderer` and some film tests of `bridge-encoder::decode`. In CI the WebView2 tests (`browser_guard_tests`) sometimes need one rerun. Run the test alone before you change it.
