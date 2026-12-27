# Director plugins: the standard (API 1)

State: draft of 26 December 2026, branch `feature/director-plugins`. Decision: [ADR-025](./decisions.md). Work plan: [stage-12-director-plugins.md](./stage-12-director-plugins.md).

Bridge has no director of its own. A **director plugin** is a program in a folder on the operator's computer. Bridge starts it, tells it what the studio looks like and what the microphones and cameras deliver (levels, camera pictures and, when asked, the sound itself), and the plugin decides which scene goes on Program and when. Bridge executes the cut and shows what the plugin reports. One plugin runs at a time.

This page is the whole standard: the folder, the manifest, the messages, the camera pictures, the microphone sound, and what Bridge guards. The words MUST and SHOULD say what Bridge checks or relies on.

## Who does what

| Bridge (host) | Plugin |
| --- | --- |
| Finds plugins, checks their manifest, starts and stops the program | Reads levels, pictures and sound, runs its analyses |
| Sends the studio, the settings, the mode, the Program scene, the levels | Scores scenes, decides what goes on Program and when |
| Serves camera pictures and microphone sound over HTTP | Announces the next scene (`next`) and cuts (`cut`) |
| Executes a cut, when the three guards allow it | Reports scores, signals and reasons for the board in Studio |
| Shows the plugin's state in Studio | Declares its settings; Studio draws the form |

The three guards of Bridge (nothing else is checked, no timing, no rate):

1. **The operator wins.** A scene the operator picked is never overwritten by a late cut. In manual mode and while paused every cut is refused.
2. **Only scenes the operator made available.** A cut to any other scene is refused.
3. **A plugin that died or went silent turns the automatic off.** The mode becomes `manual`, Studio shows the failure, and the program goes on.

## The folder

Bridge reads plugins from one folder, the directors folder:

| System | Folder |
| --- | --- |
| Windows | `%LOCALAPPDATA%\MoonBase\Bridge\directors\` |
| Linux | `~/.local/share/moonbase/bridge/directors/` |

The option `--directors-dir` (or `MOONBASE_BRIDGE_DIRECTORS_DIR`) names another one. Bridge creates the folder when it is missing. Bridge downloads nothing: the operator unpacks a plugin there.

Each plugin is one sub-folder with a `manifest.json` in it. The name of the sub-folder does not matter. Bridge reads the folder at start and on `director.plugins.rescan`. It never follows a link out of the folder. It reads at most 256 plugin folders, the first by name; the rest are not listed.

```
directors/
  moonbase-podcast/
    manifest.json
    moonbase-director-podcast.exe
    models/…
