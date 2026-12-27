# Architecture

Where things are in the code: [README.md](./README.md). This page says how the parts work together.

## Place in the system

```
moonbase-studio-web  ── edits ProjectFile, sends commands ───►  moonbase-bridge
        ▲                                                            │
        └──── session state, devices, runtime numbers, director ─────┘
```

- **Studio** owns the document, including the virtual studio (`project.studio`). Bridge receives the whole project when a session starts and incremental changes afterwards. Undo history never travels.
- **Bridge** owns devices, the Program Output, the program mix, the RTMP publication, and, from stage 11, the automatic director.
- **Director** runs on its own thread inside Bridge. It reads levels and small camera frames, turns them into signals, scores the scenes marked as available and switches Program the same way `program.setScene` does. It never writes the project. A failure turns automatic switching off and leaves Program and RTMP running. Rules and thresholds: [stage-11-director.md](./stage-11-director.md) (Polish).

The transport is local (127.0.0.1). The command set, the session states, and the JSON Schema live in `bridge-contract`. The conversation is described in [contract.md](./contract.md).

## Program Output

There is exactly one Program Output. It draws the active scene in `scene.elements` order (index 0 at the bottom), with visibility, transform, crop, opacity, and background. A group is drawn at the position of its lowest member in that order, and its members follow `group.elementIds`, as in the Studio preview (`buildSceneListRoots`). The group transform is the parent of each member's transform, and the opacities multiply. The same frame, together with the program mix, goes to the encoder. No second render path exists for the stream.

A change of scene cuts, or fades when the new scene has a fade in the document: the last frame stays on the GPU and the new scene is mixed over it ([stage-10-transitions.md](./stage-10-transitions.md), Polish).

Placement semantics (anchor, crop, flip, fit mode) follow the Studio preview in `moonbase-studio-web/layers/studio/app/infrastructure/pixi/`, so the editor preview and Program Output agree. Studio exports the layout of its fixtures, and `bridge-render` must match it (ADR-011).

Program state, RTMP state and recording state are separate:

- Pause disconnects the RTMP publication. The process and the project stay.
- Resume reconnects to the same address.
- Switching scenes changes the composition. It does not drop the publication.

## Crates

