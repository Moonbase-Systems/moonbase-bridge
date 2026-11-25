# Studio ↔ Bridge contract

The types live in `bridge-contract`. `schema/` is generated from them (`just schema`) and is what Studio turns into TypeScript. This document is the conversation those types describe. The decisions are in [ADR-006](./decisions.md).

`CONTRACT_VERSION` is `1.0`. From this version the rules below are binding.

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

A frame is at most 16 MiB (`MAX_FRAME_BYTES`). The transport enforces the limit in stage 2.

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

`os` and `arch` are the strings from `std::env::consts` (`windows`, `linux`, `x86_64`, `aarch64`). `capabilities.devicePlatform` is `media_foundation`, `v4l2`, or `none`. `encoders` is empty until the encoder stage. `features` lists flags added in a minor version, for example `program_preview`.

`GET /health` returns `contract`, `bridgeVersion`, `os`, and `arch` (the `HealthResponse` type). It does not open a session. The HTTP server is stage 2.

## Reconnect

A new socket runs the same handshake. Bridge sends the snapshot on its own. Studio does not send a query to learn the current state.

`session.state` may include `revision`, the project revision Bridge has loaded. It is absent when nothing is loaded. Studio compares that number with its document and sends `session.load` when they differ.

Losing the socket does not stop the program or RTMP. That behavior is the transport's (stage 2). The snapshot is how Studio catches up.

## Commands

Studio to Bridge. Each row is one `type`. The payload is the object inside `payload`.

| `type` | Payload | Notes |
| --- | --- | --- |
| `hello` | `{ contract, client: { name, version } }` | First command. Studio sends `name: "studio"`. |
| `session.load` | `{ revision, project }` | Whole project file. `project` is a JSON object with a numeric `formatVersion`. The number is not interpreted until stage 4. |
| `project.update` | `{ revision, baseRevision, project }` | Whole document after a committed edit. Undo does not travel. `baseRevision` must be the revision Bridge has loaded, or the answer is `revision_conflict` and Studio sends `session.load`. |
| `program.setScene` | `{ sceneId }` | Switch Program. Does not drop RTMP. |
| `stream.start` | `{}` | Start the program and the publication. Stream settings come from the loaded document (stage 6). |
| `stream.stop` | `{}` | Stop the program. The loaded project stays. |
| `stream.pause` | `{}` | Disconnect RTMP. The process and the project stay. |
| `stream.resume` | `{}` | Publish again after pause, or retry after an RTMP error. |
| `devices.list` | `{ kinds? }` | `ack`, then a `devices.changed` event. Omitted `kinds` means every kind. |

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
| `invalid_project` | `project` is not an object with a numeric `formatVersion`. |
| `not_supported` | The command is known, but this Bridge does not implement it yet. |
| `internal` | Bridge failed for another reason. |

## Events

Bridge to Studio. No `id`.

| `type` | Payload |
| --- | --- |
| `bridge.hello` | `{ contract, bridgeVersion, os, arch, capabilities }` |
| `session.state` | `{ state, revision?, error? }` |
| `rtmp.state` | `{ state, since, error? }` |
| `devices.changed` | `{ devices }` |
| `runtime.stats` | `{ at, fps, bitrateKbps, speed, droppedFrames, cpuPercent, memoryBytes }` |
| `source.error` | `{ sourceId, elementId?, code, message }` |
| `source.recovered` | `{ sourceId }` |

`since` and `at` are RFC 3339 strings.

`Device` is `{ id, kind, name, isDefault }`. `kind` is `camera`, `audio_input`, `audio_output`, or `display`. `devices.changed` replaces the previous list.

`runtime.stats` is one sample. Every measurement is present. A missing sample is `null`, not `0` and not an omitted field. `source.error` does not stop the rest of the program. Its `code` is a short string, not an `ErrorCode`.

## States

Session and RTMP are separate machines. A session error does not change RTMP. An RTMP error does not change the session. A command rejected with `invalid_state` changes neither. Stage 5 implements the table. This stage only records it.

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

`stream.pause`, `stream.resume`, and `program.setScene` do not change the session. `program.setScene` is valid in `ready` and `running`. `project.update` is valid in `ready` and `running` and does not change the session. `session.load` is not valid in `running` or `stopping`. `devices.list` is valid in every session state after `hello`.

RTMP:

| From | Cause | To |
| --- | --- | --- |
| `idle` | `stream.start` | `connecting` |
| `connecting` | publication is up | `live` |
| `connecting` | publication failed | `error` |
| `live` | `stream.pause` | `paused` |
| `live` | `stream.stop` | `idle` |
| `paused` | `stream.resume` | `connecting` |
| `paused` | `stream.stop` | `idle` |
| `error` | `stream.resume` | `connecting` |
| `error` | `stream.stop` | `idle` |

`stream.start` moves the session from `ready` to `running` and RTMP from `idle` to `connecting` together. A later RTMP failure leaves the session in `running`.
