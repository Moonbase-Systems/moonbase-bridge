# Architectural Decisions — MoonBase Bridge

## ADR-001: Rust process without an operator window, on Windows and Linux

**Decision:** Bridge is a Rust executable for Windows 10/11 and Linux, each on x64 and arm64, with the same feature set on both systems. It has no operator window. Release builds on Windows use `windows_subsystem = "windows"`, so no console opens. On Linux it runs as a background process or a `systemd --user` service. Studio shows its state.

**Why:** The December 2026 scope moves device access, rendering, and RTMP out of the browser (ADR-010 in `moonbase-studio-web`). Linux support lets the team run the full Studio + Bridge loop on their development machines. It also satisfies NFR-10 (operating-system independence) in the thesis.

---

## ADR-002: Stack

**Decision:**

| Area | Crates |
| --- | --- |
| Async runtime | `tokio` |
| Local transport | `axum` (HTTP for requests, WebSocket for state events) on 127.0.0.1, `serde`, `serde_json` |
| Contract schema | `schemars`. The JSON Schema is generated into `schema/`, and CI fails when the committed file is stale |
| Logging | `tracing`, `tracing-subscriber`, `tracing-appender` (session log file) |
| Errors | `thiserror` in libraries, `anyhow` in the executable |
| CLI | `clap` |
| Rendering | `wgpu` (D3D12 / Vulkan), `glyphon` for text |
| Images and animations | `image` (PNG, GIF, animated WebP, APNG) |
| Cameras | `windows` (Media Foundation `IMFSourceReader`) / `v4l` (V4L2, without libv4l) |
| Screen capture | `windows-capture` (Windows.Graphics.Capture) / `ashpd` (ScreenCast portal) + `pipewire` |
| Audio I/O | `cpal` (WASAPI / ALSA and PipeWire) |
| Audio DSP | in-house: biquad EQ, compressor, limiter, noise gate |
| Runtime numbers | `sysinfo` for CPU and memory, FFmpeg progress for FPS and bitrate |

**Why:**

- Tokio, Axum, and Serde are the stack the thesis already names (chapter 3).
- The same crates are used by large Rust desktop media projects. Cap, for example, uses `windows`, `windows-capture`, `cpal`, and `wgpu`.
- `nokhwa` was rejected: it is lightly maintained, and Cap had to fork it.
- `fundsp` was rejected: the four required effects are small and easier to test as plain code.
- Crates are added when a Linear task needs them, not ahead of time.

---

## ADR-003: FFmpeg as a child process

**Decision:** Bridge starts `ffmpeg` as a child process through `tokio::process`. It writes raw video frames and PCM audio to stdin, and FFmpeg encodes, muxes, and publishes over RTMP. Bridge reads `-progress` output for FPS, bitrate, and speed. FFmpeg also decodes video files and network sources and returns raw frames over a pipe.

- On Windows, `ffmpeg.exe` ships inside the release package.
- On Linux, `ffmpeg` comes from the system package manager.
- Hardware encoders are picked per system and fall back to `libx264`:
  - Windows: NVENC, QSV, or AMF;
  - Linux: NVENC or VAAPI.

**Why:**

- STU-31 requires runtime numbers to come from the process and from FFmpeg progress.
- A crashing encoder ends a child process, not Bridge, so RTMP errors become a state instead of a crash.
- The build stays a plain `cargo build` on every target.
- Linking libav through `ffmpeg-next` was rejected: it needs per-target FFmpeg development libraries in CI and in every developer setup.

---

## ADR-004: Bridge reads the project, Studio owns it

**Decision:** Bridge deserializes `ProjectFile` v2 from Studio and never writes it. Layer order is the index in `scene.elements`. Bridge never keeps a second layer list. Runtime state never enters the document: device sessions, RTMP connection state, FFmpeg progress, and AI scores.

**Why:** ADR-008 and ADR-010 in `moonbase-studio-web`. Studio must keep working while Bridge is stopped. A second copy of the document would drift.

---

## ADR-005: Tooling

**Decision:**