```

## The manifest

`manifest.json`, UTF-8 (a byte order mark at the start is accepted), at most 256 KiB.

```json
{
  "api": 1,
  "id": "moonbase.podcast",
  "name": { "pl": "Realizator podcastowy", "en": "Podcast director" },
  "description": { "pl": "Pokazuje osobę, która mówi.", "en": "Shows who speaks." },
  "version": "1.0.0",
  "author": "MoonBase",
  "homepage": "https://github.com/moonbase/moonbase-director-podcast",
  "run": {
    "windows-x86_64": { "program": "moonbase-director-podcast.exe", "args": [] },
    "linux-x86_64": { "program": "moonbase-director-podcast", "args": [] }
  },
  "inputs": { "levels": true, "frames": { "width": 320 }, "audio": { "sampleRate": 16000 } },
  "fields": [
    { "id": "minShotMs", "type": "slider", "name": { "pl": "Najkrótsze ujęcie", "en": "Shortest shot" },
      "min": 500, "max": 20000, "step": 100, "unit": "ms", "default": 3000 }
  ],
  "tools": [
    {
      "id": "face",
      "name": { "pl": "Twarz w kadrze", "en": "Face in the picture" },
      "description": { "pl": "Schodzi ze zbliżenia, na którym nie widać twarzy.", "en": "Leaves a close-up without a face." },
      "fields": [
        { "id": "enabled", "type": "toggle", "name": { "pl": "Włączone", "en": "On" }, "default": true },
        { "id": "weight", "type": "slider", "name": { "pl": "Waga", "en": "Weight" }, "min": 0, "max": 5, "step": 1, "default": 3 }
      ]
    }
  ],
  "reasons": {
    "face_missing": { "pl": "brak twarzy", "en": "no face" }
  },
  "signals": {
    "face_visible": {
      "name": { "pl": "Twarz", "en": "Face" },
      "on": { "pl": "Twarz widoczna", "en": "Face visible" },
      "off": { "pl": "Brak twarzy", "en": "No face" }
    }
  }
}
```

A **text** is a string, or an object of language code to string (`pl`, `en`). Studio shows the operator's language, then `en`, then any.

| Field | Rule |
| --- | --- |
| `api` | MUST be `1`. Another number: the plugin is listed as `invalid` with the code `api_unsupported` |
| `id` | MUST match `^[a-z0-9]+([._-][a-z0-9]+)*$`, at most 64 characters. Two folders with the same id: the second (by folder name) is `invalid`, `duplicate_id` |
| `name` | Text, 1 to 80 characters. MUST be present |
| `description` | Text, at most 400 characters. Optional |
| `version` | String, at most 32 characters. MUST be present. Bridge does not compare versions |
| `author`, `homepage` | Optional strings (at most 120 and 300). `homepage` MUST start with `https://`, otherwise it is dropped |
| `run` | MUST be present. Object keyed by `{os}-{arch}`, the strings of `bridge.hello`: `windows-x86_64`, `linux-x86_64`, `linux-aarch64`. No entry for this machine: state `unsupported` |
| `run.*.program` | Path relative to the plugin folder, with `/`. No `..`, no absolute path, no drive letter. These path rules hold for every entry of `run`; that the file MUST exist is checked for the entry of this machine only |
| `run.*.args` | Array of strings, at most 32. Optional |
| `inputs.levels` | `true`: Bridge sends `levels`. Default `false` |
| `inputs.frames` | `false` (default) or `{ "width": n }`, 64 to 640: Bridge keeps cameras open and serves their pictures, `width` is the default width |
| `inputs.audio` | `false` (default) or `{ "sampleRate": n }`, `n` is 16000 or 48000: Bridge serves the sound of the microphones at that rate, see [Microphone sound](#microphone-sound) |
| `fields` | General settings: array of fields, at most 32. Optional |
| `tools` | Array of at most 32 tools: `{ id, name, description?, fields }`, each with at most 32 fields. A tool is a group in the form. A tool with no fields is not drawn. Optional |
| `reasons` | Text for each `reason.code` the plugin sends. Optional; a code without a text is shown as written |
| `signals` | For each `signal.kind`: `{ name, on?, off? }`. `on` is shown when `value >= 0.5`, `off` below. Without them Studio shows the number. Optional |

Ids of tools and fields MUST match `^[a-zA-Z][a-zA-Z0-9_]*$`, at most 40 characters, and be unique in their list.

### Fields

| `type` | More keys | Value |
| --- | --- | --- |
| `toggle` | | boolean |
| `slider` | `min`, `max`, `step`, `unit?` | number, on the grid `min + k * step`, inside `min..max` |
| `number` | `min`, `max`, `step?`, `unit?` | number inside `min..max` |
| `select` | `options`: 2 to 32 of `{ "value": string, "name": text }` | one of the `value`s |

Every field has `id`, `type`, `name` (text), `default` and an optional `description` (text). `default` MUST be a valid value. `unit` is a short string (at most 8 characters) shown after the number.

A field of an unknown `type`, or with a broken rule, makes the whole manifest `invalid` (`manifest_invalid`, with the path of the fault in the message), so a plugin author sees the mistake at once. Unknown keys are ignored: a later API may add some.

### Where the values live

In the project document (format 6), so each project carries its own director and settings:

```json
"settings": {
  "director": {
    "plugin": "moonbase.podcast",
    "values": {
      "moonbase.podcast": { "minShotMs": 3000, "face.enabled": true, "face.weight": 3 }
    }
  }
}
```

`plugin` is the id of the director of this project, or `null` for none. The key of a general field is its `id`; the key of a tool's field is `toolId.fieldId`. `values` keeps the settings of plugins that are not chosen now, so switching back loses nothing.

Bridge cleans the values before it sends them to the plugin: a missing key takes `default`, a number outside its range is clamped, a slider value is moved to the grid, a value of the wrong type or an unknown option takes `default`, unknown keys are dropped. The plugin always gets a complete, valid set.

## The process

Bridge starts `program` with `args`, with the plugin folder as the working directory, when a loaded document names the plugin. It stops it when the document names another plugin or none, when the document is unloaded, and when Bridge ends. The plugin runs in manual mode too, so the board shows scores before the operator turns the automatic on.

- **stdin** carries messages from Bridge, **stdout** messages to Bridge. Each message is one line of UTF-8 JSON, an object with a string `type`, ended by `\n`. A line is at most 1 MiB. Nothing else may be written to stdout.
- **stderr** is the plugin's log. Bridge copies it to its own log, at most 100 lines a second.
- Bridge ends a plugin by closing its stdin. The plugin MUST exit within 3 seconds; after that Bridge kills it. On Windows the process is in a job object and dies with Bridge.
- The plugin MUST ignore a message `type` it does not know, and unknown keys. Bridge does the same. A later minor change of the API only adds.
- Environment: `MOONBASE_DIRECTOR_API=1`, `MOONBASE_DIRECTOR_PLUGIN_DIR` (the plugin folder), and a data folder the plugin may write to, `MOONBASE_DIRECTOR_DATA_DIR`: `director-data/<id>` beside the modules folder of Bridge (`%LOCALAPPDATA%\MoonBase\Bridge\director-data\<id>`, `~/.local/share/moonbase/bridge/director-data/<id>`), also with `--directors-dir`; `--modules-dir` moves it with the modules folder. Bridge creates it; it survives an update of the plugin.

### Failures

| What happens | Code | Bridge does |
| --- | --- | --- |
| The program cannot be started | `spawn_failed` | plugin `failed` |
| No `ready` within 10 s of `hello` | `handshake_timeout` | kills it, `failed` |
| `ready` with another `api` | `api_unsupported` | ends it, `failed` |
| The process exits by itself | `exited` | `failed` |
| No line on stdout for 5 s while a document is loaded | `silent` | kills it, `failed` |
| 20 lines in a row that are not valid messages, a line over 1 MiB, or the plugin does not read its stdin | `protocol` | kills it, `failed` |

An empty line is not a valid message. A message of a `type` Bridge does not know is not invalid.

`failed` means: `director.state.failed` is `true`, the mode is `manual`, `next` is cleared, and nothing else changes: Program, the stream and the recording go on. Bridge does not restart a plugin by itself. The operator restarts it from Studio (`director.plugins.restart`), or it starts again when the document names it anew: another plugin id or another project clears the failure. `director.plugins.rescan` does not.

When the document names no plugin, or one that cannot run (not installed, `invalid`, `unsupported`), the mode is `manual` as well, without a failure.

To stay alive a plugin SHOULD send `status` at least once a second.

## Messages from Bridge

### `hello`

First message, once.

```json
{ "type": "hello", "api": 1, "bridge": { "version": "0.4.0" },
  "plugin": { "id": "moonbase.podcast" },
  "media": { "baseUrl": "http://127.0.0.1:9473" } }
```

The plugin answers `{ "type": "ready", "api": 1 }`. After `ready` Bridge sends `stage`, `settings` and `state`, in this order.

### `stage`

The studio of the loaded document. Sent after `ready` and after every change of the document that changes it.

```json
{ "type": "stage",
  "project": { "id": "…", "name": "Podcast" },
  "people": [ { "id": "person-anna", "name": "Anna" } ],
  "cameras": [
    { "id": "camera-1", "name": "Zbliżenie Anny", "sourceId": "…", "shot": "close", "priority": 3,
      "personIds": ["person-anna"],
      "frameUrl": "http://127.0.0.1:9473/director/cameras/camera-1.rgba" }
  ],
  "microphones": [ { "id": "mic-1", "name": "Mikrofon Anny", "channelId": "…", "personId": "person-anna",
      "audioUrl": "http://127.0.0.1:9473/director/microphones/mic-1.pcm" } ],
  "scenes": [ { "id": "scene-anna", "name": "Anna", "cameraIds": ["camera-1"], "personIds": ["person-anna"] } ] }
```

- `people`, `cameras` and `microphones` are everything in the studio of the document, in document order.
- `shot` is `close`, `medium`, `wide` or `unknown`. `priority` is 1 to 5. `personIds` are the people the camera shows.
- `frameUrl` is `null` when the plugin did not ask for frames or the camera is not one of the watched ones (see below).
- `microphones[].channelId` is the mixer channel of `levels`. `personId` is `null` for a microphone without a person.
- `audioUrl` is `null` when the plugin did not ask for audio, the microphone's channel is not in the mixer, or the microphone is past the eighth (see [Microphone sound](#microphone-sound)).
- `scenes` are the **available scenes**: the operator turned them on for the director and they show at least one studio camera. They are the only scenes a plugin may cut to. `cameraIds` are the studio cameras the scene shows, `personIds` the people those cameras show.
- Without a studio in the document every list is empty.

### `settings`

```json
{ "type": "settings", "values": { "minShotMs": 3000, "face.enabled": true, "face.weight": 3 } }
```

The complete cleaned values. Sent after `stage` and whenever the operator changes one.

### `state`

```json
{ "type": "state", "mode": "auto", "paused": false, "canCut": true,
  "programSceneId": "scene-wide", "session": "running", "cause": "operator" }
```

Sent after `settings` and on every change of one of its values. Bridge also sends `state` after every operator pick, also when no value changed. A `cut` the plugin wrote before it was sent that state is refused with `operator`.

- `mode`: `auto` or `manual`. `paused`: the operator paused the automatic (only in `auto`).
- `canCut`: `mode` is `auto`, not paused, and the session is `ready` or `running`. A `cut` while it is `false` is refused.
- `programSceneId`: the scene on Program, also one that is not available. `null` without one.
- `session`: the session state of the contract with Studio (`idle`, `ready`, `running`, …).
- `cause`: why this state was sent: `start`, `operator` (the operator changed the mode, paused, resumed or picked a scene), `director` (a cut of the plugin), `project` (the document), `session`.

A Program change with `cause: "operator"` in `auto` is the operator's pick:

- **An available scene:** the mode stays `auto` and `canCut` stays `true`. The plugin decides how long the pick stays; Bridge does not hold it.
- **A scene that is not available** (a break card): Bridge pauses the director by itself. The same `state` carries `paused: true` and `canCut: false`, and every cut is refused until the operator resumes, picks an available scene, or turns the automatic off.

### `levels`

About 15 times a second, when `inputs.levels` is `true`. Lossy: a slow plugin loses readings, never delays Bridge.

```json
{ "type": "levels", "channels": [ { "channelId": "…", "rmsDb": -22.4, "peakDb": -15.0 } ] }
```

`channels` are the channel entries of `audio.levels` of the contract with Studio, unchanged (they may carry more keys). The reading is after the fader and mute: a muted microphone is silent.

### `cut.result`

The answer to every `cut`.

```json
{ "type": "cut.result", "sceneId": "scene-anna", "ok": false, "code": "paused", "message": "…" }
```

`code` when `ok` is `false`: `manual`, `paused`, `session` (not `ready` or `running`), `not_available` (not an available scene), `cancelled` (the operator cancelled the `next` this cut names), `operator` (the operator picked a scene at the same moment), `refused` (the session refused; `message` says why).

### `next.cancelled`

```json
{ "type": "next.cancelled", "id": "n-17" }
```

The operator cancelled the announcement `id`. Bridge already took it off the board and will refuse a `cut` that names it. What to do next is the plugin's choice.

## Messages from the plugin

### `ready`

`{ "type": "ready", "api": 1 }`, once, after `hello`. Messages before `ready` are ignored.

### `status`

What the board shows. Each `status` replaces the one before it. Lossy on the way to Studio.

```json
{ "type": "status",
  "scores": [ { "sceneId": "scene-anna", "score": 0.97,
                "contributions": [ { "tool": "speaker", "value": 0.56 }, { "tool": "shot", "value": 0.41 } ] } ],
  "signals": [ { "kind": "speaking", "subject": { "type": "person", "id": "person-anna" }, "value": 1, "confidence": 1 } ] }
```

- `scores`: `score` is 0 to 1. `contributions` are optional; `tool` SHOULD be the id of a tool of the manifest, so Studio can name it. Bridge drops scores of scenes that are not available and orders the rest as in the document.
- `signals`: `kind` is the plugin's own string, `subject.type` is `person` or `camera`, `value` and `confidence` (default 1) are 0 to 1. At most 256 signals, at most 64 scores.

Both keys are optional. An empty `{ "type": "status" }` is a valid sign of life.

### `next`

Announces the scene the plugin means to cut to. Display only: Bridge does not cut by itself.

```json
{ "type": "next", "id": "n-17", "sceneId": "scene-marek", "inMs": 2500,
  "reason": { "code": "speaker", "personId": "person-marek", "cameraId": "camera-2" } }
```

- `id` is the plugin's own string (at most 64 characters), new for each announcement. `inMs` is the time to the cut from now, 0 to 600000; without it Studio shows no countdown.
- A new `next` replaces the one before. `{ "type": "next", "id": null }` withdraws it. An accepted `cut` clears it.
- A `next` for a scene that is not available is dropped, and the one before stays.
- A `next` is kept in `manual` mode too: the board shows what the plugin would do.

### `cut`

```json
{ "type": "cut", "sceneId": "scene-marek", "next": "n-17",
  "reason": { "code": "speaker", "personId": "person-marek", "cameraId": "camera-2" } }
```

Bridge checks the guards and switches Program, exactly like `program.setScene` of Studio (same transition). `next` is optional: it names the announcement this cut carries out. `reason` is shown on the board and written to the log: `code` is the plugin's own string (at most 40 characters, the code `operator` is Bridge's and is refused), `personId` and `cameraId` are optional. A cut to the scene already on Program is accepted and only replaces the shown reason.

