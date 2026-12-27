# Architectural Decisions — Moonbase Bridge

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
| Rendering | `wgpu` (D3D12 / Vulkan), `glyphon` for text, `csscolorparser` for CSS colors, `bytes` for frame buffers |
| Images and animations | `image` (PNG, GIF, animated WebP, APNG) |
| Cameras | `windows` (Media Foundation `IMFSourceReader`) / `v4l` (V4L2, without libv4l) |
| Screen capture | `windows-capture` (Windows.Graphics.Capture) / `ashpd` (ScreenCast portal) + `pipewire` |
| Audio I/O | `windows` (WASAPI) / `pipewire` |
| Audio resampling and rings | `rubato` (asynchronous resampler, drift), `rtrb` (SPSC rings, graph swap) |
| Audio DSP | in-house, matching Web Audio: biquad, compressor (port of Chromium's kernel), limiter, noise gate |
| Runtime numbers | `sysinfo` for CPU and memory, FFmpeg progress for FPS and bitrate |

**Why:**

- Tokio, Axum, and Serde are the stack the thesis already names (chapter 3).
- The same crates are used by large Rust desktop media projects. Cap, for example, uses `windows`, `windows-capture`, `cpal`, and `wgpu`.
- `nokhwa` was rejected: it is lightly maintained, and Cap had to fork it.
- `fundsp` was rejected: the four required effects are small and easier to test as plain code.
- `cpal` was rejected for audio (stage 9): it opens devices by name, not by MMDevice endpoint id, its errors cannot tell busy from denied, and it has no process loopback or QPC timestamps.
- Crates are added when a Linear task needs them, not ahead of time.

---

## ADR-003: FFmpeg as a child process

**Decision:** Bridge starts `ffmpeg` as a child process through `tokio::process`. It writes raw video frames to stdin, and the program mix as f32le 48 kHz stereo PCM over one TCP connection on 127.0.0.1 that `ffmpeg` opens as its second input (`tcp://127.0.0.1:{port}`). FFmpeg encodes, muxes, and publishes over RTMP. Bridge reads `-progress` output for FPS, bitrate, and speed. FFmpeg also decodes video files and network sources and returns raw frames over a pipe.

- On Windows, `ffmpeg.exe` ships inside the release package.
- On Linux, `ffmpeg` comes from the system package manager.
- Hardware encoders are picked per system and fall back to `libx264`:
  - Windows: NVENC, QSV, or AMF;
  - Linux: NVENC or VAAPI.
- At start Bridge test-encodes three frames with each candidate and lists only the ones that work. A build lists `h264_nvenc` without an NVIDIA card, so the encoder list alone proves nothing. The probe runs before the port opens; it takes about 0.1 s on Linux and 4 s on Windows when `ffmpeg.exe` loads from a WSL path.
- Bridge finds `ffmpeg` through `--ffmpeg`, then next to its own executable, then `PATH`.
- `stream.start` reports `live` once `ffmpeg -progress` shows bytes written to the output. No data within 10 s is `connect_timeout`. `stop` writes `q` to stdin (test pattern) or closes stdin and the audio socket (Program Output) and kills the process after 5 s.
- The child is tied to Bridge: a Job Object with kill-on-close on Windows, `PR_SET_PDEATHSIG` on Linux. A crashed Bridge does not leave `ffmpeg` publishing on the operator's key. On Windows the child starts with `CREATE_NO_WINDOW`, because a release Bridge has no console.
- The Windows package ships a GPL build of FFmpeg (BtbN, pinned by SHA-256 in the `justfile`) as a separate program, with its `LICENSE.txt` and a link to the sources.

**Why:**

- STU-31 requires runtime numbers to come from the process and from FFmpeg progress.
- A crashing encoder ends a child process, not Bridge, so RTMP errors become a state instead of a crash.
- The build stays a plain `cargo build` on every target.
- PCM goes over TCP because it is the same code on Windows and Linux, `std::process` passes no extra handles on Windows, and the fake `ffmpeg` connects easily. A named pipe is the fallback if measurements in stage 9 show a problem.
- Linking libav through `ffmpeg-next` was rejected: it needs per-target FFmpeg development libraries in CI and in every developer setup.

---

## ADR-004: Bridge reads the project, Studio owns it

**Decision:** Bridge deserializes `ProjectFile` from Studio (today `formatVersion` 4 and 5) and never writes it. Layer order is the index in `scene.elements`. Bridge never keeps a second layer list. Runtime state never enters the document: device sessions, RTMP connection state, FFmpeg progress, and director state.

- Unknown fields are ignored. An unknown `type` of an element, source, effect, or transition is kept as an unknown entry and skipped when drawing.
- A known `type` with a bad field rejects the whole document. Studio validates with Zod first, so such a document is a Studio bug, and the fixtures generated by Studio should catch it before release.
- Bridge rejects only what makes the document ambiguous: duplicate ids. A project without scenes is valid, because Studio creates one. A reference to a missing source, asset, or channel is a warning, and the element is drawn as a missing source.
- A reference from `project.studio` to a missing source, channel or person is a warning too.
- `capabilities.projectFormatVersions` names the versions Bridge reads. Studio migrates older files before sending, so only the current version travels.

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
- `session.load` and `project.update` carry the project as opaque JSON in the schema. Bridge parses it with `bridge-project` (ADR-004). The schema does not describe the document, because Studio owns that type in Zod.
- An unknown `type` is answered with `error` / `unknown_command`. The socket stays open. Studio ignores unknown events and unknown fields.
- `minor` grows when a release adds an optional field, an event, or a command. `major` grows on a breaking change. `0.x` may break. The rules apply from `1.0`. Do not ship a Bridge package before `1.0`.
- After `hello` succeeds, Bridge sends a snapshot on its own: `session.state`, `rtmp.state`, `devices.changed`. A reconnect does not need a query beyond the handshake.
- A frame is at most 16 MiB. The transport enforces that limit.

**Why:** One schema keeps Studio and Bridge from drifting. Reading a raw envelope before the typed command lets Bridge reject an unknown command or a bad payload with the right `id`, instead of dropping the socket. `ack` without the new state keeps the operator UI on what Bridge actually did.

---

## ADR-007: Local transport

**Decision:** Bridge listens only on `127.0.0.1`. The port is `9473` unless `--port` or `MOONBASE_BRIDGE_PORT` sets another one. A port that is already taken ends the process. Bridge does not choose a different port on its own.

Many Studio tabs may hold a socket at once. Each socket runs its own handshake and receives its own snapshot. Events go to every socket that has finished `hello`. Commands share one session and run one at a time. Closing one tab does not stop the program or RTMP.

A browser may open the socket only when its `Origin` is on the allow list. The default list is `http://localhost:3000` and `http://127.0.0.1:3000`. Repeating `--origin`, or setting `MOONBASE_BRIDGE_ORIGIN` to a comma-separated list, replaces that list. There is no wildcard. A client that omits `Origin` is accepted, because a browser always sends it and a page cannot leave it out. There is no token.

Every HTTP request, `/ws` included, must also name a local host. `Host` (every value) and the request address, if the client sent one, must be `localhost` in any letter case, an IPv4 literal, or an IPv6 literal in brackets, with or without a port. The port is not compared, so `--port` and forwarded ports work. Any other name, such as `app.localhost` or a name that points at `127.0.0.1`, gets `403` and a log line, before CORS and before a body is read. A missing `Host` is accepted, like a missing `Origin`: a browser always sends it. This closes the case where a web page on a name that resolves to loopback reads Program or a camera preview without an `Origin`. Reaching Bridge by a computer name is not supported. Another process on the machine can still connect. The check stops another website from driving the stream.

`GET /health` and the WebSocket preflight send `Access-Control-Allow-Private-Network: true` for an allowed origin when the browser asks. Chrome requires that header before a public `https` page may call loopback. The operator still grants Local Network Access in the browser. That prompt is checked on the production Studio origin once the domain is known.

A frame larger than 16 MiB closes the socket with `1009`. A socket that falls more than 64 events behind is closed with `1008`. The next connection receives a fresh snapshot. Shutdown closes open sockets with `1001`.

From contract 1.4 the same listener serves `POST /assets/missing`, `PUT /assets/{sha256}` (ADR-010), and `GET /program.mjpeg` (ADR-011), with the same `Origin` list and preflight. An `<img>` does not send `Origin`, so another page can embed the Program picture. It cannot read the pixels, because Bridge sends no CORS header for it. That is accepted on the operator's machine. A one-time token in the URL from `bridge.hello` is the fix if it is not.

**Why:** The operator runs Studio and Bridge on the same machine. Loopback plus an origin list keeps a random tab from starting a stream, without a pairing code in this stage. Several tabs are normal: a reload overlaps the old socket, and a second window should see the same session. Rejecting the second client would make that reconnect race the close of the first.

---

## ADR-008: Stream key

**Decision:** The RTMP address and stream key live in the project document (`settings.output.destination`), as ADR-010 in `moonbase-studio-web` allows. Bridge never logs the key: addresses in logs and in `details` are masked (`rtmp://host/app/****`), `ffmpeg` output is masked line by line before it is logged or kept, and `StreamSettings` hides the key in `Debug`.

The key is on the `ffmpeg` command line, so another process of the same user can read it. That is accepted on the operator's machine.

**Why:** `ffmpeg` does not read the output address from stdin. A local RTMP relay that keeps the key out of the arguments is more work than the deadline allows, and the threat is a process that already runs as the operator.

---

## ADR-009: No stream pause in Studio

**Decision:** Studio has no Pause button for a stream. Pause stays for local recording. `stream.pause` stays in the contract and in Bridge, so contract 1.x does not break, but Studio does not send it. Resume stays: it retries after an RTMP error.

FR-03 (temporary hold of the broadcast) is met by switching Program to a scene prepared for a break, which keeps the publication up. That is a scene in the project, not a Bridge feature.

**Why:** `stream.pause` disconnects RTMP. Twitch ends the broadcast at once and YouTube soon after, so viewers see the stream end, not a break. A break slate on Program does what an operator means by pause.

---

## ADR-010: Project files: Studio owns them, Bridge keeps a copy

**Decision:** Studio keeps the bytes of imported files (`location.kind = storageKey`, in IndexedDB) and stays their owner. Bridge keeps a content-addressed copy on its own disk and fills it without the operator:

- Studio computes the SHA-256 of a file on import and stores it in `asset.metadata.sha256`. The document format does not change: the field is optional.
- Studio sends a file with `PUT /assets/{sha256}` on import while Bridge is connected, and after `session.load` and `project.update` for the digests that `POST /assets/missing` reports.
- Bridge checks the digest while it writes and stores the file in `{data_dir}/assets/{sha256}`. The same file in two projects is stored once. Files unused for 30 days are removed at start.
- A file Bridge does not have is `source.error` / `asset_missing`. The element is empty on Program until the file arrives, then `source.recovered` follows.

Bridge does not read paths from the document, does not open a file dialog, and does not keep a library of its own. A path on the Bridge machine may come later as a third `location` kind for very large files, chosen in Studio from a listing Bridge serves.

The `browser` source is a separate question. It needs an engine that renders a page off screen (CEF, WebView2, WebKitGTK), not files.

**Why:** Studio is an `https` page: a file picked in the browser has no path. Studio must keep showing images without Bridge (Standalone mode, ADR-010 in `moonbase-studio-web`), and a project package must stay portable between machines. A path stored in the document would break both. Copying over loopback costs seconds even for a large video. The digest makes the copy idempotent and catches a file replaced under the same asset.

---

## ADR-011: Program Output on the GPU

**Decision:** `bridge-render` draws the Program scene with `wgpu` into an off-screen `Rgba8Unorm` texture the size of `settings.outputProfile`, rounded to even numbers. There is no window and no surface.

- Backends: D3D12 on Windows, Vulkan on Linux. A hardware adapter first, then the software one (WARP, lavapipe), which is logged as a warning and reported as `capabilities.renderer.software`. Tests run on lavapipe in CI and in WSL; `just test-win` takes the same choice, so on a machine with a GPU they run on that GPU.
- Blending follows the Studio preview in Pixi: sRGB values without linearization, premultiplied alpha, `normal`, `add`, `multiply`, and `screen` as fixed-function blend states. A group multiplies the opacity of its members, without an isolated layer.
- Placement is a port of `composition-geometry.ts` and `composition-scene-sync.ts`: anchor as pivot, flip around the box center, crop as fractions, fit modes, and group members in `group.elementIds` order. A pure `layout()` function produces a draw list without the GPU. Studio exports the same layout for its fixtures (`*.layout.json`), and Bridge must match it within 0.01 px.
- The renderer runs on its own OS thread and reads frames back through a ring of three mapped buffers, two frames behind. Every frame is published in the order it was drawn (`FrameBus`): the preview takes the newest, and the bus remembers the last four for the frame writer. It sleeps when nobody consumes frames, and after 2 s of sleep it lets go of its sources, unless a stream (also a paused one) or a recording is on.
- The encoder reads raw frames from stdin (`-f rawvideo -pix_fmt rgba`). A writer task owns the stream clock: it writes one frame per tick, repeats a frame when the renderer is late, and skips a tick when `ffmpeg` does not take the frame in time. `ffmpeg` therefore gets a constant frame rate, and timestamps follow the frame count. Stop closes stdin. From stage 9 the writer also writes the program mix: per tick `s(n+1) − s(n)` samples, `s(n) = ⌊n·48000·den/num⌋`, audio before the frame. The sound of the first ticks, enough for one packet of `ffmpeg` (4096 samples, 85 ms), goes out as silence before the first frame, because `ffmpeg` 8 and 9 take no more pictures until that packet is there; so a stream and a recording begin with about 0.1 s of silence. The count per tick stays exact, so the sound does not move against the picture. A skipped tick skips its audio, and missing samples are filled with silence. The sound leads: the writer sends the frame that was drawn when the samples of the tick were captured, from a queue of the last 250 ms, so it may repeat or skip a frame when the latency of the mix changes. `--test-pattern` keeps `sine`.
- A lost device (driver reset) is rebuilt on the renderer thread: at once, then after 1, 2, 5 and 10 s, on hardware first. The bus keeps the last frame meanwhile. `wgpu` is pinned to an exact version, because the detection relies on how it reports the loss: a callback, and a panic in `poll`.
- `program.setScene` swaps the draw list on the next tick. The process, the pipe, and the clock do not change.
- Studio keeps its own editor preview in Pixi. Bridge serves the Program picture as MJPEG (`GET /program.mjpeg`, 1–15 fps, up to 1280 px wide), scaled on the GPU and encoded on the CPU, for a Program monitor next to the editor.

A scene can come in with a fade (stage 10). The renderer keeps the last Program frame on the GPU and draws `held * (1 - p) + new * p` over the live new scene, with `p` from the number of the frame on the Program clock. The outgoing picture stands still during the fade, which saves a second set of live sources. `program.setScene` did not change; the fade comes from the document, and everything else cuts.

**Why:**

- Pixi blends in sRGB. Linear blending would make semi-transparent layers and gradients brighter on air than in the editor.
- Numbers exported from the Studio code are a deterministic check that needs neither a GPU nor a browser. Pixel snapshots only guard the renderer against regressions.
- A frame clock in the writer keeps the stream at a constant rate whatever the GPU does. An unbounded queue of frames would only turn a slow encoder into growing delay; the one that lines the picture up with the sound holds 250 ms at most, whatever the encoder does.
- An editor that waits for Bridge for every drag would lag by a render, an encode, and a decode, and Studio must work without Bridge anyway. Professional mixers also pair an editing preview with a separate Program monitor. MJPEG into an `<img>` needs no decoder code and stays out of the WebSocket event queue. H.264 with WebCodecs can replace it behind the same panel if a full-rate monitor is needed.
- Rendering a video file, cameras, blur, and text outline and shadow came in stage 8, the fade in stage 10. Other transitions still cut.

## ADR-012: The stream is BT.709, limited range, and says so

**Decision:** Every `ffmpeg` job that turns Program RGBA into H.264 gets `-vf scale=out_color_matrix=bt709:out_range=tv` and `-colorspace bt709 -color_primaries bt709 -color_trc bt709`. For VA-API the scale is the first part of the same `-vf` (`scale=…,format=nv12,hwupload`); there is one `-vf`. The recorder files of stage 10 use the same arguments.

**Why:**

- Without them `ffmpeg` converts RGB to YUV with the BT.601 matrix and leaves the stream untagged. Players read untagged HD video as BT.709, so colors shift: Moonbase green (33, 255, 136) reached a viewer as (14, 225, 133), and pure red picked up 23 of green. With the arguments it arrives as (32, 254, 135).
- The e2e test `publishes_colors_in_bt709` decodes with an explicit BT.709 matrix and checks the tag, so it holds whichever way a player treats a tag.
- RTMP arguments are therefore not byte-identical to those before this change; they are stable from here on, and the golden tests pin them.

## ADR-013: Recording is a second ffmpeg, picked by Bridge, independent of the stream

**Decision:** Bridge records Program (picture and the mixed sound) to a Matroska file with its own `ffmpeg` process (`FfmpegRecorder` in `bridge-encoder`). The recorder has its own subscription to the frame bus, its own `PcmBus` (a second output of the mixer), its own frame writer and its own encode at constant quality. It shares no queue, clock or pipe with the stream. Recording is a third state machine next to the session and RTMP (`recording.state`: `idle`, `starting`, `recording`, `stopping`, `error`), and with only a recording the session stays `ready`.

- **Only Bridge picks the folder.** `--recording-dir` or `MOONBASE_BRIDGE_RECORDING_DIR`, default `Moonbase` in the user's Videos folder (the home folder when there is none). No command carries a path, so a page on an allowed origin, or a client without an `Origin` (ADR-007), cannot write video anywhere else, probe paths, or reach a network share. This follows ADR-010: no paths in the document, no file dialog. The folder is made when a recording starts.
- **File name** `{project}-{YYYYMMDD}-{HHMMSS}.mkv` in the user's local time. The project name is untrusted text and is cleaned. A name that exists gets `-2`, `-3`. `ffmpeg -n` is the last guard, and Bridge never overwrites.
- **Matroska with 1 s clusters,** because a hard kill is a normal way for Bridge to end (the child guard kills `ffmpeg` with Bridge, and the Windows release has no console). A plain MP4 would lose everything. A kill loses about the last second.
- **One recording at a time, one project.** While one is active, `session.load` and `project.update` with another `project.id` are `invalid_state`. A change of the output size or rate of the same project restarts the recording into a new file: the renderer changes size at once, and the writer would otherwise repeat a frame of the old size.
- **The recorder reports facts, not hopes.** `ffmpeg -n` exits with status 0 when the file exists. A recording counts as started only when this run's file holds data, and it ends cleanly only when `ffmpeg` finished with success and the file still holds data. Only an empty file that this run made is ever deleted.
- **Disk:** refused below 2 GiB at the start, `lowDisk` below 5 GiB, finished cleanly below 1 GiB (`disk_low`, the file is complete), `disk_full` when `ffmpeg` hits ENOSPC. Free space is read every second on a helper thread, one call at a time, so a hung drive blocks one thread and never a `recording.stop`.
- **Opening the folder carries nothing.** `recording.openFolder` (1.13) takes no path: Bridge opens its own folder, so a page or a local program cannot use it to open another one. It checks that the path is a folder before it launches (Explorer would run a file), never makes the folder, starts `explorer.exe` of the Windows directory (from the system call, not `PATH`) with no shell and the path in quotes, and does not wait for it. A request waits at most one second, a hung call keeps the command busy until it returns, and a repeat within two seconds of a launch opens nothing, for all clients together. The `Origin` check at the WebSocket upgrade (ADR-007) still applies, and a client without an `Origin` is a local program that could start Explorer itself.
- **Own encode, no `tee`.** Outputs cannot be added to a running `ffmpeg`, a blocked disk would block the stream, and one exit would end both. If the encoder does not open (for example the GPU has no free session), the recording fails with `encoder_failed`; it does not fall back to `libx264` during a live stream.

**Why:**

- Every independence requirement (a failed stream does not end the file, a slow disk does not skip stream frames, either can run alone) follows from the structure instead of from care in shared code.
- The price is a second raw RGBA pipe (about 250 MB/s at 1080p30), a second RGB to YUV conversion, and one more hardware encoder session. Frames are shared `Arc<Frame>`, so Bridge makes no extra copies. The mixer pushes the same block into both buses without a lock or an allocation.
- The stream's synchronisation state (`PictureQueue`, alignment, reserve) belongs to one frame writer, so a second writer with its own bus follows the sound on its own. `avsync.rs` is not changed.

## ADR-014: Browser sources run WebView2 inside the Bridge process, behind a command and event channel

**Decision:** A `browser` source shows its page with Microsoft Edge WebView2. The pages, the GPU and the network run in WebView2's own processes. Its client library (`webview2-com`, linked statically) runs inside Bridge, on one STA thread `browser` with its own message loop and a top-level window that is never shown. All access goes through `BrowserHost`: commands go in through an unbounded queue and events come out, and nobody waits for that thread (`open`, `consumers_changed` and `Drop` only post). Frames come from Windows graphics capture of the page's visual (`GraphicsCaptureItem::CreateFromVisual`), on the renderer's GPU. The feature `browser_source` (1.14) is advertised only with a renderer and an installed WebView2 runtime.

**Risk:** A fault in the client library, or in a callback of it, runs in Bridge's process and could end Bridge, and with it the stream. The channel keeps the code that touches WebView2 in one place, so it can move into a helper process later without a change in the contract. **The owner was to confirm this decision before public use.** Bridge has been published with it since 0.1.0; a separate confirmation is not recorded, so the choice between this and a helper process stays open.

- **SmartScreen stays on.** Only the owner turns it off.
- **Rules for the page** (new window, download, permission, screen capture, dialog, login, Bridge's own port, other programs) are listed in [stage-10-browser.md](./stage-10-browser.md#rules-for-the-page) and tested one by one. User data is `{local data}/Moonbase/Bridge/browser/{port}`, private, and emptied at start. Crash reports are not sent.
- **No runtime, no engine.** Bridge asks the loader for the installed runtime at start. Without one a browser source costs one `unsupported`.
- **No sound.** The page is always muted. `browser_audio` exists on Linux only (ADR-024).
- **Life cycle and failures.** A page that reloads (back on screen with `refreshOnActivate`, or `intervalMs`) blocks its frames, reloads, and lets them through when the new document has drawn two frames; a page that must not show its old picture is cleared directly in `consumers_changed(0)` and again on the browser thread after the copier's lock. A failed page waits 2 to 60 s per key before it opens again. A lost browser process fails every page of its environment and the next page makes one new environment (an event of an older one is ignored). A panic on the browser thread fails all pages and not Bridge. A watch thread pings the browser thread and, after 10 s of silence, fails all pages and ends the browser process. A page whose script never returns is failed by a script check. Limits: 8 shown pages, 33 177 600 pixels together, 8 idle pages.
- **Two known gaps in the page rules.** (1) A WebSocket opened by a page does reach Bridge's port: the request filter may not see it. It is refused there by the exact `Origin` list (an `Origin` of a web page is never one of Bridge's). (2) A redirect of the main page to Bridge's port can arrive as one `GET` before the page is failed; the `GET` requests of Bridge change nothing.

**Why:**

- A helper process costs a second program to ship and sign. The channel makes the later move cheap, and the risk is named instead of hidden.
- The runtime updates itself, so Bridge does not ship a browser.
- **CEF rejected for now** (Linux uses it since ADR-022, in a helper process). It needs a clang and ninja toolchain, adds about 175 MB to the package, has no H.264 and AAC in its stock builds, and somebody would have to follow Chromium about every two weeks. It stays the alternative when page sound or Linux need it: CEF hands over PCM, WebView2 has no such interface.

## ADR-015: The Windows installer is NSIS, built on Linux, per user, without administrator rights

**Decision:** The installer is one `setup.exe` made with NSIS 3.09 (`makensis`) on Linux, in WSL and on `ubuntu-24.04` in CI. The version of NSIS is pinned (package version and the hash of the stub) and the build stops when it differs. The installer runs as the user (`RequestExecutionLevel user`) and installs into `%LOCALAPPDATA%\Programs\Moonbase Bridge`. It writes only to `HKCU`, so it never asks for administrator rights. Pages and texts are in English and Polish, chosen by the language of Windows. The zip stays as a second way to get Bridge, and the files of the installer are checked byte for byte against that zip.

**Alternatives rejected:**

- **Inno Setup:** runs only on Windows, so the release job would need a Windows runner and a second toolchain, and WSL could not build it.
- **WiX / MSI:** needs Windows too, and an MSI wants administrator rights or a hard-to-keep per-user mode. The wish is a simple installer for one program, and MSI adds more than it gives.

**Consequences:**

- **Unsigned.** SmartScreen warns on a downloaded `setup.exe`, and Smart App Control may block it. The owner decided on 26 December 2026 that a paid certificate is out of scope.
- **Antivirus risk.** An unsigned installer that stops a running program can be flagged. The stop logic is limited to the Bridge of the same folder, and the check on Windows includes a Defender scan.
- **Two ways to install.** The zip is kept for people who want a portable copy, so both must be checked in every release.
- **Updates stop Bridge.** A new installer closes the Bridge of its folder, so a running stream is cut. It never touches a Bridge in another folder.
- **Build needs two packages** (`nsis=3.09-4ubuntu1`, `7zip`) in CI and on the developer's WSL.

## ADR-016: The director is a module of Bridge

**Decision:** The automatic director is a library crate, `bridge-director`, with no device or renderer dependency, run on its own thread by `moonbase-bridge`. Analyzers turn inputs (channel levels, small frames) into signals of one shape (`kind`, `subject`, `value`, `confidence`, `at`, `ttlMs`, `source`). Rules turn signals into a score per scene. The decision switches only after `minShotMs` and with a lead of at least `switchMargin`. It switches Program through the same path as `program.setScene`. A `program.setScene` from Studio sets the mode to `manual`; since 1.17, with `keepAuto`, it keeps `auto` (a scene outside the director pauses it).

- Bridge reads `project.studio`, `scene.settings.director` and `project.settings.director` (format 5). It never computes geometry: Studio writes the people a camera shows into `target.personIds`.
- A panic or an error in the director thread sets the mode to `manual` and reports it. Program Output, the mix and RTMP keep running.
- A face detector comes later as a downloadable package behind the feature `director_modules`. Stage 11, part H1 adds the mechanism (contract 1.16): the package is downloaded over HTTPS from addresses fixed in Bridge and every file is checked against a SHA-256 fixed in Bridge. Part H2 loads ONNX Runtime at run time from the package folder, so Bridge builds and runs without it.

**Why:** The earlier plan had a separate `moonbase-ai` process reading frames from Bridge. Bridge already has the frames, the levels, the clock and the Program switch, so a second process would add a transport and a failure mode and gain nothing for the first rules. Keeping the rules in a crate without devices lets them run on a virtual clock in tests, as the mixer does.

## ADR-017: A tray icon and a one-click self-update, in a new crate with raw Win32 and WinRT HTTP

**Decision:** On Windows, Bridge shows a notification icon (the tray) with a menu, and updates itself from GitHub Releases. The code is in the new crate `bridge-tray`. The icon and menu use `Shell_NotifyIconW` and a popup menu from the `windows` crate on one thread `tray` with its own message loop and a hidden top-level window (the pattern of the browser thread in ADR-014). HTTP uses WinRT `Windows.Web.Http.HttpClient`, so TLS, the certificate store and the system proxy are Windows'. No new third-party crate is added. `moonbase-bridge` wires it in `desktop.rs`. Linux builds only the platform-neutral modules and starts nothing.

**ADR-001 still holds.** Bridge has no operator window. The tray is a notification icon with a menu, not a window: nothing is shown until the user clicks it, and Bridge works the same without it (`--no-tray`).

**What it does:**

- The menu shows the version and the state, opens Studio and the logs folder, checks and installs updates, turns "Start with Windows" on and off (installed copies only), restarts and quits. While a stream or a recording runs, the menu starts with "Stop stream" and "Stop recording". They send `stream.stop` and `recording.stop` into the session through the same path Studio uses, with no confirmation. The tray thread never waits for Studio or for the browser engine, so the stop works while the page is reloading.
- A check runs 2 minutes after the start and then once a day (`--no-update-check` turns it off). A download starts only on a click. The installer is `moonbase-bridge-{version}-windows-{arch}-setup.exe` from the latest release, checked against the `.sha256` file of the same release (and the `digest` field of the asset when present). Every URL, also each redirect, must be https on `api.github.com`, `github.com` or GitHub's download hosts, with the path of this repository.
- An installed copy updates in place: Bridge starts `setup.exe /S /LAUNCH=1 /WAITPID={pid} /D=...` detached and exits; the installer waits for the process, installs and starts the new Bridge. When the install fails, `.onInstFailed` starts the old Bridge again. A zip or development copy only opens the release page.
- An update is never installed during a stream or a recording: the click is refused, and a stream that starts during the download keeps the file as downloaded.

**Alternatives rejected:**

- **`tray-icon` and `muda`:** six to ten more crates, a second `windows-sys`, global event receivers, no control over `TaskbarCreated` and no way to catch a panic in the window procedure (a panic there would end Bridge and cut a stream).
- **`reqwest`:** heavy, and the tree has no TLS stack.
- **`ureq` 3:** with `deny.toml` `all-features = true` it pulls `webpki-root-certs` (CDLA-Permissive-2.0) and `aws-lc`.
- **A separate updater program:** a second binary to ship, and the same trust problem.

**Consequences:**

- **Unsigned.** The installer Bridge downloads is not signed. The `.sha256` file comes from the same release, so it catches a damaged download and not a changed release. TLS protects the path. A stolen GitHub account could ship code to every user who clicks "Install update".
- **No Mark-of-the-Web.** A file that Bridge downloads has no zone mark, so SmartScreen does not check it. Authenticode with `WinVerifyTrust` and a pinned publisher, or an ed25519 signature with the public key inside Bridge, would close both gaps. A paid certificate is out of scope (owner, 26 December 2026), so Authenticode is not planned. The ed25519 signature needs no certificate and stays possible.
- **Privacy.** Once a day GitHub sees the IP address and the Bridge version (`User-Agent: Moonbase-Bridge/{version}`). No token, cookie or identifier is sent. `--no-update-check` turns it off, `--no-tray` turns off the tray and every check.
- **A panic stays in the tray.** Every window procedure runs inside `catch_unwind`; on a panic the icon is removed, the tray thread ends and Bridge keeps serving.
- **A second start** finds the running Bridge by its hidden window and exits after showing a balloon there. A fatal start error (for example a busy port) leaves an error icon with "Restart" and "Quit" instead of a silent exit.
- **Not checked by a person yet:** the visible icon, menus, message boxes and balloons, real HTTPS and proxies, and an update between two published versions (see [stage-11-tray.md](./stage-11-tray.md)).

## ADR-018: Global hotkeys are Bridge's, registered on a thread of their own

**Decision:** Bridge registers the scene hotkeys with `RegisterHotKey` on Windows and keeps the list in its own file. The thread `hotkeys` in `bridge-platform` registers without a window (`hwnd = NULL`), so `WM_HOTKEY` arrives in the thread's own queue. It only sends the index of the pressed key over a channel; the thread `hotkey-press` in `moonbase-bridge` counts the scene in the loaded project and switches Program the way `program.setScene { keepAuto: true }` does.

**Why:** The keys must work while Studio is closed, so the list cannot live in the browser. A binding names a number and not a scene, so a change of project needs nothing from Studio.

**Alternatives rejected:**

- **The tray thread:** `--no-tray` turns it off, a panic in its window procedure ends it, and `bridge-tray` depends on `bridge-platform`, not the other way.
- **A low-level keyboard hook:** it sees every key the user types, and security software treats it as a keylogger. `RegisterHotKey` receives only the registered chords and says when another program holds one.
- **Switching on the message thread:** it would wait for the locks of the session and the director.

## ADR-019: On Linux the portal picks the screen, and Bridge keeps its restore token

**Decision:** On Linux Studio does not list screens or windows. It sends `screen.pick` (contract 1.22), Bridge shows the dialog of the screen cast portal and answers with a stable id `portal:<32 hex digits>`, which the document stores in `screen.displayId`. Bridge maps the id to the restore token of the portal in `portal-tokens.json` (mode 0600) in its own folder. Frames come from a PipeWire stream through shared memory, without DMA-BUF.

**Why the token is not in the document:** a token works once, and every `Start` returns the next one. A token in the document would be stale after each time Bridge opens the source, also with no Studio connected; two sessions of one screen (with and without the cursor) would fight over it; and only Studio changes the document.

**Rules:**

- Without a token the source fails with `permission_denied` and the portal is not asked, so a retry cannot show a dialog again and again. A cancelled dialog or a stopped share deletes the token.
- Sources open on one thread, so opening never waits for the portal: each session asks on a thread of its own.
- The sessions with a token take turns. `xdg-desktop-portal` 1.21.1 (Ubuntu 26.04) can block itself for about half a minute when two sources get their picture at the same time.
- The portal knows the app of a connection only while it runs. When it starts again, Bridge makes a new connection, says its app id again and binds the shortcuts again, unless the user had refused them.
- The portal of Hyprland (1.5.0) restores a session with the cursor setting of its pick and ignores the one in the request, so the cursor switch of Studio would do nothing. For this portal Bridge keeps a second token for the picture without the cursor. The first time a screen is shown without it, the system's dialog appears once more. When that dialog is cancelled, the picture keeps the cursor and Bridge does not ask again until it is restarted.
- One pick at a time. The session of a pick waits 30 s for the source that uses it, so the first open needs no second `Start`.
- Screen features are advertised only when the portal answered, within 5 s, asked once. The question starts early in the start of Bridge, so the rest of the start runs beside it. Without a bus or without the service the answer is an error at once; only a portal that is still being activated after login takes long.

**Alternatives rejected:** DMA-BUF into Vulkan (much more code, and the copy through memory costs a few milliseconds at most); an X11 capture path (a second backend, and it does not work on Wayland).

**Consequences:** a document with a portal screen moved to another computer has to pick the screen again. A portal that needs more than 5 s after login is missed, and Bridge offers no screens until it is restarted. Not checked on a real desktop yet: the dialog itself, restoring without a dialog on GNOME and KDE, and the pictures their compositors send.

## ADR-021: The Linux package is a tar.gz with a shell script, per user

**Decision:** Bridge ships for Linux as `moonbase-bridge-{version}-linux-{x64,arm64}.tar.gz` with `install.sh` (POSIX sh). The script installs into `~/.local` without root: the program, a menu entry `pl.moonbasestudio.Bridge.desktop` with its icon, and its own copy under `$XDG_DATA_HOME/moonbase-bridge` for `--uninstall`. It downloads nothing. The same script upgrades, by renaming each new file over the old one, and removes. Builds are native, on Ubuntu 24.04, so the program needs glibc 2.39.

**Why:** one file works on Ubuntu, Fedora and Arch. Bridge uses the system's `ffmpeg` (ADR-003), PipeWire, the screen portal, cameras and the tray, which a sandbox would have to be opened for one by one.

**Rules:**

- By default no service is made: the switch in the tray menu starts Bridge at login. `--service` installs and enables the user unit `moonbase-bridge.service` and removes the entry of that switch, so there is never both. An upgrade never restarts a running Bridge, because that would cut a stream; it says to restart.
- The glibc version written into the script is read from the program when the package is made. The check of the package fails on a shared library that is not on its list, and on glibc newer than 2.39.
- `--uninstall` keeps data and logs; `--purge` removes Bridge's two folders. Neither removes a recording (`*.mkv`), also one inside those folders.
- A missing or weak `ffmpeg` is a warning. A wrong architecture, an old glibc or a missing PipeWire library stops the script.

**Alternatives rejected:** `.deb` and `.rpm` with an AUR recipe (three formats and repositories to keep, and installing needs root); AppImage (no menu entry or unit by itself, and FUSE is not everywhere); Flatpak (the sandbox against a system `ffmpeg`, devices and a systemd unit).

**Consequences:** no updates through the system's package manager; the tray only opens the release page. The files are not signed, and the `.sha256` file shows damage only. Not tried yet on Fedora, Arch, Debian, arm64 or a real desktop.

## ADR-022: On Linux web pages run in the Chromium Embedded Framework, in a process of its own, downloaded on demand

**Decision:** On Linux a `browser` source shows its page with the Chromium Embedded Framework (CEF), through the crate `cef`. The engine runs in the program `moonbase-bridge-browser`, which Bridge starts with the first page and ends when no page is left. The same program is the one of the engine's own processes. Pages are drawn off screen by the CPU. The frames come over through shared memory (`memfd`), commands and events through a Unix socket, and in Bridge a page is an ordinary session with frames in memory. This replaces "CEF rejected for now" of ADR-014 for Linux. Windows keeps WebView2 inside Bridge.

**The engine is not in the package.** It is the package `browser` of `bridge-modules` (contract 1.23), installed by the command that also installs the face model: one address of CEF's own server, with its size and SHA-256 fixed in the source, or in a list the project signed (ADR-023). 340 MB are downloaded. The library in the archive is 1.5 GB, nearly all of it names for a debugger, so Bridge keeps only the part that a program loads (285 MB, itself with a fixed SHA-256). The whole package takes 330 MB on disk. The build links against an empty `libcef.so` with the same names, so neither a build nor the CI downloads anything.

**Why:**

- **A process of its own.** CEF needs a separate program for its processes anyway, and so a fault in the engine ends pages and not the stream, which is the open risk of ADR-014 on Windows.
- **CEF and not WebKitGTK.** WebKitGTK is tied to GTK widgets, and no supported way to a picture off screen was found.
- **On demand.** Most productions have no web page, and the package of Bridge would grow by more than ten times.

**Rules:**

- **The sandbox stays on.** It is built from user namespaces. Where the system does not allow them (Ubuntu since 23.10, through AppArmor), pages are `unsupported` and the log says so. README.txt of the package shows the permission for this one program. Bridge has no option that turns the sandbox off.
- **The rules for a page** are those of Windows, set by the helper and tested one by one with the real engine ([stage-10-browser.md](./stage-10-browser.md#on-linux)). Both known gaps of ADR-014 are closed here: the engine makes no connection to Bridge's port under any name or number that means this computer, which also stops a WebSocket and a request from a worker, and a redirect of the main page is refused before it is sent. One way stays, as on Windows: a public name whose name server answers `127.0.0.1` leads the engine to the port. The request then carries that name as its host, and Bridge answers every foreign host with 403, on every path.
- **Nothing is kept.** Pages share one private profile in memory. With the default profile the engine wrote the addresses of pages, tokens included, into files of the data folder, even without a cache folder. The helper gets a short list of environment variables, no address of a session bus and no display, writes no core dump and sends no reports.
- **`just test-browser` runs with every engine before it is listed.** The crate `cef` may stay behind: CEF keeps the interface of older versions (ADR-023).

**Alternatives rejected:**

- **The engine in the package of Bridge or of the distribution:** 330 MB for everyone, or a version that somebody else picks. The interface of CEF changes with every version of Chromium.
- **Linking against the engine in the build:** every build and every CI run would need the 340 MB.
- **Frames on the graphics card (DMA-BUF):** the CPU path gives 60 frames a second at 1920x1080, and the card stays with the renderer.

**Consequences:**

- **Somebody has to follow Chromium.** A new version comes about every four weeks, with security fixes in between. Bridge gets a new engine without a new version of itself (ADR-023). Between a release of Chromium and the signed list pages run in an old browser. The sandbox, the private profile and the rules limit what a bad page can do, but only known overlays should be sources.
- **x86-64 only.** CEF has builds for arm64, but they are not tried, so on arm64 pages stay `unsupported` and its package has no helper.
- **No H.264, no AAC and no WebGL.** The stock builds of CEF have no such codecs. A page with WebGL needs the graphics card, or a software renderer that is not installed.
- **The sound of a page goes to the mix** and never to an audio device (ADR-024).
- **The engine never delays the start.** When the files of the package are there with their sizes, the first `bridge.hello` has `browser_source`. Bridge reads the 330 MB and tries the engine beside its start, and pages say `Starting` until that has an answer, one to a few seconds. An engine that does not run makes each page `unsupported` with the reason.
- **The first start of an engine is slow, so no page waits for it if Bridge can help it.** The font library inside CEF keeps a cache of its own format, and without one it reads every font of the system before the engine is ready: 11 s and once more than 20 s on Ubuntu 26.04. Bridge starts a new engine once before a page asks. A start may take 90 s, because fonts that are installed later make it slow again, and that time does not count as the time of a page.
- **`browser_source` may come late.** A Bridge that installs the engine while it runs shows pages at once and announces the feature to later connections.
- **An upgrade does not change the engine's program of a Bridge that runs.** Bridge holds the file of the helper open from its start and runs that file, and the engine starts its own processes from it. On a system where a permission names the program by its path (AppArmor on Ubuntu), a helper that starts after the upgrade has no permission: its pages fail, and the reason says to restart Bridge.
- **Bridges share the modules folder.** Each holds a shared lock on it, and only one that is alone cleans it.

## ADR-023: The browser engine of Linux updates by itself, from a list the project signs

**Decision:** Bridge knows the versions of the engine from a list: address, size and SHA-256 of the archive and of every file kept. One list is built in. A newer one is on the branch `browser-engines` of this repository, signed with Ed25519; the public key is in Bridge. Once the engine is installed, Bridge looks at that list a minute after its start and then once a day. It downloads the version it should use beside the one in use, starts it once on trial, and changes to it. In Studio the operator can choose one of the newest three versions instead, which turns the updates off (contract 1.24).

**Why:**

- **The engine opens pages from the internet,** and Chromium closes security faults every one to four weeks. Releases of Bridge are rarer.
- **A list of the project and not "the newest of CEF".** Every version on the list passed the page rules with the real engine. The checksum on CEF's server protects nothing when that server is the one that was changed.
- **A signature, although GitHub serves the list over HTTPS.** Whoever can push to the repository still cannot hand programs to every Bridge. The key is on the computer of the project's owner, not in GitHub.
- **Only the engine changes, not the helper.** CEF keeps the interface of older versions; the helper built for 158 passed all tests with 160. An entry can name the oldest and the newest Bridge it works with (`minBridge`, `maxBridge`).

**Rules:**

- **Never on air.** While Bridge streams or records, no update begins, a running download of one stops, and no engine is changed, also when the stream began while the new one was on trial. Only the download of a version chosen by hand goes on. Unpacking that began before the stream ends first, on one core.
- **The old engine stays until the new one is ready.** If the new one does not start, Bridge keeps the old one, says so (`did_not_start`), and does not try that version again until Bridge itself is updated or somebody chooses it. The files of the version before stay on the disk. A new engine that takes Bridge down during two trials counts as one that does not start.
- **The serial number of the list only grows.** Bridge refuses an older signed list.
- **An entry is withdrawn, never removed.** A Bridge that runs the version still needs its sums. It moves to another version, also when that one was chosen, and says so (`withdrawn`).
- **Open pages load again** when the engine changes, with their last picture until then.
- **A failed download does not repeat every hour.** After a broken connection the wait doubles up to a day. After a wrong checksum or a full disk Bridge waits a day, or for a new list.
- **`--no-update-check`** also turns these updates off. A version chosen in Studio still comes, and Bridge still leaves a version it knows to be withdrawn.
- **One Bridge takes care of a modules folder.** A second one on the same folder uses what is there and changes the engine only on command, and nothing it chose is remembered.

**Alternatives rejected:**

- **Another engine to choose from:** each needs its own rules for pages and its own tests, and no other one gives pictures off screen in a supported way (ADR-022).
- **The browser of the system:** every distribution has another version, and pictures from it were never measured.
- **The key in GitHub Actions:** no work by hand, but then a stolen token or a changed workflow is enough to reach every Bridge.

**Consequences:**

- **Somebody has to publish.** The workflow `browser-engine.yaml` finds and tests a new version every day and writes a comment in the pull request that brought it. A person merges the change, and the owner of the key runs one command that shows what is new before it signs. Without the owner nothing is published.
- **Whoever holds back the list holds back the updates,** and Bridge cannot tell. It only cannot be given a wrong or an older one.
- **A lost key needs a new version of Bridge** with another public key. Until then Bridges keep the engine they have, or take the one built into a new Bridge.
- **The disk holds two engines,** about 660 MB. Bridge removes the others at its next start.
- **Bridge asks `raw.githubusercontent.com` once a day,** with its version and nothing else about the user, and only where the engine is installed.

## ADR-024: The sound of a web page goes from the engine to the mix, on Linux

**Decision:** On Linux a `browser` source is an input of the Program mix (feature `browser_audio`, contract 1.25). CEF hands the sound of every page to the helper as stereo at 48 kHz in packets of 10 ms. The helper sends each packet with the time it plays through the socket that also carries commands and events. Bridge writes it into the ring of the page's audio session, the same way the sound of a film arrives, so channels, faders, effects and meters work as for a film.

**Rules:**

- **No page plays on an audio device.** Pages stay muted and the engine runs with `--disable-audio-output`. The switch `--mute-audio` is not used: with it CEF hands no sound over.
- **The helper always sends what a page plays.** Bridge drops it when no channel lists the page, and while the page's picture is blocked: hidden, loading or reloading.
- **A page with a channel never pauses its sound.** The engine stops handing over the sound of a page 2 s after its last tone, and loses up to 0.1 s of the next one: the beginning of nearly every notification. So Bridge tells the helper which pages the mix listens to. Such a page plays a constant level of -68 dB, which the engine takes for sound and nobody can hear, and the helper takes it out again. The script that plays it runs in a world of its own, so the page does not see it and cannot stop it. It ends when the channel goes. The owner chose this on 26 December 2026; the first version left pages alone.
- **The picture and the sound have the same key.** There is one page and not two. The mix holds the page whose sound it reads, as it does with a film, so the headphone output plays it also while nobody views Program. The copy of a scene that is only previewed is not in the mix.
- **The helper is not trusted.** A packet has at most 100 ms; a longer or a cut one ends the helper. Samples outside -1 to 1 are limited and a value that is no number becomes silence.

**Consequences:**

- **Cost.** The signal takes about 4 % of one core for each page with a channel. A page without one plays no signal.
- **Windows stays silent.** WebView2 has no such interface. Whether the capture of a program's sound can replace it is not known yet.
- **Still no H.264 and no AAC** in a page (ADR-022), so most MP4 files have neither picture nor sound there.

## ADR-025: The director is a plugin outside Bridge; Bridge is its host

**Decision:** Bridge has no scoring and no switching rules of its own. A director is a program in a folder of the operator's computer (a director plugin), described by a `manifest.json`. Bridge starts the plugin the loaded document names, as a child process, and talks to it in lines of JSON over stdin and stdout. Bridge sends the studio, the settings, the mode, the Program scene and the levels, and serves camera pictures over HTTP. The plugin decides which scene goes on Program and when, announces it (`next`) and cuts (`cut`). Bridge executes the cut and shows the plugin's scores, signals and reasons. One plugin runs at a time. The standard is [director-plugins.md](./director-plugins.md). This replaces the analyses, rules and decision of ADR-016; the thread, the modes and the race with the operator of ADR-016 stay.

Bridge keeps three guards and nothing else: the operator wins over a late cut, a cut goes only to a scene the operator made available, and a plugin that died or went silent turns the automatic off (`failed`, `manual`). Bridge checks no timing and no rate: how long a shot lasts is the plugin's business.

Bridge downloads no plugin. The operator puts a folder into the directors folder. The settings a plugin declares are stored in the document (format 6), and Studio draws their form from the manifest.

**Why:** The owner's decision of 26 December 2026. One built-in set of rules fits a podcast and nothing else: a race, a concert or a lecture need other signals and another rhythm, and the project cannot write them all. With a standard, others can. ADR-016 rejected a separate process because it gained nothing for the first rules; it now gains an open director, in any language, whose crash cannot touch the stream.

**Alternatives rejected:**

- **A library loaded into Bridge:** its fault ends the stream, and it fixes the language and the ABI.
- **WebAssembly:** safe, but runs no PyTorch, no ONNX Runtime with a GPU, no existing model code.
- **Bridge keeps `minShotMs` and `switchMargin` as a guard:** it would force one rhythm on every director. The owner chose to leave timing to the plugin.
- **Several plugins at once, or analyses of Bridge on top of a plugin:** their scores would fight. A plugin is the whole set of tools.
- **A socket with a token instead of stdin and stdout:** a second port and a secret to keep, for nothing: Bridge starts the process anyway, and the end of the pipe tells both sides the other is gone.
- **The plugin chosen per Bridge, not per document:** the settings are the document's, and a project made for a race should not open with the podcast director.

**Consequences:**

- A fresh Bridge has no automatic director until the operator installs a plugin. The podcast director is the first one and lives in its own repository.
- A plugin is someone's code running with the operator's rights, unsigned and not sandboxed. Bridge only checks the manifest.
- `bridge-faces`, the package `face` and the dependency on `ort` leave Bridge. `bridge-modules` stays for the browser engine.
- The contract gains `director_plugins` and the document format 6; Studio 1.25 keeps working with a Bridge that has it, without a director.
- Raw sound is not in API 1. A plugin sees levels and pictures. Amended on 27 December 2026 by the owner: sound is an optional input of API 1 (`inputs.audio`), read over HTTP like the pictures, after the fader and mute of the mixer channel, for plugins that listen to words ([director-plugins.md](./director-plugins.md), "Microphone sound").