| Concern | Tool |
| --- | --- |
| Formatting | `rustfmt` (style edition 2024, width 120), `taplo` for TOML |
| Lints | `clippy` with `pedantic` and selected restriction lints, `-D warnings` in CI |
| Spelling | `typos` |
| Tests | `cargo-nextest` (JUnit report in CI) and `cargo test --doc` |
| Dependencies | `cargo-deny`: licenses, advisories, bans, sources |
| Git hooks | `prek` with `prek.toml` |
| Commit messages | `committed`, Conventional Commits |
| Task runner | `just` |

**Why:**

- These match the TypeScript repositories:
  - ESLint and Prettier → clippy, rustfmt, and taplo;
  - husky → prek;
  - commitlint → committed;
  - pnpm scripts → just.
- They follow what large Rust repositories use: axum, uv, ruff, wgpu, rerun, and bevy.
- prek and committed are single Rust binaries. The repository does not need Node or Python.

---

## ADR-006: Studio ↔ Bridge contract

**Decision:** The wire format lives in `bridge-contract` and is generated to `schema/`. Studio does not hand-write the same types. A frame is a JSON object:

```json
{ "type": "stream.start", "id": "c-42", "payload": {} }
```

- `payload` is always present, including `{}`.
- Type names are dotted and prefixed by area: `session.load`, `stream.start`, `rtmp.state`.
- Fields are `camelCase`. Enum values are `snake_case` (`connected`, `audio_input`, `contract_mismatch`).
- Studio assigns `id` (a string such as `c-42`). Each command gets exactly one answer, `ack` or `error`, with the same `id`. An `error` without `id` means the bytes were not a frame.
- `ack` means accepted. The effect arrives as a later event. Studio shows the state Bridge reports.
- `session.load` and `project.update` carry the project as opaque JSON. The typed model is `bridge-project` (stage 4). Until then Bridge only checks that the value is an object with a numeric `formatVersion`.
- An unknown `type` is answered with `error` / `unknown_command`. The socket stays open. Studio ignores unknown events and unknown fields.
- `minor` grows when a release adds an optional field, an event, or a command. `major` grows on a breaking change. `0.x` may break. The rules apply from `1.0`. Do not ship a Bridge package before `1.0`.
- After `hello` succeeds, Bridge sends a snapshot on its own: `session.state`, `rtmp.state`, `devices.changed`. A reconnect does not need a query beyond the handshake.
- A frame is at most 16 MiB. The transport enforces that limit.

**Why:** One schema keeps Studio and Bridge from drifting. Reading a raw envelope before the typed command lets Bridge reject an unknown command or a bad payload with the right `id`, instead of dropping the socket. `ack` without the new state keeps the operator UI on what Bridge actually did.

---

## ADR-007: Local transport

**Decision:** Bridge listens only on `127.0.0.1`. The port is `9473` unless `--port` or `MOONBASE_BRIDGE_PORT` sets another one. A port that is already taken ends the process. Bridge does not choose a different port on its own.

Many Studio tabs may hold a socket at once. Each socket runs its own handshake and receives its own snapshot. Events go to every socket that has finished `hello`. Commands share one session and run one at a time. Closing one tab does not stop the program or RTMP.

A browser may open the socket only when its `Origin` is on the allow list. The default list is `http://localhost:3000` and `http://127.0.0.1:3000`. Repeating `--origin`, or setting `MOONBASE_BRIDGE_ORIGIN` to a comma-separated list, replaces that list. There is no wildcard. A client that omits `Origin` is accepted, because a browser always sends it and a page cannot leave it out. There is no token. Another process on the machine can still connect. The check stops another website from driving the stream.

`GET /health` and the WebSocket preflight send `Access-Control-Allow-Private-Network: true` for an allowed origin when the browser asks. Chrome requires that header before a public `https` page may call loopback. The operator still grants Local Network Access in the browser. That prompt is checked on the production Studio origin once the domain is known.

A frame larger than 16 MiB closes the socket with `1009`. A socket that falls more than 64 events behind is closed with `1008`. The next connection receives a fresh snapshot. Shutdown closes open sockets with `1001`.

**Why:** The operator runs Studio and Bridge on the same machine. Loopback plus an origin list keeps a random tab from starting a stream, without a pairing code in this stage. Several tabs are normal: a reload overlaps the old socket, and a second window should see the same session. Rejecting the second client would make that reconnect race the close of the first.