## Camera pictures

When the manifest asks for frames, Bridge keeps open the studio cameras of the available scenes, at most 6, in the order of the studio, **only while the mode is `auto`** and the plugin runs. Outside `auto` the cameras that Program does not show are closed, as before.

```
GET {frameUrl}?width=320
```

- `200`: the newest picture. Body: tight RGBA rows, top to bottom, `width × height × 4` bytes. Headers: `X-Moonbase-Width`, `X-Moonbase-Height`, `X-Moonbase-Seq` (grows with each new picture of the camera; the same number means the same picture), `X-Moonbase-Age-Ms`.
- `204`: no picture now: the camera is not one of the watched ones, the mode is not `auto`, or the camera has not delivered a picture yet.
- `404`: no such camera in the loaded document, or no running plugin that asked for frames.
- `width` is 64 to 640; the height follows the camera. Without it the width of the manifest is used.
- The same address with `.jpg` instead of `.rgba` answers with a JPEG.

The plugin asks as often as it needs pictures. Bridge scales on the request, on the HTTP thread: Program never waits for it. A plugin SHOULD stay at or under 10 requests a second per camera.

The address is on the same server as Studio's endpoints and follows the same `Host` and `Origin` rules: a program on the same computer reads it without a header, a web page of another origin cannot.

