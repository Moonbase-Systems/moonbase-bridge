# Studio ↔ Bridge contract

The types live in `bridge-contract`. `schema/` is generated from them (`just schema`) and is what Studio turns into TypeScript. This document is the conversation those types describe. The decisions are in [ADR-006](./decisions.md).

`CONTRACT_VERSION` is `1.27`. The rules below are binding from `1.0` on. `1.1` added `capabilities.projectFormatVersions` and `session.state.programSceneId`. `1.2` added the error codes `stream_not_configured` and `output_failed` and fills `capabilities.encoders`. A new error code is a minor change: Studio treats a code it does not know as a generic failure. `1.3` added `session.state.projectId` and `projectName`. `1.4` added `capabilities.renderer`, the features `program_preview` and `asset_upload`, `source.error.assetId`, the `runtime.stats` fields `renderFps`, `renderLateFrames`, and `encoderSkippedFrames`, and the HTTP endpoints `/assets` and `/program.mjpeg`. `1.5` added `Device.video` and `Device.formats`, the command `windows.list` with the event `windows.listed`, the `source.error` codes `device_busy`, `permission_denied`, and `window_ambiguous`, `capabilities.renderer.adapters`, the features `screen_capture`, `window_capture`, `camera_capture`, and `source_preview`, the `runtime.stats` fields `sources` and `previews`, and the HTTP endpoint `/sources/{sourceId}.mjpeg`. `1.6` added the features `audio_mix`, `audio_monitor`, `system_audio`, and `overlay_sounds`, the event `audio.levels`, the commands `overlay.voice.start`, `overlay.voice.stop`, `overlay.voice.gain` with the event `overlay.voice.ended`, and the `runtime.stats` field `audio`. `1.7` added the event `monitor.state`. `1.8` added the feature `scene_transitions`. `1.9` added the feature `recording`, the commands `recording.start` and `recording.stop`, the event `recording.state`, and the error code `recording_failed`. `1.10` added the feature `benchmark`, the commands `benchmark.start` and `benchmark.cancel`, and the event `benchmark.state`. `1.11` added the feature `visual_audio`. `1.12` added the feature `media_control`, the command `media.control`, the event `media.state`, and `audio.levels.channels[].live` and `positionMs`. `1.13` added the `runtime.stats` field `recording`, the feature `recording_open_folder`, and the command `recording.openFolder`. `1.14` added the feature `browser_source` and the `source.error` codes `page_failed` and `browser_crashed`. `1.15` added the feature `director`, the command `director.setMode`, and the event `director.state`, with the analyses `speaker` and `occlusion`. `1.16` added the feature `director_modules`, the command `director.modules.install`, and the event `director.modules.state`, with the analysis `face` (the signal `face_visible`, the rule `face`, the reason code `face_missing`). `1.17` added `program.setScene.keepAuto` and `director.state.paused`. `1.18` added `director.pause`. `1.19` added the feature `global_hotkeys`, the command `hotkeys.set`, and the event `hotkeys.state`. `1.20` added the feature `scene_preview`, the command `preview.setScene`, and the HTTP endpoint `/preview.mjpeg`. `1.21` added the features `mixer_control` and `source_still`, the command `mixer.set`, and the HTTP endpoint `/sources/{sourceId}.jpg`. `1.22` added the feature `screen_pick`, the command `screen.pick`, the event `screen.picked`, and the field `systemKeys` of a binding in `hotkeys.state`. `1.23` added the package `browser` to `director.modules.install` and `director.modules.state`, and lets `browser_source` come while Bridge runs. `1.24` added the field `versions` of a package in `director.modules.state` and the command `director.modules.choose`. `1.25` added the feature `browser_audio`. `1.26` added `capabilities.effects`, the effect types `luma-key`, `pixelate`, `vignette`, `feather`, `glow`, `lut`, `duotone`, and `backdrop-blur` of the project document, and the field `mode` of `chroma-key`. `1.27` moved the automatic director out of Bridge into a director plugin ([director-plugins.md](./director-plugins.md)): it added the feature `director_plugins`, the commands `director.plugins.rescan`, `director.plugins.restart`, `director.plugins.openFolder` and `director.cancelNext`, the event `director.plugins.state`, the keys `plugin` and `next` of `director.state`, document format 6, and the feature `simulated_studio`. It removed the package `face` and the rule names, signal kinds and reason codes Bridge used to define.

## Frame

Every message is one JSON object:

```json
{ "type": "stream.start", "id": "c-42", "payload": {} }
```

- `type` is a dotted name with an area prefix: `session.load`, `stream.start`, `rtmp.state`.
- `payload` is always present. A command with no parameters sends `{}`.
- Fields are `camelCase`. Enum values are `snake_case`.
- Studio assigns `id` (a string, for example `c-42`) on every command. Bridge copies it onto the one `ack` or `error` that answers that command.
- Events have no `id`.
- An `error` without `id` means the bytes were not a frame, so there is no command to answer.
- Unknown fields are ignored. A minor version may add an optional field, an event, or a command without breaking the other side.

Bridge reads the envelope (`type`, `id`, `payload`) before it parses the payload. A bad or missing payload, or an unknown command, becomes an `error` with the request id. The socket stays open.

`ack` means the command was accepted. It does not carry the new state. The effect arrives as a later event. Studio shows the state Bridge reports, not the effect of the click.

A frame is at most 16 MiB (`MAX_FRAME_BYTES`). Anything larger closes the socket with `1009`.

## Versioning

The two sides exchange `{ "major", "minor" }`.

| Change | Version |
| --- | --- |
| Add an optional field, an event, or a command | minor |
| Remove or rename a field, change a type, make an optional field required, change what a state means | major |

During `0.x` a change may break compatibility. From `1.0` the table above is binding.

Same major, any minor: the sides talk. Studio ignores events and fields it does not know. Bridge answers an unknown command with `unknown_command` and does not close the socket.

Different major: they do not talk. See below.

## Handshake

```mermaid
sequenceDiagram
    participant Studio
    participant Bridge
    Bridge->>Studio: bridge.hello
    alt major differs
        Studio->>Studio: tell the operator to update Bridge, then close
    else major matches
        Studio->>Bridge: hello
        alt Bridge rejects the contract
            Bridge->>Studio: error contract_mismatch
            Bridge->>Studio: close WebSocket 4001
        else
            Bridge->>Studio: ack
            Bridge->>Studio: session.state
            Bridge->>Studio: rtmp.state
            Bridge->>Studio: devices.changed
        end
    end
```

1. Bridge sends `bridge.hello` as soon as the socket opens. It has no `id`. The payload carries the contract version, the Bridge package version, `os`, `arch`, and `capabilities`.
2. Studio compares `major`. On a mismatch it does not send `hello`. It closes the socket and tells the operator to update Bridge, naming `bridgeVersion` and the contract major Bridge speaks. The operator-facing text is “Zaktualizuj Bridge do wersji …”.
3. Studio sends `hello` with its own contract version.
4. Bridge answers `ack`, or `error` with `contract_mismatch` and then closes the socket with code `4001` (`CLOSE_CONTRACT_MISMATCH`).
5. Bridge sends a snapshot, in order: `session.state`, `rtmp.state`, `devices.changed`.

Bridge does not accept any other command before `hello`. The answer is `error` with `handshake_required` and the command's `id`.

`os` and `arch` are the strings from `std::env::consts` (`windows`, `linux`, `x86_64`, `aarch64`). `capabilities.devicePlatform` is `media_foundation`, `v4l2`, or `none`. `encoders` lists the H.264 encoders that passed a test encode on this machine, most preferred first. It is empty when `ffmpeg` is missing. `features` lists flags added in a minor version: `program_preview` (`GET /program.mjpeg` works), `asset_upload` (`/assets` works), `screen_capture` (a `screen` source with `captureTarget: display` draws), `window_capture` (`windows.list` answers and a `screen` source with `captureTarget: window` draws), `camera_capture` (a `camera` source draws), `screen_pick` (`screen.pick` opens the system's own dialog for a screen or a window; only on Linux with a screen cast portal, where `screen_capture` and `window_capture` come from the same portal), `source_preview` (`GET /sources/{sourceId}.mjpeg` works), `audio_mix` (the program carries Bridge's mix and `audio.levels` is sent), `audio_monitor` (Bridge plays the monitor output), `system_audio` (an `audio` source with `deviceId: "system"` plays: everything the machine plays except Bridge itself, or, on a Windows without process loopback, everything the default output plays), `overlay_sounds` (the `overlay.voice.*` commands play overlay sounds), `scene_transitions` (a Program change to a scene whose default transition is a `fade` fades in), `recording` (`recording.start` writes Program and the mix to a file in a folder Bridge chooses, and `recording.state` is sent), and `recording_open_folder` (`recording.openFolder` opens that folder; only with `recording`, and only on a system where Bridge can open a folder, today Windows), and `director` (`director.setMode` works and `director.state` is sent; only with `audio_mix`), and `director_modules` (`director.modules.install` downloads a package and `director.modules.state` is sent; only where Bridge has a package to offer and a writable modules folder: since 1.27 that is Linux x64, because the `face` package of the built-in director is gone), and `global_hotkeys` (`hotkeys.set` works, `hotkeys.state` is sent, and a key pressed in any program switches Program; only on Windows, and not with `--no-hotkeys`), and `scene_preview` (`preview.setScene` works and `GET /preview.mjpeg` shows the chosen scene; with a renderer, and not with `--no-scene-preview`). Bridge advertises each flag only once the code behind it runs. Studio uses an endpoint only when its flag is present. `simulated_output` means Bridge runs with `--simulate-output`: `stream.start` goes through every RTMP state, but nothing is published. `simulated_studio` (1.27) means Bridge runs with `--simulate-studio`: `devices.changed` also lists cameras and microphones that play recorded files, with ids that start with `sim:` ([simulation.md](./simulation.md)); they are used like any other device, and Studio should show that they are simulated. On a machine without a sound system Bridge then has `audio_mix` and `director` all the same, and neither `audio_monitor` nor `system_audio`. `projectFormatVersions` lists the project `formatVersion` values Bridge reads, for example `[4, 5]`. A 1.0 Bridge omits it. `renderer` is `{ adapter, backend, software }` for the GPU adapter that draws the Program Output, or `null` when Bridge has none. `software: true` means WARP or lavapipe, which may not keep up with the frame rate. A 1.3 Bridge omits it. `renderer.adapters` lists every adapter Bridge sees as `{ name, backend, software, selected }`; the one drawing the Program Output has `selected: true`. The `--gpu` flag picks another. A 1.4 Bridge omits it, which reads as an empty list. `effects` lists the types of `element.effects[]` that Program Output draws ([element-effects.md](./element-effects.md)), and is empty without a renderer. A Bridge before 1.26 omits it and draws `blur` and `mask` (alpha, not inverted) only.

