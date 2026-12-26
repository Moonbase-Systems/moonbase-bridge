# A simulated studio (`--simulate-studio`)

Bridge can offer the cameras and microphones of a recorded studio as devices. A project uses them like real ones, so the whole path (Studio, Bridge, director plugin, Program) runs without hardware. Nothing but the three device modules knows that they play files.

```
moonbase-bridge --simulate-studio <pack folder>
```

or `MOONBASE_BRIDGE_SIMULATE_STUDIO=<pack folder>`.

With it:

- `devices.changed` lists the cameras and microphones of the pack after the real ones.
- `bridge.hello` has the feature `simulated_studio` ([contract.md](./contract.md)).
- On a machine without a sound system (WSL without PipeWire) Bridge still has `audio_mix` and `director`: the mixer runs on its own clock and needs no output. `audio_monitor` and `system_audio` stay off there.
- `ffmpeg` is needed to play the cameras. Bridge looks for it as for video sources (`--ffmpeg`, then beside the program, then `PATH`).
- A pack that is not valid stops Bridge at its start with the reason in the log and on the console. Bridge never runs with half a studio.

## The pack

A folder with `symulacja.json` and the files it names. Other tools can write packs; this is all Bridge reads. Unknown keys are ignored, so a pack may also describe its people, shots and source.

```json
{
  "schema": 1,
  "durationSeconds": 180,
  "fps": 25,
  "cameras": [
    { "file": "kamery/zblizenie-1.mp4", "width": 768, "height": 576 }
  ],
  "microphones": [
    { "file": "mikrofony/mikrofon-1.wav" }
  ]
}
```

| Key | Rule |
| --- | --- |
| `schema` | `1` |
| `durationSeconds` | Length of the loop: above 0, at most 86400. Kept to the millisecond |
| `fps` | Whole number, 1 to 120, for every camera |
| `cameras`, `microphones` | Arrays of at most 32 entries each. Both MUST be present; one may be empty |
| `*.file` | Path inside the pack with `/`, without `..`. The file MUST exist. No file twice |
| `cameras[].width`, `height` | Even, 16 to 4096: the size of the pictures Bridge delivers. A file of another size is scaled |

`symulacja.json` is UTF-8 (a byte order mark is accepted), at most 1 MiB.

A camera file is any video `ffmpeg` decodes; its sound is ignored. Frame `n` of the timeline is the picture at `n / fps` seconds of the file. A key frame about every second keeps opening quick. A file shorter than the pack holds its last picture until the loop starts again; a longer one is cut.

A microphone file is a WAV file of 16 bit PCM at 48 000 Hz, mono or stereo. A shorter file is silent for the rest of the loop.

The files SHOULD start at the same moment of the recording: Bridge aligns them by their first sample and frame and cannot find an offset between them.

## Device ids

The id of a device is `sim:` and the path exactly as `symulacja.json` writes it, so a project can be generated for a pack without asking Bridge:

| File in the pack | Device id | Name shown |
| --- | --- | --- |
| `kamery/zblizenie-1.mp4` | `sim:kamery/zblizenie-1.mp4` | `Symulacja: zblizenie-1` |
| `mikrofony/mikrofon-1.wav` | `sim:mikrofony/mikrofon-1.wav` | `Symulacja: mikrofon-1` |

A camera reports one mode, the size of its entry at `fps`. It delivers that mode whatever the project asks for.

## The shared timeline

The timeline starts when Bridge reads the pack. Every device shows the same position: the time since then, modulo `durationSeconds`, on the clock that stamps captured frames. A device that opens late, or opens again, joins at the current position, so cameras and microphones stay together however they are opened. All of them wrap at the same moment.

A camera is one `ffmpeg` process while it is open. The decoder of the next loop starts 3 s before the end, so the wrap has no gap. A picture more than one frame late is dropped. A microphone writes packets of 10 ms as their time passes.

Measured in the integration test (`crates/bridge-encoder/tests/simulated_studio.rs`, two cameras and two microphones opened at different times, two loops, Linux in WSL): the content of every picture matched its time stamp, pictures arrived at most 28 ms after it, and picture and sound were at most 7 ms apart.

## Limits

- The devices are not real ones: no capture formats to choose, no unplugging, no drift between devices, no capture delay. A trial with a simulation says nothing about those.
- Each open camera costs one decoder process. Seven cameras of 768x576 take well under one core.
- The director plugin gets pictures of at most 6 cameras, as with real ones ([director-plugins.md](./director-plugins.md)). A pack with 7 cameras shows the 7th on Program, but the plugin never sees its picture.
- The pack is read at start. A change of it needs a restart of Bridge.

## Running it

Linux (also WSL):

```
just simulate /path/to/pack
just simulate /path/to/pack --simulate-output
```

On a machine without a GPU Bridge draws Program on the processor (lavapipe).

Windows, from WSL (not tried yet):

```
just run-win --simulate-studio "$(wslpath -w /path/to/pack)"
```

The pack path MUST be one Windows can read. A path under `\\wsl.localhost` works but reads slowly; a copy on a Windows drive is better. `ffmpeg.exe` is put beside the program by `run-win`.

## Checking the director with it

```
just simulation-check /path/to/pack --plugin /path/to/plugin-folder --out /path/to/report
```

Linux only. It builds a release Bridge, starts it on its own port (9573) with its own data folders, copies the plugin, loads a project made from the pack (one scene for each camera and one scene without cameras that the director may not use), turns the automatic on for `--seconds` (180), and prints: the cuts with their reasons, how often Program showed the person who spoke according to the WAV files, the alignment of pictures and sound, the rate of the Program preview (it watches it as Studio does, so Program is drawn) and the CPU time of Bridge, the decoders and the plugin. It saves camera and Program pictures into `--out`. `--width` and `--height` set the size of Program (1920x1080). `--set speaker.thresholdDb=-30` changes a setting of the plugin in the project. It reads `people`, `cameras[].shot`, `cameras[].people` and `microphones[].person` of the pack, which Bridge itself does not need.