## Microphone sound

When the manifest asks for audio, a plugin reads the samples of each microphone, for example to run a speech recogniser and to switch scenes by words.

```
GET {audioUrl}?from=<sample index>
```

- `200`: body: mono signed 16-bit little-endian samples at the rate of the manifest, without a gap, from the first sample Bridge still has whose index is `from` or more, up to the newest. Headers: `X-Moonbase-Sample-Rate`, `X-Moonbase-First-Sample` (the index of the first sample of the body) and `X-Moonbase-Next-Sample` (pass it as the next `from`).
- `204`: nothing at or after `from` yet. `X-Moonbase-Next-Sample` is there too.
- `404`: no such microphone in the loaded document or not one with an `audioUrl`, or no running plugin that asked for audio.
- Without `from` the answer is the newest 100 ms: the way to start.

A response ends; the plugin asks again. It SHOULD ask at most 20 times a second for one microphone.

**What is heard.** The mixer channel of the microphone, after its trim, effects, fader and mute, and before the pan and the sends: a muted microphone is silent, a channel that is not in the Program scene is heard all the same. A stereo channel is `(L + R) / 2`. A full-scale sample of the mix is 32768, louder ones are clipped. At 16000 Hz the sound is low-passed first (flat to 6 kHz, more than 40 dB down from 8.5 kHz).