`GET /health` returns `contract`, `bridgeVersion`, `os`, and `arch` (the `HealthResponse` type). It does not open a session.

## Reconnect

A new socket runs the same handshake. Bridge sends the snapshot on its own. Studio does not send a query to learn the current state.

`session.state` may include `revision`, the project revision Bridge has loaded. It is absent when nothing is loaded. Studio compares that number with its document and sends `session.load` when they differ. See [Project revisions](#project-revisions).

Losing the socket does not stop the program or RTMP. The snapshot is how Studio catches up.

## Commands

Studio to Bridge. Each row is one `type`. The payload is the object inside `payload`.

| `type` | Payload | Notes |
| --- | --- | --- |
| `hello` | `{ contract, client: { name, version } }` | First command. Studio sends `name: "studio"`. |
| `session.load` | `{ revision, project }` | Whole project file (`ProjectFile`, `formatVersion` 4, 5 or 6). Answered after Bridge has parsed it. |
| `project.update` | `{ revision, baseRevision, project }` | Whole document after a committed edit. Undo does not travel. `baseRevision` must be the revision Bridge has loaded, or the answer is `revision_conflict` and Studio sends `session.load`. |
| `program.setScene` | `{ sceneId, keepAuto? }` | Switch Program. A cut, or a fade with `scene_transitions` (see Program scene). Does not drop RTMP or restart `ffmpeg`. An id that is not in the loaded project is `invalid_payload`. With `director`, an accepted command turns the director to `manual`, unless `keepAuto` is `true` and the director is in `auto`: then it stays in `auto` (see `director.state`). Added in 1.17: `keepAuto`. |
| `stream.start` | `{}` | Start the program and the publication. The sound of a stream, and of a recording, begins with about 0.1 s of silence. Stream settings come from the loaded document (`settings.output`, `settings.outputProfile`, `settings.audio`) and are frozen until `stream.stop`. A document without a usable RTMP address is `stream_not_configured`. A Bridge without an output answers `not_supported`. A Bridge without a renderer answers `not_supported` with `details.reason = "render_unavailable"`. |
| `stream.stop` | `{}` | Stop the program. The loaded project stays. |
| `stream.pause` | `{}` | Disconnect RTMP. The process and the project stay. Studio does not send it: a disconnected RTMP ends the broadcast for viewers. Kept for compatibility. |
| `stream.resume` | `{}` | Publish again after pause, or retry after an RTMP error, with the settings frozen at `stream.start`. |
| `devices.list` | `{ kinds? }` | `ack`, then a `devices.changed` event. Omitted `kinds` means every kind. |
| `windows.list` | `{}` | `ack`, then a `windows.listed` event. Studio sends it when the operator opens the window picker. Windows change too often for `devices.changed`. |
| `overlay.voice.start` | `{ instanceId, assetId, volumeDb, muted, loop, playbackRate, startTimeSec, endTimeSec? }` | Play an overlay sound on the overlay bus. An `assetId` that is not in the loaded document is `invalid_payload`. A file that is not in the Bridge cache is `ack`, then `overlay.voice.ended` with `failed` and `asset_missing`. A second start with the same `instanceId` ends the old voice with `stopped`. Without `overlay_sounds` the answer is `not_supported`. Bridge plays up to 64 voices; one more ends with `failed` and `unsupported`. `overlay.voice.stop` and `overlay.voice.gain` for an unknown `instanceId` are `ack` and change nothing. Added in 1.6. |
| `overlay.voice.stop` | `{ instanceId }` | Stop a voice. An unknown instance is `ack` and changes nothing. Added in 1.6. |
| `overlay.voice.gain` | `{ instanceId, volumeDb, muted }` | Change the gain of a voice. An unknown instance is `ack` and changes nothing. Added in 1.6. |
| `recording.start` | `{}` | Record Program and Bridge's mix to a Matroska file (H.264 and AAC) in Bridge's own folder. No command carries a path: the folder is `--recording-dir`, or `Videos/Moonbase`. Needs a loaded document and session `ready`, `running`, or `stopping`, and recording `idle` or `error`; anything else is `invalid_state`. A document whose output profile cannot be recorded is `recording_failed` with `details.reason = "profile_invalid"`. Without the `recording` feature the answer is `not_supported`. `ack` means accepted: a full disk or a missing folder arrive as `recording.state` `error`. The recording does not need a stream and does not change the session or RTMP. Added in 1.9. |
| `recording.stop` | `{}` | Finish the file. Valid in recording `starting` and `recording`. Added in 1.9. |
| `recording.openFolder` | `{}` | Open Bridge's recording folder in the file manager of the machine Bridge runs on (Explorer on Windows). The command carries nothing, and a field a client adds is ignored: Bridge opens the folder of `--recording-dir` and never one a client names. Bridge checks first that the folder exists and is a folder (it is never made by this command, so before the first recording it is a `recording_failed` with `details.reason` `folder_unavailable`), starts `explorer.exe` of the Windows directory without a shell, and does not wait for it. It waits at most one second for the check and the launch. A repeat within 2 seconds of a launch, from any tab, is `ack` and opens nothing. `not_supported` without the feature `recording_open_folder`. Valid in every session and recording state. Added in 1.13. |
| `benchmark.start` | `{}` | Measure the renderer and each working encoder with generated frames, for the configuration wizard. The command carries no numbers: Bridge decides the sizes, the bitrates and the time (see `benchmark.state`). `ack` means accepted; progress and the result arrive as `benchmark.state`. Refused with `invalid_state` and `details.reason` `stream_active` (session `running` or `stopping`), `recording_active` (recording `starting`, `recording` or `stopping`), or `benchmark_active` (one already runs). A recording in `idle` or `error` does not block it. Without the `benchmark` feature the answer is `not_supported`. Added in 1.10. |
| `benchmark.cancel` | `{}` | End a running benchmark. Bridge answers `ack` after the encoder process is gone (at most 1 s). `benchmark.state` `cancelled` with `reason` `user` is sent at that moment; it may reach Studio before or after the `ack`, so Studio waits for the state, not for the order. `ack` and no event when none runs. Added in 1.10. |
| `media.control` | `{ sourceId, action }` | `action` is `play`, `pause`, `stop`, or `restart`. Acts on the film of one `animation` source whose `mediaKind` is `video` and that has a file digest; any other source (`video`, a GIF, a source that is not in the document) is `invalid_payload`. `not_supported` without the feature, `invalid_state` while no document is loaded. `play`, `pause`, and `stop` are idempotent, each `restart` starts again. A source that is not in Program is `ack`: the hold is stored and applied when the film opens. `play` on an ended film starts it again. Studio does not resend after a reconnect. Added in 1.12. |
| `director.setMode` | `{ mode }` | `mode` is `auto` or `manual`. `auto` lets the director plugin put scenes on Program; `manual` leaves that to the operator. Valid in every session state. `auto` while the automatic is paused (`director.state.paused`) resumes it. `auto` without a running plugin is `invalid_state` with `details.reason = "no_plugin"` (1.27). After the director failed, `auto` is `internal` with `details.reason = "director_failed"`. `manual` is `ack`. `not_supported` without `director`. The new mode arrives as `director.state`. Added in 1.15. |
| `director.pause` | `{}` | Pauses the automatic in `auto`: Program stays, the plugin goes on scoring, every `cut` of it is refused, and `director.state.paused` is `true` with the reason `operator` and an unchanged `decision.at`. `ack` also when it is already paused. In `manual`: `invalid_state`. `director.setMode { mode: "auto" }` resumes it. Valid in every session state. Without `director`: `not_supported`. Added in 1.18. |
| `director.modules.install` | `{ id }` | Download and install the package `id`: on Linux x86-64 `browser` (1.23), the engine of web pages. Acknowledged at once; progress arrives as `director.modules.state`. Installing a package that is `downloading` or `ready` does nothing. An unknown `id` is `invalid_payload`. `not_supported` without `director_modules`. Added in 1.16. |
| `director.modules.choose` | `{ id, version }` | Use `version` of the package `id`, one of its `versions.offered`, or with `null` let Bridge update it by itself. Acknowledged at once; what follows arrives as `director.modules.state`. A package without `versions` and a version that is not offered are `invalid_payload`. `not_supported` without `director_modules`. Added in 1.24. |
| `director.plugins.rescan` | `{}` | Read the directors folder again. `director.plugins.state` follows. `not_supported` without `director_plugins`. Added in 1.27. |
| `director.plugins.restart` | `{}` | Start the plugin of the loaded document again and clear `director.state.failed`. `invalid_state` when the document names none or it is not installed. `not_supported` without `director_plugins`. Added in 1.27. |
| `director.plugins.openFolder` | `{}` | Open the directors folder in the file manager of the machine Bridge runs on, as `recording.openFolder`. `not_supported` without `director_plugins`, and when `director.plugins.state.canOpenFolder` is `false`; `internal` with `details.reason = "folder_unavailable"` when the folder cannot be opened. Added in 1.27. |
| `director.cancelNext` | `{ id }` | Cancel the announcement `id` (`director.state.next.id`): Bridge takes it off the board, tells the plugin, and refuses a cut that names it. `ack` also when it is already gone. `not_supported` without `director_plugins`. Added in 1.27. |
| `hotkeys.set` | `{ enabled, bindings }` | Replace the stored global hotkeys and turn them on or off (see `hotkeys.state`). `not_supported` without `global_hotkeys`. Added in 1.19. |
| `preview.setScene` | `{ sceneId }` | Choose the scene `GET /preview.mjpeg` shows; `null` is none. `ack` also for a scene the loaded document does not have (it may arrive a moment later): that draws nothing. Every connection has its own choice, kept until its next `preview.setScene` or until it closes (as if it had sent `null`). The stream shows the scene chosen last among the connections that have one, so `null` withdraws only the sender's choice. Bridge sends no event and does not tell it to other tabs. It changes neither Program nor the sound. `not_supported` without `scene_preview`. Added in 1.20. |
| `mixer.set` | `{ target, channelId?, trimDb?, faderDb?, volume?, pan?, muted? }` | Change what one strip of the mix plays, without a document revision: for a hand on a fader, 30 times a second and more. `target` is `channel` (with `channelId`), `master` or `overlay`. A channel takes `trimDb`, `faderDb`, `pan` and `muted`, the master `volume` and `muted`, the overlay bus `faderDb` and `muted`, with the ranges of the document. At least one value. Any other field, a missing `channelId` or a channel the document does not have is `invalid_payload`. An omitted field stays as it is. Bridge plays the value within about 20 ms, over a 10 ms ramp. The document does not change: Studio writes the last value there when the hand lets go. A live value holds until a `project.update` gives the same field of the same strip another value, or until a `session.load`; other edits do not touch it. So a move that ends where the document already is needs one more `mixer.set` with that value. Bridge sends no event for it, and other tabs do not hear of it; `audio.levels` follow the sound. `not_supported` without `mixer_control`, `invalid_state` while no document is loaded. Added in 1.21. |
| `screen.pick` | `{ target }` | Open the system's dialog that picks a screen (`target: "display"`) or a window (`"window"`). Studio sends it when the operator asks. `ack`, then one `screen.picked` when the operator has answered, which can take minutes. One dialog at a time: a second pick is answered with `busy`. Valid in every state. `not_supported` without `screen_pick`. Added in 1.22. |

## Answers

```json
{ "type": "ack", "id": "c-42", "payload": {} }
{ "type": "error", "id": "c-42", "payload": { "code": "invalid_state", "message": "stream.start requires state ready" } }
```

`message` is for logs. Studio builds the operator-facing text from `code`. `details` is an optional object for logs and is omitted when empty.

| `code` | When |
| --- | --- |
| `contract_mismatch` | `hello` reports a different major. Bridge then closes the socket with `4001`. |
| `handshake_required` | Any command before a successful `hello`. |
| `invalid_frame` | The bytes are not a frame. This `error` has no `id`. |
| `unknown_command` | `type` is not a command this Bridge knows. The socket stays open. |
| `invalid_payload` | `type` is known, but `payload` does not match it. |
| `invalid_state` | The command is not valid in the current session or RTMP state. |
| `revision_conflict` | `baseRevision` does not match the loaded project. |
| `invalid_project` | `project` is not a project file this Bridge reads. `details.path` points at the first bad field. An unsupported `formatVersion` sets `details.formatVersion` and `details.supported`. |
| `not_supported` | The command is known, but this Bridge does not implement it yet. |
| `internal` | Bridge failed for another reason. |
| `stream_not_configured` | `stream.start` found no RTMP destination, an empty address, an address that is not `rtmp://` or `rtmps://`, or a bitrate that is not positive. `details.field` names the setting, for example `settings.output.destination.url`. Added in 1.2. |
| `output_failed` | Only in `rtmp.state.error` and `OutputEvent`: the output process could not start, connect, or keep publishing. Added in 1.2. |
| `recording_failed` | In `recording.state.error`, and as the answer to `recording.start` for a profile that cannot be recorded. `details.reason` is a stable string, see `recording.state`. Added in 1.9. |

## Events

Bridge to Studio. No `id`.

| `type` | Payload |
| --- | --- |
| `bridge.hello` | `{ contract, bridgeVersion, os, arch, capabilities }` |
| `session.state` | `{ state, revision?, programSceneId?, projectId?, projectName?, error? }` |
| `rtmp.state` | `{ state, since, error? }` |
| `devices.changed` | `{ devices }` |
| `runtime.stats` | `{ at, fps, bitrateKbps, speed, droppedFrames, cpuPercent, memoryBytes, renderFps, renderLateFrames, encoderSkippedFrames, sources, previews, audio, recording }` |
| `source.error` | `{ sourceId, elementId?, assetId?, code, message }` |
| `source.recovered` | `{ sourceId }` |
| `windows.listed` | `{ windows }` |
| `screen.picked` | `{ commandId, outcome, displayId?, captureTarget?, width?, height?, code?, message? }` | The answer to one `screen.pick`, sent to every connection. `commandId` is the `id` of the command. `outcome` is `picked` (with `displayId` and `captureTarget`, and `width` and `height` when the system says them), `cancelled` (the dialog was closed), `busy` (another pick waits for its answer), or `failed` (with a `source.error` code and a `message`). Not in the snapshot. Sent with `screen_pick` only. Added in 1.22. |
| `audio.levels` | `{ channels, master, overlay, reductions }` |
| `overlay.voice.ended` | `{ instanceId, reason, code? }` |
| `monitor.state` | `{ state, deviceId?, code?, message?, echoRisk }` |
| `recording.state` | `{ state, since, folder?, file?, lowDisk, error? }` |
| `benchmark.state` | `{ state, progress?, reason?, result? }` |
| `media.state` | `{ films: [{ sourceId, state }] }` |
| `director.state` | `{ mode, failed, paused, decision, signals, scores, plugin, next }` |
| `director.plugins.state` | `{ dir, canOpenFolder, selected, plugins }` |
| `director.modules.state` | `{ modules }` |
| `hotkeys.state` | `{ enabled, bindings }` |

`since` and `at` are RFC 3339 strings.

`rtmp.state.error` with `output_failed` carries `details`:

| Field | Meaning |
| --- | --- |
| `reason` | Stable string: `ffmpeg_missing`, `spawn_failed`, `connect_timeout`, `host_not_found`, `connection_refused`, `auth_failed`, `encoder_failed`, `exited`. A newer Bridge may add more. |
| `exitCode` | `ffmpeg` exit code, when it exited. |
| `encoder` | Encoder of the failed run. |
| `url` | Address with the key masked (`rtmp://host/app/****`). |
| `stderr` | Last lines of `ffmpeg` output, key masked. For logs. |

`runtime.stats` is sent once a second while the session is `running` or `stopping`, and, since 1.13, also while a recording is `starting`, `recording`, or `stopping`. It is not part of the snapshot. `cpuPercent` and `memoryBytes` cover Bridge and every `ffmpeg` of it (the stream's and the recorder's) together, so they can be higher during a recording; `cpuPercent` is a share of the whole machine (0–100). While paused or after an RTMP error the `ffmpeg` fields are `null`. `renderFps` is the rate the Program Output drew in the last second, `renderLateFrames` counts render ticks the GPU missed since the renderer started, and `encoderSkippedFrames` counts frames `ffmpeg` did not take in time since `stream.start`. A 1.3 Bridge omits the three fields, which Studio reads as `null`. `fps`, `bitrateKbps`, `speed`, `droppedFrames`, and `encoderSkippedFrames` are the stream's only: while only a recording runs they are `null`. `audio` counts the stream's writer as before, so while only a recording runs its `filledMs` and `droppedMs` stay 0. `recording` (1.13) is `{ bytes, fps, speed, skippedFrames, filledMs, droppedMs, freeBytes }`, each a measurement, taken from the recorder's own `ffmpeg` and never mixed with the stream's. It is `null` while no recording is starting, running, or ending, and a Bridge older than 1.13 omits it. The counters start again with each file (after a `Restart` they are `null` until the new `ffmpeg` reports). `freeBytes` is the free space of the recording folder's disk, as read once a second.

`sources` lists the live sources Bridge captures now, one `{ sourceId, path, reason?, fps, ageMs }` each, and is empty when there are none. `path` is `gpu` when the frame stays on the GPU in a texture shared with the renderer, or `cpu` when it is copied through memory. `reason` says why it is `cpu`: `other_adapter` (the display is on another card than the renderer), `not_dx12`, `share_failed`, `gpu_path_disabled`, or `device_memory` (the device delivers through memory anyway, as USB cameras do). A newer Bridge may add reasons. `fps` is what the source delivered in the last second. `ageMs` is the age of its newest frame, so a growing value means the device stopped. `previews` is `{ open, encodeMs, droppedFrames, requestedFps, actualFps, sourceFps, frameDeliveryMs, previewWidth, previewStatus }` for the source previews, or `null` while none is open. The four rates and the width are `null` until there is something to measure. `previewStatus` is `streaming`, `starved`, or `behind`. A 1.5 Bridge omits the newer fields. Program Output never waits for a preview: a slow encoder drops preview frames, counted in `droppedFrames`. A 1.4 Bridge omits both fields, which Studio reads as an empty list and `null`.

`audio.levels` carries the meters of the program mix. Bridge sends it only with `audio_mix`, up to 15 times a second, only while a document is loaded, and never in the snapshot. It is lossy: Bridge skips it when the queue of a socket is half full, so a slow tab never loses `rtmp.state`. A reading is `{ peakDb, rmsDb }`. It is taken after mute on `(L+R)/2`. RMS covers the last 2048 samples. Peak is the maximum since the previous event. The floor is −60 dB. The test tone of `--audio-test-tone` is added after the master and is not metered. `overlay` reads the floor while no voice plays, and without `overlay_sounds` always, so a Studio that plays overlay sounds itself keeps its own overlay meter then. `channels` is `{ channelId, peakDb, rmsDb, live }` in mixer order, `master` and `overlay` are readings, and `reductions` is `{ effectId, db }` for each compressor, with `db` at most 0. `live` (added in 1.12, `false` when absent) says that the input of the channel delivered real packets in the last 200 ms: a paused, stopped, ended, hidden, missing, or failed film is not live, a film that plays a quiet passage is live, and so is one whose track holds samples that are zero. Studio hands the sound of a film over to Bridge only while `live` is true. A channel of one live film may also carry `positionMs` (added in 1.12): the position in the film of the sound that leaves the monitor now, so Studio can show its muted copy of the film in step with it. It is absent when Bridge does not know the position. Added in 1.6.

`overlay_sounds` also says that Bridge plays audio file sources of the document (an `audioMixer` source with an audio `assetId`), from the Bridge cache and decoded by `ffmpeg`. Without it Studio plays them itself. A file source whose file is missing or cannot be decoded reports `source.error` with `assetId`. A voice of a loop ends with `stopped` while no Studio is connected.

`visual_audio` says that a channel of `audioMixer` may list a `video` source, or an `animation` source whose `mediaKind` is `video`, and that Bridge plays its sound together with its picture: one decoder, so the sound loops, pauses and starts with the picture. The sound plays while a visible element of the Program scene shows the source, and a visible element also turns the channel on, like an `audioVisual` element. Two elements of one source are one input, and the first visible one decides. Without the feature Bridge ignores such sources and Studio plays the sound itself, if at all. Bridge advertises it only with `audio_mix`, a renderer, an open asset store and an `ffmpeg`. A video whose file cannot be decoded reports `source.error` for the picture as before; the sound adds no `source.error` and no `source.recovered`. `video.settings.volume`, `video.settings.muted` and `animation.volume` are not read: volume and mute are the channel's. Images and picture sequences (GIF, WebP, APNG) are still not audio sources.

`browser_audio` (1.25) says that a channel of `audioMixer` may list a `browser` source, and that Bridge plays what the page plays, in stereo, while a visible element of the Program scene shows it. A visible element also turns the channel on. Pages with the same address, size and reload settings are one page and one sound. Volume, mute and effects are the channel's; the field `audio` of the source is not read. The page never plays on an audio device of the computer: only the mix has its sound, so the operator hears it through the headphone output of Bridge. A page that plays nothing sends nothing, so its channel is not `live`. The first sound after more than about 5 s of silence loses up to 0.1 s of its beginning. A page that fails reports `source.error` for the picture as before; the sound adds none. Bridge advertises the feature only with `audio_mix`, and only on Linux with the engine of `browser_source`; it arrives late in the same way. Without the feature such a source is not an input and the page is silent.

`overlay.voice.ended` says why a voice stopped. `reason` is `ended` (the end was reached), `stopped` (`overlay.voice.stop`, a second start with the same `instanceId`, or the document was unloaded), or `failed`. A `failed` voice carries `code`, a `source.error` code such as `asset_missing` or `decode_failed`. Added in 1.6.

`monitor.state` says what the headphone monitor that Bridge plays is doing. Bridge sends it only with `audio_monitor`. `state` is `idle` (no document is loaded, or no Studio has been connected for 10 s), `starting`, `playing`, or `failed`. `deviceId` is the endpoint that plays, or the one that failed; it is absent while the default output is not known. A `failed` monitor carries `code`, a `source.error` code such as `device_lost`, `device_busy`, or `unsupported`, and a `message`. A missing output that Studio chose stays silent: Bridge never falls back to the default output, which could be speakers next to an open microphone. Program is not affected by any state. `echoRisk` is `true` when system audio is captured from the output the monitor plays on, so monitored sound returns to Program. That happens only when Bridge cannot use process loopback, which leaves its own sound out, and falls back on the loopback of the default output; it is always `false` without `system_audio`. Bridge sends the event on every change and repeats the newest one after each handshake, like `source.error`. Added in 1.7.

`recording.state` says what the recording is doing. Bridge sends it only with `recording`. `state` is `idle`, `starting` (the file opens, also after a change of the output profile), `recording`, `stopping`, or `error`. `since` is the time of the transition. `folder` is the folder Bridge writes to and `file` the name of the file, without the folder; both are absent until a recording has opened its file, and after `stopping` `file` still names the last file, so Studio can show what was recorded. `lowDisk` is `true` while little space is left on the disk (below 5 GiB): the recording goes on, and Bridge stops it cleanly, with a complete file, when less than 1 GiB is left, and refuses to start below 2 GiB. An `error` state carries `error` with the code `recording_failed` and `details.reason`: `disk_low` (too little space, at the start or while recording; the file is complete), `disk_full` (the disk filled before that; the file plays up to there), `folder_unavailable` (the folder cannot be created or written, or vanished), `file_exists` (a file of that name appeared first and nothing was overwritten), `write_failed` (the file could not be written, or stopped growing for 15 seconds while `ffmpeg` was alive, as with a drive that does not answer; Bridge then ends the recorder the way `recording.stop` does, so the error comes 15 to about 31 seconds after the stall), `not_finalized` (`ffmpeg` had to be killed or failed while finishing, so the file may lack its index but plays), `encoder_failed` (the encoder did not open; Bridge does not fall back to another one), `ffmpeg_missing`, `spawn_failed`, `start_timeout` (no data reached the file in time), `profile_invalid`, and `exited` (`ffmpeg` ended on its own). A newer Bridge may add reasons; Studio shows an unknown one as a general failure. `details` may carry `file`, `encoder`, `exitCode`, `freeBytes`, and `stderr` for logs.

The recording is a third machine, independent of the other two. A recording never changes `session.state` (with only a recording the session stays `ready`) or `rtmp.state`, and `stream.*` commands, a lost RTMP connection, and closing Studio never change the recording. While a recording is `starting`, `recording`, or `stopping`, a `session.load` or `project.update` with another `project.id` is `invalid_state`; the same project is accepted. A change of the output profile (size or frame rate) during a recording closes the file and opens a new one: the state goes through `starting`, and there is a short gap between the two files. When a recording ends (to `idle` or `error`) Bridge also sends the unchanged `session.state` again, so a tab that waited for the end of a recording on air retries at once. Bridge repeats the newest `recording.state` after each handshake, after the snapshot, like `monitor.state` (the repeat reaches every connected tab, and is the same state again); without the feature there is none.

`media.state` lists every film that does not play: `state` is `paused` or `stopped` (the operator said so with `media.control`), or `ended` (the film reached its end by itself and holds its last frame). A source that is not listed plays. It carries no position. Sources that point at one file with equal settings share one film in Bridge, so they pause and end together and `media.state` lists all of them. Bridge sends it only with `media_control`, on every change, after every `session.load`, and again after each handshake, after the snapshot, like `recording.state`; a second Studio gets it too. Studio applies it on arrival, never on `ack` (the `ack` comes first), and the canvas follows it, so a film that has ended is not shown playing again after a reload. A hold survives scene changes, the linger of a source that left Program, a decoder retry, and turning the sound on or off. It ends on `play` or `restart`, a new file, a removed source, or another project. `play` on an ended film starts it again, and so does `restart`, also when the session of the film is closed.

`media_control` says that `media.control` and `media.state` work. Bridge advertises it with a renderer, an open asset store, and `ffmpeg`. It does not need `audio_mix`.

`browser_source` (1.14) says that a `browser` source shows its page on Program. Bridge advertises it only with a renderer and a browser engine: the installed WebView2 runtime on Windows, the package `browser` of `director.modules.state` on Linux x86-64 (1.23; no engine on other processors yet). When that package becomes `ready` while Bridge runs, pages draw at once, their open `source.error` ends with `source.recovered`, and `bridge.hello` of every later connection has the feature; Bridge does not close the connections that are open. A Bridge on Linux that has the files of the package at its start has the feature from the first connection on, and tries the engine beside its start: pages wait for that, and when the engine does not run, each one is `unsupported` with the reason and the package is `failed`. Without the feature a browser source is reported once as `unsupported` and nothing is retried, and so is a page with a side over 4096 pixels. Notes for this first version:

- A page that stands still sends no new frame, so the last frame stays on air and `ageMs` of the source in `runtime.stats` grows. That is not a fault.
- A page with `refreshOnActivate` reloads when it comes back on Program, not on its first open, and shows no picture of the old document: the layer is empty until the new one is drawn. With `intervalMs` (at least 1 s) a shown page reloads by itself, not while nobody shows it, and keeps its old picture until the new document is drawn. With stage 11's director cutting often, such pages reload often.
- Up to 8 pages are shown at once and together at most 33 177 600 pixels (four 3840 by 2160 pages). A page beyond that is reported `unsupported` and tried again every 2 s. Pages that nobody shows count for nothing, and at most 8 of them stay open for their 10 s.
- A page that fails (`page_failed`, `browser_crashed`) leaves the air, is reported once, and opens again after 2 s, then 4, 8, 16, 32 and 60 s while it keeps failing; a page that ran for 60 s starts again at 2 s. Meanwhile its status is `Starting`. A page whose script never returns is failed as `browser_crashed` after 10 s without an answer, while it has consumers.
- The page has no sound. A later `browser_audio` feature is planned; Studio does not offer one now.
- Do not lock the computer or let the display sleep while Program is live with a browser layer. This is not tested yet, and the picture may stop.
- On Windows the page is shown inside Bridge's process with WebView2 (ADR-014), on Linux by the Chromium Embedded Framework in a process of its own (ADR-022). Pages may not open Bridge's own port.
- On Linux a page plays no H.264 and no AAC (the engine is built without them); VP8, VP9, AV1, Opus and Vorbis play. It has no WebGL.

`director.state` says what the director does. Bridge sends it only with `director`: at once on every change of `mode`, `decision`, `failed`, `paused`, `plugin` or `next`, and otherwise up to 5 times a second while a document is loaded. The periodic ones are lossy, like `audio.levels`. Bridge repeats the newest one after each handshake, after the snapshot, like `monitor.state`. Before anything happened that is `{ mode: "manual", failed: false, paused: false, decision: null, signals: [], scores: [], plugin: null, next: null }`.

Since 1.27 Bridge has no scoring and no switching rules of its own: the plugin the document names decides which scene goes on Program and when. [director-plugins.md](./director-plugins.md) is that standard. Bridge keeps three guards: the operator wins over a late cut, a cut goes only to an available scene, and a plugin that died or went silent turns the automatic off.

`mode` starts as `manual` when Bridge starts. It is not in the document and survives `session.load`. A `program.setScene` without `keepAuto` that Bridge accepts sets it to `manual` (FR-15), even for the scene already on Program; a rejected one does not. With `keepAuto: true` (1.17) in `auto` the mode stays `auto`: an available scene becomes Program and the plugin goes on (`decision.reason.code` is `operator`; how long the pick stays is the plugin's choice), and any other scene pauses the automatic (`paused: true`) until `director.setMode { auto }` resumes it, `director.setMode { manual }` turns it off, or a different project is loaded. In `manual` `keepAuto` changes nothing. `paused` is `true` only in `auto`. Since 1.18 `director.pause` pauses too. A cut of the plugin is not a `program.setScene` and does not change the mode.

`decision` is `{ sceneId, at, reason: { code, personId?, cameraId? } }`, or `null` without a Program scene and after a failure. `code` is the one of the last accepted `cut` of the plugin, or `operator` (manual mode, a pause, or an operator pick). The plugin's manifest names the text of its codes (`director.plugins.state.plugins[].reasons`); Studio shows an unknown one as written.

`scores` are those of the plugin's last `status`, for available scenes only, in document order, in both modes: `{ sceneId, score, contributions: [{ rule, value }] }`. `score` is 0..1. `rule` carries the plugin's `tool`. A scene is available when a visible element shows the source of a studio camera and `settings.director.enabled` of the scene is `true` (absent reads as `false`).

`signals` are those of the plugin's last `status`: `{ kind, subject: { type, id }, value, confidence, at, ttlMs, source }`, `type` `person` or `camera`, `value` and `confidence` 0..1, `source` the plugin id, `at` the time Bridge received the `status`, `ttlMs` 5000. Without a running plugin `scores` and `signals` are empty.

`plugin` (1.27) is the id of the running plugin, or `null`. `next` (1.27) is the scene the plugin announced, `{ id, sceneId, at, reason }`, or `null`; `at` is the announced time of the cut (RFC 3339), or `null`. Bridge does not cut by itself when `at` comes. `director.cancelNext { id }` cancels it.


A cut of the plugin is a `program.setScene` inside Bridge: same transition, `session.state` with the new `programSceneId`.

When the director fails — the plugin did not start, ended, went silent or broke the protocol, or Bridge's own director thread failed — automatic choice stops (`failed: true`, `mode` `manual`, `next` `null`) and nothing else changes: Program, RTMP and the recording go on. `director.plugins.restart`, or a document that names the plugin anew, starts it again and clears `failed`; another plugin id or another project counts as naming it anew. When the loaded document names no plugin, or one that cannot run, `mode` is `manual` without `failed`.

`director` says that `director.setMode` and `director.state` work. Bridge advertises it with `audio_mix`.

`director_plugins` (1.27) says that director plugins run. `director.plugins.state` is `{ dir, canOpenFolder, selected, plugins }`: `dir` is the directors folder, `canOpenFolder` says that `director.plugins.openFolder` works (it does not depend on recording), `selected` is `{ id, installed }` for the plugin the loaded document names (`null` without one), and `plugins` lists every sub-folder with its `state` (`available`, `starting`, `running`, `failed`, `invalid`, `unsupported`), its `error` and the checked parts of its manifest. `inputs` says what the plugin reads: `{ levels, frames, audio }`, where `frames` is `false` or `{ width }` and `audio` is `false` or `{ sampleRate }`. Bridge sends it on every change and repeats the newest one after each handshake.

`director.modules.state` lists the packages Bridge offers: `{ modules: [{ id, version, state, progress?, sizeBytes, error?, signals }] }`. `state` is `missing`, `downloading` (with `progress` 0..1), `ready`, or `failed` (with `error.code`: `network`, `checksum_mismatch`, `disk`, `archive`, `load_failed`, `internal`; a newer Bridge may add codes). `signals` is empty (it listed what a package of the built-in director sent). Bridge sends the event on every change, at most twice a second while downloading, and repeats the newest one after each handshake, after the snapshot, like `monitor.state`. `director.modules.install { id }` is acknowledged at once; the progress arrives as events. Installing a package that is `downloading` or `ready` does nothing. An unknown `id` is `invalid_payload`. Bridge downloads over HTTPS only, from addresses fixed in Bridge or in a list the project signed, checks the SHA-256 of every file against values from the same place, and keeps the package in its data folder. It checks the files again at every start. There is no command to remove a package. The list has one entry for each package, in no promised order: read an entry by its `id`, and ignore an `id` you do not know. `browser` (1.23, only on Linux x86-64) is the engine of `browser` sources: 340 MB to download and 330 MB on disk. Its `progress` counts the download; unpacking and checking follow at `1` for up to a minute. Packages install one after another, and a waiting one says `downloading` with `progress` 0. When the engine is there but does not run (a system library or the sandbox of the system is missing), it is `failed` with `load_failed`, and `message` says what to do.

A package with several versions has `versions` (1.24, only `browser`): `{ chosen, offered: [{ version, sizeBytes, installed }], next?, notice? }`. `version` of the package stays the one in use, or the one an install brings. `offered` holds what `director.modules.choose` takes, newest first: the newest three versions and the chosen one. `chosen` is `null` while Bridge updates the package by itself, which it does once the package is installed. `next` is the version Bridge moves to, `{ version, state, progress?, error? }`: `downloading`, `waiting` (it is here, and Bridge changes to it when nothing is streamed or recorded), or `failed` (Bridge tries again later: after an hour or more, and at once with a new list or a new choice). The package stays `ready` meanwhile and goes on with the old version. `notice` is `{ code, version }`: `withdrawn` (the project does not offer that version any more, and Bridge moves to another one) or `did_not_start` (that version did not start on this machine, and Bridge stays with the one before). A newer Bridge may add codes. The next `director.modules.choose` clears it. While Bridge streams or records it begins no update by itself; a version the operator chose is downloaded, but not used yet. When the engine changes, open pages load again.

`hotkeys.set { enabled, bindings }` replaces the stored global hotkeys and turns them on or off. A binding is `{ action, keys: { modifiers, code } }`: `action` is `scene.1`…`scene.9` or `orbit.1`…`orbit.9`, `modifiers` holds `ctrl`, `alt`, `shift`, or `win` (order does not matter, a repeated one counts once), and `code` is the physical key named as `KeyboardEvent.code` (`Digit0`…`Digit9`, `KeyA`…`KeyZ`, `F1`…`F24`, `Numpad0`…`Numpad9`). `bindings` has at most one entry per action and so at most 18 entries; an action that is absent has no hotkey. `invalid_payload` for an unknown action, an unknown `code`, a duplicated action, the same keys twice, or keys without `ctrl`, `alt` or `win` (`F13`…`F24` may stand alone); `details.reason` is `unknown_action`, `unknown_key`, `duplicate_action`, `duplicate_keys` or `needs_modifier`, and nothing changes. A modifier outside the four is `invalid_payload` without a reason. A hotkey another program holds is not an error: it arrives with `registered: false`. When Bridge cannot write its file the answer is `internal` with `details.reason = "hotkeys_not_saved"`: the new hotkeys work until Bridge stops, and `hotkeys.state` still arrives. `not_supported` without `global_hotkeys`.

`hotkeys.state { enabled, bindings: [{ action, keys, registered, systemKeys? }] }` is sent after `hello`, after the snapshot, and after every accepted `hotkeys.set`, to every connected Studio. Bridge keeps the list in its data folder, so the hotkeys work after a restart and without Studio. Before the first `hotkeys.set` the list is the default one (`Ctrl+Alt+Digit1…9` for `scene.1…9`, `Ctrl+Alt+Shift+Digit1…9` for `orbit.1…9`) and `enabled` is `false`. While `enabled` is `false` every `registered` is `false`. On Linux (the `GlobalShortcuts` portal of the desktop) the system decides the keys. `keys` are only the ones Bridge prefers. `registered` is `true` when the system assigned keys to the action, and `systemKeys` is its own text for them (at most 80 characters), for display only: show it instead of `keys`. `registered: false` there means the system assigned no keys, not that another program holds them. The system may ask the user in a dialog, so `hotkeys.state` can arrive at once with nothing registered and again when the user has answered. A new dialog can appear only when the list holds an action the system was not asked for; keys the system already knows are changed in the system settings. Without the portal Bridge does not advertise `global_hotkeys`. Windows never sends `systemKeys`. A pressed hotkey does what `program.setScene { keepAuto: true }` does for the scene behind the number in the loaded project: `scene.N` is the Nth scene the director evaluates, `orbit.N` the Nth other scene, both in document order. No project, or no such scene: nothing happens. Holding a key down switches once.

`benchmark.state` says what the benchmark is doing. Bridge sends it only with `benchmark`, on every change, and repeats the newest one after each handshake, after the snapshot, like `monitor.state`. The repeat goes to every connected Studio, so one that is connected already may get the same state twice. Until the first run the newest one is `{ "state": "idle" }`. After a finished run it is `completed` with its `result` until the next run starts, so a Studio that reconnects during or after a run sees where it is. `state` is `idle`, `running`, `completed`, `cancelled`, or `failed`.

A run measures in this order and reports each step before it starts, with `progress` `{ index, total, kind, encoder?, width, height }` (`index` from 1, `kind` `render` or `encode`):

1. The renderer at 1920×1080, then at 2560×1440, about 1 s each.
2. Each working encoder at 1920×1080, in the order of `capabilities.encoders`, about 4.5 s each.
3. Each encoder that reached at least 90 fps at 1920×1080 at 2560×1440. Every other encoder that worked at 1920×1080 at 1280×720. Bridge runs the 2560×1440 group first.

`total` is `2 + 2 × encoders` and is known at the first event. An encoder that failed at 1920×1080 has no second step: `index` jumps over it, so the last step has `index` equal to `total`. Bridge encodes with the arguments of a stream (same filter, options, keyframes), at 60 fps and a bitrate of 4500 kb/s at 720p, 6000 at 1080p and 12000 at 1440p, writes the frames as fast as `ffmpeg` takes them, and throws the output away. The speed is the frames between two progress reports of `ffmpeg` over a 3 s window that opens after 1 s and 30 frames of warm-up. The renderer is measured with a fixed synthetic scene on a second compositor on the adapter the renderer uses, with the frame read back. Both numbers are upper bounds: a real scene adds capture uploads, and a game running at the same time takes the GPU and the CPU.

The run ends in one of these ways:

| `state` | `reason` | When |
| --- | --- | --- |
| `completed` | none | Finished. `result` is present. |
| `cancelled` | `user` | `benchmark.cancel`. |
| `cancelled` | `stream_started` | `stream.start` or `stream.resume` arrived. Bridge ended the run and waited for the encoder process to exit, at most 1 s, before it passed the command on. The command is never refused or delayed longer because of a benchmark, and an invalid one still gets its own error. |
| `cancelled` | `recording_started` | `recording.start` arrived, handled the same way. |
| `cancelled` | `no_clients` | No Studio was connected for 1 s, or Bridge is shutting down. |
| `failed` | `timed_out` | The whole run took more than 60 s. |
| `failed` | `render_failed` | The renderer gave no number at any size. |
| `failed` | `encoders_failed` | No encoder gave a number at any size. |

A newer Bridge may add reasons; Studio shows an unknown one as a general failure. `cancelled` and `failed` carry no `result`, and neither does `running`.

`result` is `{ measuredAt, adapter, render, encoders }`. `render` is a list of `{ width, height, fps }`, one for each size that worked, and never empty. `encoders` is `{ id, samples, error? }` for every working encoder, in Bridge's order, and at least one has a sample. `samples` has the same shape as `render` and holds the sizes that worked; every `fps` is finite and above 0. `error` is set when a run of that encoder failed or ran out of time (8 s), as text for logs, and `samples` then holds what did work: possibly one sample, possibly none. `render` and `encoders[].samples` are the `BenchmarkInput` of Studio's recommendation, without conversion. A software renderer (`capabilities.renderer.software`) is measured like any other. One failing encoder does not end the run.

`runtime.stats.audio` is `{ filledMs, droppedMs, programDelayMs, sources }`. `filledMs` is the silence the writer added because the mix was late, and `droppedMs` the audio it dropped because the mix ran ahead. Both count from the moment the publication is `live`, for each `ffmpeg` run, like `encoderSkippedFrames`: a reconnect starts them at 0. `programDelayMs` is how far the mix runs behind real time. `sources` lists `{ sourceId, driftPpm, bufferMs }` for each audio source. The field is `null` while Bridge does not mix. A 1.5 Bridge omits it. Added in 1.6.

`projectId` and `projectName` name the loaded project. A tab with another project open does not send it while the session is `running` or `stopping`: it waits for the stream to stop, so a reload or a second tab never replaces a program on air.

`programSceneId` is the scene on Program. It is present whenever the loaded project has a scene. Studio marks Program from this field, not from its own `program.setScene`.

`Device` is `{ id, kind, name, isDefault, video?, formats? }`. `kind` is `camera`, `audio_input`, `audio_output`, or `display`. `devices.changed` replaces the previous list. Bridge sends it when the list changes, at most every 2 seconds.

- A display `id` is the monitor device path, stable across restarts. `name` is the monitor name with its size. `video` is `{ width, height, frameRate }`, the native mode and refresh rate. Studio writes the size to `ScreenSource.width` and `height` when the operator picks the display.
- A camera `id` is the Media Foundation symbolic link on Windows and the `/dev/v4l/by-id/` path on Linux, or `/dev/videoN` for a device without such a link (v4l2loopback, for example). A browser device id is not one of them: Studio matches a camera picked without Bridge by name once it connects. `formats` lists `{ width, height, frameRate }` the camera captures, largest first, and `video` is the first of them.
- Audio devices have neither field.

`windows.listed` carries `{ id, title, app, width, height }` for each visible, titled window that is not minimized and not Bridge's own. `width` and `height` are the whole window in physical pixels as Bridge captures it (the frame without its shadow), not the client area. `id` is `window:{exe}:{class}:{hwnd}`. Studio stores it in `ScreenSource.displayId` with `captureTarget: window`, and the title in `ScreenSource.settings.windowTitle`. The handle does not survive a restart of the application, so Bridge finds the window again by `exe`, class, and title. When several windows match and none has the saved title, Bridge shows nothing and reports `window_ambiguous`: a guess could put the wrong window on air. On Linux the system portal picks the window, and the list is empty.

### Screens and windows on Linux

`screen.picked.displayId` is `portal:` and 32 hex digits. Studio stores it in `ScreenSource.displayId` with `captureTarget`, `width` and `height`, and no `windowTitle`: the portal gives no title. `width` and `height` are what the portal reports, which on a scaled screen can be the logical size; the frames have their own size. The id is stable: Bridge maps it to the restore token of the portal, keeps the newest token in its own folder, and never sends a token or puts it in the document. After a restart of Bridge the source opens without a dialog. An id without `portal:` (a document from another system) gives `device_lost`: pick again on this computer. An id Bridge holds no token for, because it was picked on another computer, the dialog was cancelled, or the sharing was stopped in the system, gives `permission_denied`, and Bridge shows no dialog on its own: the operator picks again. The one exception is Hyprland: the first time a screen is shown without the cursor, its dialog appears once more (ADR-019).

`runtime.stats` is one sample. Every measurement is present. A missing sample is `null`, not `0` and not an omitted field. `source.error` does not stop the rest of the program. The element stays empty on Program. Its `code` is a short string, not an `ErrorCode`:

| `code` | When |
| --- | --- |
| `asset_missing` | The file of `assetId` is not in the Bridge cache. Studio sends it with `PUT /assets/{sha256}`. |
| `decode_failed` | The file is there, but Bridge cannot decode it. |
| `unsupported` | This Bridge does not draw the source or element type yet. Also a `moonbase:browser-tab` audio source. |
| `device_lost` | A device the source uses disappeared: a display, camera, window, or microphone. The element stays empty (a channel stays silent) until it returns. |
| `device_busy` | Another program holds the camera, or holds the microphone in exclusive mode. |
| `permission_denied` | The operating system does not let Bridge use the device, for example the Windows camera or microphone privacy setting. On Linux also a cancelled system dialog, a screen sharing stopped in the system, or a screen that has to be picked again. |
| `window_ambiguous` | Several windows match the saved one and none is certain. Studio asks the operator to pick again. |
| `page_failed` | A browser page cannot open or load: the address is refused, no `DOMContentLoaded` within 20 s (on Linux counted from when the engine is ready, which may take 90 s more), or an error page. The message never holds the address. Added in 1.14. |
| `browser_crashed` | The browser process or the process of the page was lost. Bridge reopens the page after a wait that grows from 2 s to 60 s. Added in 1.14. |

A newer Bridge may add codes. Studio shows an unknown code as a generic source failure. Bridge sends `source.error` once per source and cause, not every frame. `source.recovered` follows when the source draws again, for example after the missing file arrives. The snapshot carries no errors, so after it Bridge repeats every open `source.error` whose source is in the loaded document, and a Studio that reconnects sees a source that is still broken. A repeat is not a new failure: Studio replaces what it has for that source.

## Project document

Bridge reads `ProjectFile` and never writes it. The model is `bridge-project`.

- Unknown fields are ignored at every level. Studio adds fields faster than Bridge.
- An unknown `type` of an element, source, effect, or transition, or an unknown background `kind`, is kept as an unknown entry. Bridge skips it when drawing and logs it once. The document is accepted.
- A known `type` with a bad field rejects the whole document with `invalid_project`, in every session state. Studio validates with Zod before sending, so this is a Studio bug.
- Bridge reads `settings.audio.monitorDeviceId` and `audioMixer.overlay` (fader, mute, solo, monitoring, effects, sounds). Studio decides when a sound plays: it no longer writes triggers, instance limits, a cooldown or a scene policy, and Bridge ignores them in an old document.
- Bridge reads `project.studio` (cameras with `sourceId`, `shot`, `priority` and `target.personIds`; people; microphones with `channelId` and `personId`), `scene.settings.director.enabled` and, in format 6, `settings.director` `{ plugin, values }` for the director. A scene without `settings.director` is not available to the director. Formats 4 and 5 have no director plugin; their old thresholds are ignored. A reference to a missing source, channel or person is skipped.
- Bridge also rejects a duplicate scene, source, asset, or element id. A project without scenes is valid: a new Studio project has none. A reference to a missing source, asset, or channel is a warning in the log. The element is drawn as a missing source.

A rejected document is a rejected command. The session and the loaded project stay as they were. When Bridge accepts a document and later fails to open what it needs (an asset, a device), the answer is `ack`, the session stays as it is, and the failure arrives as `source.error` for that source.

## Project revisions

| Command | Condition | Answer | Effect |
| --- | --- | --- | --- |
| `session.load` | session `running` or `stopping` | `invalid_state` | none |
| `session.load` | the document is rejected | `invalid_project` | none |
| `session.load` | the document is accepted | `ack` | `session.state` `ready` with `revision` and `programSceneId` |
| `project.update` | session not `ready`, `running`, or `stopping` | `invalid_state` | none |
| `project.update` | `baseRevision` is not the loaded revision | `revision_conflict` | none |
| `project.update` | `revision` is not greater than `baseRevision` | `invalid_payload` | none |
| `project.update` | the document is rejected | `invalid_project` | none, the revision stays |
| `project.update` | the document is accepted | `ack` | `session.state` with the new `revision`, same state |

Studio picks revisions. They grow monotonically and start from the current time in microseconds when Studio opens or creates a project, so a reloaded tab does not reuse the revision of the previous document.

Studio sends `session.load` after the handshake when the snapshot `revision` differs from its own, after it opens or creates a project, and after `revision_conflict` on its own `project.update`. A `session.state` event with a revision Studio did not send does not trigger `session.load`.

Editing one Bridge from two Studio tabs is not supported. Bridge does not enforce it: two tabs that both edit overwrite each other. A second tab may watch.

## Program scene

- After `session.load` the Program scene is the one that was on Program, if the new document still has it. Otherwise it is the first scene, or none when the document has no scenes.
- `project.update` that removes the Program scene moves Program to the first scene (or none) and sends `session.state` with the new `programSceneId`.
- `program.setScene` is valid in `ready` and `running`.
- With `director` in `auto`, the director plugin changes Program (see `director.state`). `program.setScene` from Studio without `keepAuto` turns `auto` to `manual`; with `keepAuto` see `director.state`.
- With `director` in `auto` and a running plugin that reads camera pictures, Bridge also opens the cameras of the available scenes that Program does not show (at most 6). They close 10 s after `manual`.
- A Program change is a cut on the next frame, unless the new scene's `defaultTransitionId` names a `fade` and Bridge has `scene_transitions`. Then the picture crossfades from the last Program frame to the new scene over the transition's `durationMs` (at most 10 s), following `curve`. Every other type (`cut`, `dissolve`, `slide`, `zoom`, unknown) is a cut, and so is a change to a scene of another project or from a scene that is gone. A change in the middle of a fade starts a new fade from the mixed picture. Audio follows the new scene at once. The publication, the `ffmpeg` process, and the frame clock do not change.

## HTTP endpoints

All endpoints listen on the same address as `/ws` and accept the same `Origin` list (ADR-007). They also answer `403` to a `Host` (or request address) that is not `localhost`, an IPv4 literal, or an IPv6 literal in brackets, on any port. A request without `Host` is served. An endpoint behind a feature flag answers `404` when the flag is not in `capabilities.features`.

| Endpoint | Flag | Body | Answer |
| --- | --- | --- | --- |
| `GET /health` | — | — | `HealthResponse` |
| `POST /assets/missing` | `asset_upload` | `AssetList`: SHA-256 of every file the document uses | `AssetList`: the ones Bridge does not have |
| `PUT /assets/{sha256}` | `asset_upload` | the file, at most 1 GiB | `204`. `400` when the body does not hash to `{sha256}`, `413` when it is too large |
| `GET /program.mjpeg?fps=&width=` | `program_preview` | — | `multipart/x-mixed-replace` JPEG frames of the Program Output |
| `GET /preview.mjpeg?fps=&width=` | `scene_preview` | — | `multipart/x-mixed-replace` JPEG frames of the scene `preview.setScene` chose |
| `GET /sources/{sourceId}.mjpeg?fps=&width=` | `source_preview` | — | `multipart/x-mixed-replace` JPEG frames of one live source. `404` for a source that is not in the loaded project or not live, `503` with `Retry-After` above the preview limit |
| `GET /sources/{sourceId}.rgba?fps=&width=` | `source_preview` | — | Same stream with raw parts (`application/x-moonbase-rgba`) instead of JPEG. A Bridge without it answers `404`, and Studio falls back to `.mjpeg` |
| `GET /sources/{sourceId}.jpg?size=` | `source_still` | — | One JPEG: the middle square of the newest frame. `404` as for `.mjpeg`, `503` with `Retry-After` when the source gives no frame |

Files are addressed by content. Studio keeps the digest in `asset.metadata.sha256`, and Bridge looks the file up by that digest. The same file used by two projects is stored once. Studio sends files on import while Bridge is connected, and after `session.load` and `project.update` for the digests `POST /assets/missing` returns. An error body is `ErrorPayload`.

`/program.mjpeg` takes `fps` from 1 to 15 (default 5) and `width` from 160 to 1280 (default 640). Values out of range are clamped. The height follows the output frame. The stream runs while the client reads it. An `<img>` does not send `Origin`, so another page can show the picture but cannot read its pixels.

`/preview.mjpeg` takes `fps` from 1 to 10 (default 10) and `width` from 160 to 640 (default 640), clamped, and accepts the same origins. It has no client limit. It shows the scene of `preview.setScene` as Program would draw it, without a transition. The stream sends nothing while no scene is chosen, the chosen scene is not in the loaded document, or it is the Program scene. After a change of the chosen scene it sends nothing until the new one is drawn, so the client keeps the last picture it has; a Studio that must not show that picture hides it itself. Program comes first: the preview is drawn after Program's frame, at most 10 times a second, not while Program is late or has little time left before its next frame, and not for 500 ms after a late frame. Then the stream repeats the last picture. A client of `/preview.mjpeg` wakes the renderer as a client of `/program.mjpeg` does.

The sources only the previewed scene shows are open while the stream has a client, and 2 seconds after the last one left. A camera, a screen, a window and a page are shared with Program, so a scene that goes on Program has its picture from the first frame; a page with "refresh on activate" therefore reloads when it enters the preview, not when it enters Program. A page is left out of the preview when it does not fit in the limits beside Program's pages. A film (a `video` element, or an `animation` that is a video file) that Program does not show plays in the preview from a second decoder of its own, always without sound: it starts where the film would go on in Program, saves no place, adds no input to the mixer, and is not in `media.state`. It takes the hold of the film (`media.control`) when it opens; a later `media.control` does not reach the copy that is already open. A film whose source Program shows is the picture of Program. Errors of sources only the preview shows are not reported (`source.error`), and `runtime.stats.sources` does not list them.

`/sources/{sourceId}.mjpeg` takes `fps` from 1 to 60 (default 30) and `width` from 160 to 1280 (default 640). Studio asks for 960 wide and for 15, 30, or 60. A value above 60 is clamped. The stream sends a JPEG only when the source has a new frame, and never faster than `fps`, so a slower source is not padded with copies. Each part may carry `X-Moonbase-Seq`, `X-Moonbase-Captured-Ns`, `X-Moonbase-Ready-Ns`, and `X-Moonbase-Path` (`gpu` or `cpu`). Those headers are on the bridge media clock. Encoding runs off the Program Output thread. Preview joins the display session Program already opened instead of capturing the monitor again. In Connected mode the Studio editor decodes the JPEG and uploads it to Pixi. Opening it keeps the source captured; closing it lets Bridge close the device 10 seconds after its last user. Bridge serves at most 8 previews at once.

`/sources/{sourceId}.rgba` takes the same `fps` and `width` and sends the same headers, plus `X-Moonbase-Width` and `X-Moonbase-Height`. A part is `Content-Type: application/x-moonbase-rgba` with tight RGBA rows, top to bottom, alpha 255, `Content-Length = width × height × 4` (about 2 MB at 960×540). Nothing is encoded, so it is meant for a Studio on the same computer. It counts toward the same limit of 8 previews. It needs no new feature flag: Studio tries it and falls back to `.mjpeg` on `404`, which is what an older Bridge answers.

`/sources/{sourceId}.jpg` takes `size`, the side in pixels, from 64 to 512 (default 128, a key of the Commander deck), and accepts the same origins. It is for a picture now and then, about once a second, not for a moving one. It takes none of the 8 preview places. Like a preview it joins the open capture or opens the device, which closes 10 seconds after the last user, so a client that asks every second keeps it open. The first picture of a device that has to open takes as long as the device needs, at most 2 seconds; then the answer is `503`. The answer is never cached (`Cache-Control: no-store`).

## States

Session and RTMP are separate machines. A session error does not change RTMP. An RTMP error does not change the session. A command rejected with `invalid_state` changes neither and sends no event. Every transition sends one event. An RTMP transition sets a new `since`.

Session, after `hello`. `stream.start` is the only way into `running`.

| From | Cause | To |
| --- | --- | --- |
| `connected` | `session.load` accepted | `initializing` |
| `ready` | `session.load` accepted | `initializing` |
| `error` | `session.load` accepted | `initializing` |
| `initializing` | project accepted | `ready` |
| `initializing` | project rejected | `error` |
| `ready` | `stream.start` | `running` |
| `running` | `stream.stop` | `stopping` |
| `stopping` | stop finished | `ready` |
| `stopping` | stop failed | `error` |

Today Bridge parses the document before it answers, so `initializing` passes without an event: `ack`, then `session.state` `ready`.

Valid commands per session state:

| Command | Valid in |
| --- | --- |
| `session.load` | `connected`, `ready`, `error` |
| `project.update` | `ready`, `running`, `stopping` |
| `program.setScene` | `ready`, `running` |
| `stream.start` | `ready`, with RTMP `idle` |
| `stream.stop` | `running` |
| `stream.pause`, `stream.resume` | `running` |
| `devices.list` | every state |
| `windows.list` | every state |
| `screen.pick` | every state |
| `overlay.voice.start`, `overlay.voice.stop`, `overlay.voice.gain` | `ready`, `running`, `stopping` (a document is loaded) |
| `benchmark.start` | `connected`, `ready`, `error`, with no recording `starting`, `recording` or `stopping`, and no benchmark running |
| `benchmark.cancel` | every state |
| `media.control` | `ready`, `running`, `stopping` (a document is loaded) |
| `director.setMode` | every state |
| `director.pause` | every state |
| `director.modules.install` | every state |
| `director.modules.choose` | every state |
| `director.plugins.rescan`, `director.plugins.openFolder`, `director.cancelNext` | every state |
| `director.plugins.restart` | every state; `invalid_state` without an installed plugin in the loaded document |
| `hotkeys.set` | every state |
| `preview.setScene` | every state |
| `mixer.set` | `ready`, `running`, `stopping` (a document is loaded) |

| `recording.start` | `ready`, `running`, `stopping` (a document is loaded), with recording `idle` or `error` |
| `recording.stop` | any session state, with recording `starting` or `recording` |
| `recording.openFolder` | every state |

Anything else is `invalid_state`. `stream.pause`, `stream.resume`, and `program.setScene` do not change the session.

RTMP:

| From | Cause | To |
| --- | --- | --- |
| `idle` | `stream.start` | `connecting` |
| `connecting` | publication is up | `live` |
| `connecting` | publication failed | `error` |
| `connecting` | `stream.stop` | `idle` |
| `live` | publication lost | `error` |
| `live` | `stream.pause` | `paused` |
| `live` | `stream.stop` | `idle` |
| `paused` | `stream.resume` | `connecting` |
| `paused` | `stream.stop` | `idle` |
| `error` | `stream.resume` | `connecting` |
| `error` | `stream.stop` | `idle` |

`stream.pause` is valid only in `live`. `stream.resume` is valid only in `paused` and `error`. Any other pair is `invalid_state`.

`stream.start` moves the session from `ready` to `running` and RTMP from `idle` to `connecting` together. `stream.stop` moves the session to `stopping` and RTMP to `idle` together. A later RTMP failure leaves the session in `running`. A report from the output that arrives after `stream.stop` (for example “publication is up”) changes nothing.

Recording, after `hello`, for a Bridge with the `recording` feature. It has no effect on the two machines above.

| From | Cause | To |
| --- | --- | --- |
| `idle`, `error` | `recording.start` | `starting` |
| `starting` | the file is open and data flows | `recording` |
| `starting`, `recording` | `recording.stop` | `stopping` |
| `recording` | the output profile changed | `starting` (a new file) |
| `stopping` | the file is finished | `idle` |
| `starting`, `recording`, `stopping` | the recording failed | `error` |

Benchmark, after `hello`, for a Bridge with the `benchmark` feature. It runs beside the other machines and yields to them.

| From | Cause | To |
| --- | --- | --- |
| `idle`, `completed`, `cancelled`, `failed` | `benchmark.start` | `running` |
| `running` | all steps done, an encoder has a number | `completed` |
| `running` | `benchmark.cancel`, `stream.start`, `stream.resume`, `recording.start`, no Studio connected | `cancelled` |
| `running` | over 60 s, no renderer number, no encoder number | `failed` |

`stream.start`, `stream.resume` and `recording.start` end a running benchmark first: they are passed on only after the encoder process of the benchmark has exited (at most 1 s). Nothing else moves the benchmark: `session.*`, `project.*`, `program.*` and `stream.stop` leave it alone.

A report from the recorder that no longer fits the state (for example "started" after `recording.stop`) changes nothing. `recording.start` in any other state, and `recording.stop` in `idle`, `stopping`, and `error`, is `invalid_state`.