| Crate | Platform | Purpose |
| --- | --- | --- |
| `bridge-contract` | any | Frames, commands, events, error codes, and the contract version. `schema/` is generated from these types |
| `bridge-project` | any | Serde model of `ProjectFile`, read-only. Tested on fixtures Studio generates |
| `bridge-session` | any | Session, RTMP and recording machines as plain data: commands and output or recorder reports in, state and effects out. The `Recorder` port and `RecordingSettings` are here |
| `bridge-server` | any | Axum HTTP and WebSocket on `127.0.0.1`. No command logic |
| `bridge-platform` | per OS | Device list per operating system, polled every 2 s (`DeviceWatcher`). `SourceManager` shares one capture session per screen, window, camera, film and web page. Web pages run in WebView2 on a thread of their own (`browser.rs`, `windows/browser.rs`, ADR-014), with the rules for a page in `windows/browser_guard.rs`. On Linux they run in the helper program `moonbase-bridge-browser` (`linux/browser.rs`, ADR-022). The sound of a film goes from its decoder to the mixer through `visual_sound.rs`. Global hotkeys are in `hotkeys.rs` (ADR-018). Audio: `AudioManager` shares one capture session per `AudioKey`, a session writes an SPSC ring (`AudioLive`), and `FakeAudioSessions` plays a sine, silence, gaps, and drift for tests. Windows uses WASAPI (microphones, system audio, the headphone output) |
| `bridge-audio` | any | Program mix: the mix plan (channels, gains, routing, effect chains from the document and the Program scene), the mixer thread with ramps and Web Audio panning, drift compensation per source, and `PcmBus` for the encoder. Effects (biquad filters, noise gate, compressor and limiter, ported from Chrome's Web Audio and checked against numbers recorded from it) run in the channel and master chains. Meters (`meter.rs`: a 2048-sample RMS window and a peak per channel and for the master, read by `MixStats::take_levels`) report to `audio.levels`. The headphone monitor (`monitor.rs`: `audio-monitor` thread, output feed) plays the monitor sum on a WASAPI render output. Overlay sounds are the `VoiceBank` on the mixer thread, fed by the overlay desk (`overlay.rs`). Audio files play as capture sessions (`AudioFileSessions` in `bridge-encoder`) |
| `bridge-render` | any (GPU) | `wgpu` compositor that produces the Program Output: layout from the project, off-screen render, frame readback, `FrameBus`, MJPEG preview, transitions. `scene_preview` draws the next scene a second time for `/preview.mjpeg`, only when Program has time to spare. `bench` measures the renderer's speed on a fixed scene for the benchmark |
| `bridge-encoder` | any | `ffmpeg` child process behind the `Output` port: command line, `-progress` parser, failure reasons, encoder probe. `FfmpegRecorder` behind the `Recorder` port writes Program to a file, with the file name, the free-space check and the recorder's own error mapping. `bench` feeds an encoder generated frames for the benchmark (`Destination::Discard`, `-f null -`) |
| `bridge-director` | any (runs only with the program mix, so on Windows) | The automatic director (ADR-016): analyzers turn levels and small camera frames into signals (`speaker.rs`, `occlusion.rs`, `face.rs`), rules score the scenes (`rules.rs`), `decide.rs` picks one, and `runner.rs` runs it on the thread `director` and switches Program through `SessionApp`. `SceneKeys` (`stage.rs`) numbers the scenes for the hotkeys |
| `bridge-modules` | any | The optional packages, the face model and the browser engine of Linux: a catalog of fixed addresses, sizes and SHA-256, download, unpacking, and an atomic install into the data folder |
| `bridge-faces` | any | Face detection: ONNX Runtime loaded from the installed package, with the UltraFace model. `director_faces.rs` in `moonbase-bridge` runs it on its own thread |
| `bridge-tray` | Windows, Linux (neutral parts any) | The tray icon, its menu and the update flow (ADR-017). Platform-neutral and tested on Linux: the menu as data in two languages (`menu.rs`, `text.rs`, `text_pl.rs`), version compare, release JSON and checksums, redirect allow-list, download with SHA-256, schedule, install arguments, install kind, and the `Controller` (a tokio task: update state machine, commands, stop stream and recording through the `Control` port). Windows only (`win/`): the tray thread with `Shell_NotifyIconW` and a popup menu, WinRT `HttpClient` (`WinFetch`), registry, installer start and relaunch (`WinSystem`). Linux (`linux/`): a StatusNotifierItem (`ksni`), notifications, the XDG autostart entry, and an abstract socket that finds a running Bridge; it opens the release page and never installs. Ports `Fetch`, `System`, `Ui` and `Control` keep the logic testable with fakes |
| `bridge-pages` | any | What Bridge and the browser helper of Linux share: the rules for addresses, their messages and the ring of frames. Windows uses the rules too |
| `moonbase-bridge-browser` | Linux x86-64 | The helper that runs the Chromium Embedded Framework, and the program of its processes (ADR-022). It links against a stub, so a build needs no engine |
| `moonbase-bridge` | any | Executable: CLI, logging, signal handling, wiring, `runtime.stats` sampler. Picks the output: `ffmpeg`, or simulated with `--simulate-output`. `benchmark.rs` runs the wizard's measurement. `previews.rs` serves the pictures, `levels.rs` sends the meters, `director_frames.rs` gives the director its frames, `hotkeys.rs` turns a key into a scene. `desktop.rs` wires the tray (Windows only, `--no-tray` turns it off): it feeds the controller what is live (the `benchmark::busy` rule over the session and recording states) and how many Studio connections are open (polled once a second), sends the stop commands through the same path as Studio, and turns the controller's exit (quit, restart, update) into the server's shutdown. Where the port is busy it keeps the error tray until Quit |

## Platform boundary

Everything except device access is platform-neutral and tested on both Linux and Windows. Device code sits in `bridge-platform`:

```
bridge-platform
├── src/*.rs       # sessions, sharing, retries, clocks: tested on Linux with fakes
├── src/windows/   # cfg(windows): Media Foundation, Windows.Graphics.Capture, WASAPI, WebView2, RegisterHotKey
└── src/linux/     # cfg(target_os = "linux"): V4L2, desktop portals (screen, hotkeys), PipeWire (picture and sound)
```

On Linux each area says at start whether the system has what it needs (`capture_support()`), and only then its features are announced. PipeWire objects cannot leave their thread, so every session, output and the device list has its own connection and thread. Web pages run in a program of their own, whose engine Bridge downloads on demand (ADR-022, [stage-10-browser.md](./stage-10-browser.md#on-linux)).

- Platform dependencies go under `[target.'cfg(windows)'.dependencies]` or `[target.'cfg(target_os = "linux")'.dependencies]`.
- Each backend reports devices with a platform-specific `deviceId`: the Media Foundation symbolic link on Windows (on Linux `/dev/v4l/by-id/...`, for a screen `portal:` and a random id). Studio stores the id on a camera position.
- `unsafe` is allowed only in platform code, and every block needs a `// SAFETY:` comment.

`bridge-render` does not know the operating system. A live source reaches it as a `LiveSource`: a `watch` with the newest `VideoFrame` and no queue. A frame carries its capture time on the shared media clock, its color matrix and range, and its pixels either in memory (with the stride of each plane) or as a texture shared with the renderer on the same card. Bridge picks the GPU path when it can and falls back to memory on its own, and `runtime.stats.sources` says which path each source takes and why.

```
SourceManager (bridge-platform)
 ├── camera session (deviceId) ─── one per device; a camera cannot be opened twice
 ├── display session (displayId, cursor)
 ├── window session (windowId, cursor)
 ├── page session (address, size, settings) ── a WebView2 page, captured from its visual; on Linux a CEF page from the helper
 └── video session (file, trim, loop, rate) ── an ffmpeg decoder from bridge-encoder
        │  each session: consumers held as RAII subscriptions,
        │  closed 10 s after the last one leaves
        ▼
 LiveSource ──► ProgramRenderer (consumer while it draws the source's scene)
            └─► preview lease (small GPU resize, then GET /sources/{id}.rgba, .mjpeg or .jpg; never holds a capture slot)
```

## Session

`bridge-session` keeps the session and RTMP machines as plain data. A command or an output report goes in with the current time. The new state and a list of effects come out. `SessionApp` runs those effects for the server:

```
Studio ──command──► bridge-server ──► SessionApp ──► Session (pure)
                                          │  ▲            │ effects
                                          │  └─ reports ──┤
                                          ▼               ▼
                                       Output        Publisher (events to every tab)
                              (FfmpegOutput, or      watch<LoadedProject> (render, mix)
                               simulated)            watch<Program scene>  (render, mix)
                                    │                watch<SessionState> (stats sampler)
                                    ▼ telemetry (pid, -progress)
                              runtime.stats sampler ──► Publisher

watch<LoadedProject> + watch<Program scene>
        │
        ▼
ProgramRenderer ──► FrameBus (last 4 frames) ─┬──► frame writer in FfmpegOutput ──► ffmpeg stdin
(bridge-render, own thread)                   └──► GET /program.mjpeg
        └─ scene preview pass, 10 fps at most ─────► GET /preview.mjpeg
```

`ProgramRenderer` reads the loaded project and the Program scene, draws on its own thread, and publishes every frame in the order it was drawn. The bus remembers the last 4 for the frame writer, which needs each of them; the other consumers take the newest. The frame writer inside `FfmpegOutput` owns the stream clock (ADR-011).

Bridge runs in the background for days, so sources close when nobody needs them (`usage.rs`):

| Who is there | Screens, cameras, pages on Program | Microphones, system audio, sound of films |
| --- | --- | --- |
| A stream, also a paused one, or a recording | open | open |
| A Studio with a preview of Program | open | open |
| A Studio without a preview | closed | open, for the meters and the monitor |
| Nobody | closed | closed |

Each waits 2 s before it lets go, for a page that reloads, and a session then stays 10 s more for whoever comes back. The automatic director holds its cameras while a Studio is connected or something is on air. A source opens again when somebody needs it, so a recording that a global hotkey starts without a Studio may begin with a moment without a picture or sound of a device. On Linux a screen comes back without a question when the system remembered the choice (ADR-019).

## Recording

`recording.start` writes Program, with the program mix, to a Matroska file in Bridge's recording folder (ADR-013). It is a third machine in `bridge-session`: `idle`, `starting`, `recording`, `stopping`, `error`. It does not move the session (with only a recording it stays `ready`) and the stream does not move it. `SessionApp::set_recorder` plugs `FfmpegRecorder` in, like `set_overlay`; without a recorder Bridge answers `recording.*` with `not_supported` and sends no `recording.state`.

```
ProgramRenderer ──► FrameBus ─┬──► frame writer (stream)   ──► ffmpeg ──► RTMP
                              └──► frame writer (recorder) ──► ffmpeg ──► {recording dir}/*.mkv
mixer thread ──► PcmBus (stream)   ──► stream's frame writer
             └─► PcmBus (recorder) ──► recorder's frame writer
```

The recorder is one task with generations, like `FfmpegOutput`. Commands reach it over a channel and never block. Every file system call (folder, free space, name check, size of the file) runs on a helper thread under a time limit, so a drive that does not answer cannot stop a `recording.stop`. The recorder checks the free space every second, one call in flight at a time.

A change of the output size or rate while recording is a `Restart`: the recorder finishes the first file and opens a second. Another `project.id` is refused while a recording is active, because the recorder and the session must agree on one project. When a recording ends, `session.state` is sent again unchanged, so a tab that waited for it can retry.

## Benchmark

`benchmark.start` measures how fast the renderer and each working encoder are on this machine, for Studio's setup wizard (`docs/stage-10-benchmark.md`). It lives in `moonbase-bridge` (`benchmark.rs`), outside the session machines: the session does not know it exists. `Benchmark` runs one measurement at a time in a task of its own. What is measured sits behind the `Speeds` trait: the renderer on a blocking thread, and each encoder as an `ffmpeg -f null -` child fed from a ring of generated frames. It never gets in the way. `stream.start`, `stream.resume` and `recording.start` go through `Benchmark::handle`, which ends a running measurement and waits (at most 1 s) for its child to exit before the command is passed on. `benchmark.start` is refused while a stream or a recording holds an encoder. Without `benchmark.start` the extra cost is one mutex lock per stream or recording command. A watchdog ends the run after 60 s, or when no Studio tab has been connected for 1 s.

## Program mix

From stage 9 Bridge mixes the program sound itself, in the order of Studio's WebAudio graph: sources, trim, effects, fader, pan, mute, then the program and monitor sends. `bridge-audio` plans the mix from the loaded project and the Program scene (not the editor scene), and a mixer thread computes it in 10 ms blocks on the media clock.

```
audio sessions (bridge-platform: WASAPI input/loopback; bridge-encoder: file decoder)
  → ring + drift compensator → mixer thread (bridge-audio, 10 ms blocks on MediaClock) ← MixPlan(ProgramView)
     ├→ PcmBus → frame writer → ffmpeg tcp://127.0.0.1
     ├→ second PcmBus → the recorder's frame writer → its own ffmpeg
     ├→ monitor output (WASAPI render)
     └→ meters → audio.levels (lossy, 15 Hz)
```

A hand on a fader does not wait for the document. `mixer.set` (contract 1.21) puts live values over the ones in the document: `bridge-session/src/live_mix.rs` keeps them with what the document said at that moment, `audio-control` gives them to the running graph, and the mixer ramps to them. A live value ends when the document gives the same field another value, or at the next `session.load`.

The meters are read by a task in `moonbase-bridge` (`levels.rs`), not by the mixer: the mixer stores two atomics per strip and swaps a window at a graph change, and the task takes them 15 times a second and publishes `audio.levels` through `Publisher::publish_lossy`. Bridge advertises `audio_mix` on Windows when the audio sessions started and the program carries the mix (not `--test-pattern`, and only with a renderer or a simulated output).

The mixer runs three threads of its own, `audio-mix`, `audio-control` and `audio-monitor`, next to `audio-sessions` of the `AudioManager` and `audio-output` of the headphone output (`bridge-platform`). `audio-mix` is real time: it takes the blocks that are due from `MediaClock`, reads each source through its drift compensator, and pushes the program into `PcmBus`. It allocates nothing, takes no lock, and logs nothing. `audio-control` looks at the Program view every 50 ms, opens and releases sessions, builds the mix graph, and sends it to the mixer through an `rtrb` queue. The old graph comes back through a second queue and is freed there. The compensator holds each ring at a 30 ms reserve with a PI controller steering an asynchronous `rubato` resampler by at most 1000 ppm, and the same resampler converts 44.1 kHz to 48 kHz. The headphone monitor is the monitor sum of the same graph, tapped after channel mute and before the master, so master volume, mute and effects do not touch it. `audio-mix` cleans it of NaN, clamps it to ±1 and writes it into a ring of its own, stamped on the media clock; a full ring drops frames and never makes the mixer wait. The ring reaches the mixer through a second queue pair (`rtrb`, capacity 4, one producer: the monitor thread) so the control queue keeps its single producer; the writer that leaves comes back through the garbage queue. `audio-monitor` looks at the Program view every 50 ms, chooses the output (`settings.audio.monitorDeviceId`, or the default output, following it when it moves), opens it, hands the ring over only after the open succeeded, and retries a failed output every 2 s, at once when the chosen id appears in the device list. A chosen output that is missing stays silent: there is no fallback to the default output, which could be speakers next to an open microphone. With no Studio connected for 10 s the monitor closes; Program does not care. `audio-output` is the device thread: WASAPI shared mode, event driven, the mix format of the endpoint, a buffer of 20 ms. It calls the feed, which reads the ring through a drift compensator like the inputs' one, with a 20 ms reserve instead of 30 ms and blocks at the device rate. The feed never allocates, locks or logs. The delay from the mixer to the headphones is a 10 ms block, the 20 ms reserve and about 20 ms of device buffer: 45 to 60 ms. Bridge advertises `audio_monitor` with `audio_mix`, unless `--no-monitor`, and reports each change as `monitor.state`. System audio (`deviceId: "system"`, thread `audio-system`) is process loopback excluding Bridge's own process tree, so the monitor never returns to Program. Where Windows has no process loopback (before build 20348), or it fails, the capture falls back on the loopback of the default output, follows the default when it moves, and reports the endpoint in `LoopbackState`. The control then takes the monitor send off every channel with system audio, and `monitor.state` sets `echoRisk` when that output is the one the monitor plays on. Windows sends no packets while an output is silent, which is not a failure.

Overlay sounds play in a `VoiceBank` that belongs to `audio-mix`, not in the graph, so a swap of the graph or a change of scene never touches a voice. A voice is a decoded clip (48 kHz `f32`, shared with `Arc`) with a position, a gain ramp of 10 ms and a loop; at most 64 play at once, and the bank allocates nothing while it renders. Commands (start, stop, gain) reach the bank through an `rtrb` queue and a finished voice leaves through another, with its clip, so the mixer never frees memory. The bank renders one stereo block per mixer block, also when no document is loaded, so voices keep time. The graph runs that block through the overlay bus (effects, fader, mute, meter) and adds it to the program before the master effects and to the monitor sum, by the sends the plan took from `audioMixer.overlay`. The bus keeps processing silence, so the tails of its compressor and limiter run out, and its compressor reports under `audio.levels.reductions` like the others. A panic of the mixer ends every voice as aborted.

Audio file sources are capture sessions like the others. `AudioFileSessions` in `bridge-encoder` (`decode/audio.rs`) wraps the system factory: for `AudioKey::File { sha256 }` it runs `ffmpeg` on `{asset dir}/{sha256}`, converting to 48 kHz `f32le`, mono or stereo as the file is, looping with `-stream_loop -1`, and writes the samples into the sink paced on the media clock. One process serves every subscription of a key, and it is ended with the last. A missing file is `asset_missing` and an `ffmpeg` that cannot read it is `decode_failed`; both are retried by the `AudioManager`, which also opens a key again when its reader was taken and nobody holds it. The file is reported by the mixer like any source, with its `assetId` in `source.error`.

The control side of the voices is the overlay desk (`bridge-audio/src/overlay.rs`). `SessionApp` checks `overlay.voice.start` against the loaded document (an audio asset of it, finite numbers) and hands it to the desk through the `OverlayVoices` trait of `bridge-session`, which `bridge-audio` implements because it depends on that crate. The commands change one state under a mutex and return at once; the mixer never takes that mutex. Thread `overlay-voices` looks every 20 ms at the voices the mixer finished (it reports natural ends as `overlay.voice.ended` with `ended`), at the Program view (another project, or none, ends every voice as `stopped`; a new revision of the same project ends none) and at the clients (a loop ends as `stopped` when no Studio is connected, because after a reload nobody knows its id; a one-shot plays out). Thread `audio-clips` decodes one clip at a time through the `ClipLoader` trait, first the clips that a start waits for, then the sounds of the document that are not cached yet. The mixer takes the start of a cached clip in its next block and plays it 30 ms later or more, as late as the microphones are on the program, so the sound meets the picture of the same action; a start waits for its decode without holding up another. Clips are kept as 48 kHz `f32`, 256 MiB in all with the least recently used dropped first, and a clip that a voice plays is never dropped. A decode ahead of time never evicts and stops when the cache is full. A start that cannot play ends with `failed`: `asset_missing` (no digest in the document, or no file in the cache), `decode_failed` (ffmpeg could not read it, or it is longer than 128 MiB of samples) or `unsupported` (all 64 voices play). A failed load is not cached, so the next start tries again. `AudioClips` in `bridge-encoder` is the loader: `ffmpeg` with the arguments of the audio file sessions without the loop, ended after 30 s without new sound or when the desk is dropped.

The frame writer reads `PcmBus` on its own tick and never waits for the mixer: an empty bus is silence. For each frame it writes, it reads the audio of that frame (`⌊n·48000·den/num⌋` samples in total, counted by frames written), queues it, and writes the frame. The frame is not the newest one but the one that goes with that audio: the writer keeps the frames of the last few periods (each stamped with the time it was drawn), asks the bus when the next sample was captured, and sends the frame drawn half a period after that. Before the stream is live it also shifts the audio by less than a frame, so that a frame lands on that time; the audio is never changed after that. Without audio, or with a mixer that is not running, it sends the newest frame as before. A pump task owns the loopback socket: `ffmpeg` opens its PCM input (`-f f32le tcp://127.0.0.1:{port}`) only after it has read the first video frame, so the pump accepts that one connection later and writes the queue to it, and the writer never waits for the socket. When `ffmpeg` is slow, the writer skips ticks together with their audio.

`bridge-audio` depends on `bridge-contract`, `bridge-project`, `bridge-session`, and `bridge-platform`. It never depends on `bridge-encoder` or `bridge-render`: the encoder depends on it, and the file decoder plugs in through a trait. Studio decides when an overlay sound plays (by hand, since the alert system was removed), and Bridge plays the voices Studio starts.

Commands and output reports change the session under one mutex and publish their events before it is released. A new tab subscribes to events before it reads the snapshot, so an output report that lands during the handshake is not lost.

## Failure isolation

| Failure | Effect |
| --- | --- |
| Studio disconnects | The program keeps running and RTMP keeps publishing |
| One source disappears | A source error is reported. The rest of the program keeps drawing. The capture session reopens when the device returns |
| GPU device lost (driver reset) | The renderer and the display and window capture sessions are recreated; cameras keep running. The frame writer repeats the last frame meanwhile, so RTMP stays up |
| Source preview is slow | Preview frames are dropped. Program Output never waits for a preview |
| Microphone lost | The channel is silent, `source.error` is reported, and the session reopens. Picture and RTMP continue |
| Monitor output lost | Retried every 2 s. The program is not affected |
| `ffmpeg` of the stream exits | RTMP state becomes `error`. Bridge, the program and a recording stay up |
| Benchmark child hangs or fails | The step ends at its own limit (8 s) and that encoder gets an `error`. The run goes on. A stream or recording start never waits more than 1 s |
| `ffmpeg` of the recorder exits | Recording state becomes `error`; the file plays up to the last second. The stream stays live |
| Recording disk full or folder gone | The recorder finishes the file when it can and reports `recording.state` `error` (`disk_low`, `disk_full`, `folder_unavailable`). The stream is not touched |
| Bridge is killed | The child guard ends both `ffmpeg` processes. The Matroska file plays and loses about a second |
| Director panics | Automatic switching turns off (`failed`, mode `manual`). Manual switching, RTMP and the recording continue |
| Face model fails | Three errors in a row or a panic turn the face analysis off. The director goes on with sound and the lens check |
| Web page crashes or hangs | Its layer is empty, `source.error` is reported, and the page opens again after 2 to 60 s. The stream has no gap |
| Scene preview panics | The preview stops for 5 s, after three times until Bridge restarts. Program goes on |
| Tray panics | The icon disappears. Bridge keeps serving |