**Against `levels`.** `levels` read `(L + R) / 2` after the pan, so the two differ by the pan law. For a mono channel in the centre `levels` is 3.0 dB **lower** than the sound, and 6.0 dB lower panned fully to one side. For a stereo channel in the centre they are the same. A channel is stereo when its device delivers two channels, and also when it has a compressor.

**Indices.** An index counts samples at the rate of the manifest on the mixer's clock, from the start of Bridge. All microphones count on that one clock: the same index is the same moment of the mix, so a plugin can line microphones up. Effects that delay a channel (a compressor by 6 ms, a limiter by up to 20 ms) delay its sound by as much, as they delay its meter.

**The history.** Bridge keeps the last 5 seconds of each microphone. A `from` older than that gets what is left, and `X-Moonbase-First-Sample` is above `from`: that is the gap. A response never has a hole in it: it ends before one, and the next one starts after it. A hole can appear whenever Bridge was too busy to copy a block; the mixer never waits for the plugin.

**When there is nothing.** Bridge copies sound only while a plugin that asked for it runs and a document is loaded, in every mode, `manual` too. It hears at most 8 microphones: the first 8 of the studio that have a mixer channel. While no Studio is connected and nothing is streamed or recorded, the mixer closes the microphones and the answer is `204`. The history of a microphone is dropped then, and when the plugin stops.

**A count that started again.** Indices start at 0 when Bridge starts. A `from` more than one second past the newest sample can only be from before that: Bridge answers with the newest 100 ms, and `X-Moonbase-First-Sample` is lower than `from`. A plugin that sees this starts over from `X-Moonbase-Next-Sample`.

The address follows the `Host` and `Origin` rules of the camera pictures. Like them it has no password: while such a plugin runs, every program on this computer can read the microphones from it.

A small example: [examples/director-plugin-audio-python](./examples/director-plugin-audio-python).

## What a plugin may assume, and what it may not

- Ids (`sceneId`, `personId`, camera ids, `channelId`) are stable while the document is loaded and come back unchanged in a later `stage`.
- Messages arrive in order. `stage`, `settings` and `state` are never dropped; `levels` are.
- Sound has no gap that its indices do not show. A plugin that asks at least every few seconds and passes `X-Moonbase-Next-Sample` on gets every sample Bridge copied, once.
- Nothing promises real time: a `cut` is executed when Bridge reads it, usually within a few milliseconds.
- A plugin runs with the rights of the operator's account. Bridge does not sandbox it. Install only plugins you trust.

## The contract with Studio (1.27)

The feature `director_plugins` says all of this works. `director` stays: `director.setMode`, `director.pause` and `director.state`.

| Frame | Body | Meaning |
| --- | --- | --- |
| `director.plugins.state` (event) | `{ dir, canOpenFolder, selected, plugins }` | Sent after the handshake and on every change |
| `director.plugins.rescan` (command) | `{}` | Read the folder again |
| `director.plugins.restart` (command) | `{}` | Start the plugin of the loaded document again. `invalid_state` when the document names none or it is not installed |
| `director.plugins.openFolder` (command) | `{}` | Open the directors folder in the file manager, where Bridge can (as `recording.openFolder`). `internal` with `details.reason` `folder_unavailable` when the folder cannot be opened |
| `director.cancelNext` (command) | `{ id }` | Cancel the announcement `id`. `ack` also when it is already gone |

`director.plugins.state`:

```json
{ "dir": "C:\\Users\\…\\directors",
  "canOpenFolder": true,
  "selected": { "id": "moonbase.podcast", "installed": true },
  "plugins": [
    { "id": "moonbase.podcast", "folder": "moonbase-podcast", "state": "running",
      "name": …, "description": …, "version": "1.0.0", "author": "MoonBase", "homepage": "https://…",
      "inputs": { "levels": true, "frames": { "width": 320 }, "audio": { "sampleRate": 16000 } },
      "fields": [ … ], "tools": [ … ], "reasons": { … }, "signals": { … } },
    { "id": null, "folder": "broken", "state": "invalid",
      "error": { "code": "manifest_invalid", "message": "tools[0].fields[1].min: expected a number" } }
  ] }
```

- `state`: `available` (valid, not running), `starting`, `running`, `failed` (with `error`), `invalid` (with `error`; only `folder` is certain), `unsupported` (no program for this machine).
- `canOpenFolder`: `director.plugins.openFolder` works on this machine (Bridge can open a folder in the file manager; it does not depend on recording). When `false` the command answers `not_supported`.
- `selected` is `null` when the document names no plugin or none is loaded; `installed: false` when it names a plugin that is not in the folder.
- `fields`, `tools`, `reasons` and `signals` are the manifest's, checked, so Studio can draw the form without reading files.

`director.state` gains two keys: `plugin` (the id of the running plugin, or `null`) and `next` (`{ id, sceneId, at, reason }` or `null`; `at` is the announced time of the cut as RFC 3339, or `null`). `scores[].contributions[].rule` carries the plugin's `tool`. `signals[].source` is the plugin id, `at` the time Bridge received the `status`, `ttlMs` 5000. `decision.reason.code` is the plugin's code, or `operator`. Without a running plugin `scores` and `signals` are empty and `director.setMode { auto }` is refused (`invalid_state`, `details.reason` `no_plugin`).

`capabilities.projectFormatVersions` gains `6`. A document of format 4 or 5 loads as before and has no director.

Gone from the contract: the package `face` of `director.modules.state` (the package `browser` stays), and the rule names, signal kinds and reason codes Bridge used to define.
