# Task runner. `just` lists the recipes.

default:
    @just --list

# Check formatting, lints, TOML and spelling (what CI runs)
lint:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    taplo fmt --check
    typos
    node tools/notices.mjs --check
    node --test tools/*.test.mjs

# Fix what the linters can fix
lint-fix:
    cargo fmt --all
    cargo clippy --workspace --all-targets --fix --allow-dirty --allow-staged
    taplo fmt
    typos --write-changes

# Run unit and doc tests
test:
    cargo nextest run --workspace --locked
    cargo test --workspace --doc --locked

browser_engine_dir := justfile_directory() + "/target/browser-engine"

# Install the browser engine of Linux into target/browser-engine, as Bridge does it: 340 MB once, every file checked
[linux]
fetch-browser-engine:
    MOONBASE_KEEP_DIR="{{ browser_engine_dir }}" cargo nextest run --locked -p bridge-modules --run-ignored only \
        -E 'test(the_browser_engine_downloads)'

# Run the tests of browser sources on Linux with the real engine: pictures, reloads, failures, and every rule for a page. Nothing opens a window
[linux]
test-browser *args: fetch-browser-engine
    cargo build --locked -p moonbase-bridge-browser
    MOONBASE_BROWSER_ENGINE="$(echo {{ browser_engine_dir }}/browser/*)" \
        cargo nextest run --locked -p bridge-platform --run-ignored only -E 'test(/linux::browser_(rules_)?tests::/)' {{ args }}

# Check web pages with a real Bridge on Linux from the outside: without the engine, the picture on Program, a killed helper, the processes and logs left behind, CPU and memory. `--install` downloads the engine into the running Bridge. Nothing opens a window
[linux]
check-browser-linux *args: fetch-browser-engine
    cargo build --locked -p moonbase-bridge -p moonbase-bridge-browser
    node tools/browser-linux.mjs {{ args }}

# Check licenses, advisories, bans and sources
deny:
    cargo deny --locked check

# Write THIRD-PARTY-NOTICES.txt (needs cargo-about 0.9.3: cargo install --locked cargo-about --version 0.9.3 --features cli)
notices:
    cargo fetch --locked
    node tools/notices.mjs

# Look for, add or withdraw a browser engine of Linux: `newest`, `add [version]`, `withdraw <version>`.
browser-engine *args:
    node tools/browser-engine.mjs {{ args }}

# Sign the merged list of browser engines and publish it. Needs the key of the project's owner.
publish-browser-engines *args:
    node tools/browser-engine.mjs publish {{ args }}

# Write schema/*.json from the bridge-contract types
schema:
    UPDATE_SCHEMA=1 cargo nextest run -p bridge-contract -E 'test(schema)'

# Publish the test pattern with the real ffmpeg to local MediaMTX and check it with ffprobe
e2e-rtmp: _rtmp-ready
    cargo nextest run -p bridge-encoder --test e2e --run-ignored only --no-capture

# Regenerate the project fixtures from the sibling moonbase-studio-web checkout
project-fixtures:
    pnpm --dir ../moonbase-studio-web bridge:fixtures

# Build the release binary
build:
    cargo build --release --locked -p moonbase-bridge

# Build the Linux package of this computer's architecture (x64 or arm64) in target/package. Give Studio's origin; without it the package is -dev. It needs the newest glibc Ubuntu 24.04 has, or older (checked)
[linux]
package-linux origins="":
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ -n "{{ origins }}" ]]; then
        node tools/package-linux.mjs --check-origins "{{ origins }}"
        export MOONBASE_BRIDGE_DEFAULT_ORIGINS="{{ origins }}"
    else
        unset MOONBASE_BRIDGE_DEFAULT_ORIGINS
    fi
    target="$(uname -m)-unknown-linux-gnu"
    # The remaps keep the paths of this computer out of the program.
    rustflags="CARGO_TARGET_$(echo "${target}" | tr 'a-z-' 'A-Z_')_RUSTFLAGS"
    export "${rustflags}=--remap-path-prefix=${HOME}=/build --remap-path-prefix=${PWD}=/src"
    cargo build --release --locked -p moonbase-bridge --target "${target}"
    helper=()
    if [[ "${target}" == x86_64-* ]]; then
        # Shows web pages. Its engine is not part of the build or the package: Bridge downloads it.
        cargo build --release --locked -p moonbase-bridge-browser --target "${target}"
        helper=(--helper "target/${target}/release/moonbase-bridge-browser")
    fi
    node tools/package-linux.mjs --exe "target/${target}/release/moonbase-bridge" "${helper[@]}" --origins "{{ origins }}" --out target/package

# Install the newest Linux package of this architecture into a temporary HOME, start Bridge, upgrade and remove it. Give the origins it was built with
[linux]
smoke-linux origins="":
    #!/usr/bin/env bash
    set -euo pipefail
    arch="$(uname -m | sed 's/x86_64/x64/; s/aarch64/arm64/')"
    tar="$(ls -t target/package/*-linux-"${arch}"*.tar.gz | head -1)"
    node tools/smoke-linux.mjs "${tar}" --origins "{{ origins }}"

# Run Bridge locally with debug logs
run *args:
    cargo run -p moonbase-bridge -- --log-filter debug {{ args }}

# Run every git hook against all files
hooks:
    prek run --all-files

# --- Linux desktop ------------------------------------------------------------
# These run on a real Linux machine: WSL has no camera and no screen cast portal.

# Linux: open a camera, print its formats and the real frame rate, and save the last frame as camera.png
[linux]
camera-linux camera="0" seconds="15" width="1920" height="1080" fps="30":
    cargo run -p bridge-platform --example camera -- {{ camera }} {{ seconds }} {{ width }} {{ height }} {{ fps }}

# Pick a screen or a window in the system's dialog, capture it twice (the second time without a dialog), and save screen.png
[linux]
screen-linux target="display" seconds="10":
    cargo run -p bridge-platform --example pick -- {{ target }} {{ seconds }}

# --- Windows from WSL ---------------------------------------------------------
# WSL cannot see cameras, screens or WASAPI devices. These recipes cross-compile
# with cargo-xwin and start the .exe through WSL interop, so Bridge runs as a
# real Windows process. Studio in a Windows browser reaches it on 127.0.0.1.

win_target := "x86_64-pc-windows-msvc"
win_exe := "target/" + win_target + "/debug/moonbase-bridge.exe"

# The cargo-xwin recipes need clang for the C code of `ring` (see README).
# cargo-xwin defaults the runner to wine. WSL can start .exe files directly.
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER := "env"

# Build the Windows debug binary (needs clang for the C code of `ring`; see README)
[linux]
build-win:
    cargo xwin build --target {{ win_target }} -p moonbase-bridge

# Build the Windows release binary
[linux]
build-win-release:
    cargo xwin build --release --locked --target {{ win_target }} -p moonbase-bridge

# Build the Windows x64 package in target/package. Give Studio's origin; without it the package is -dev
[linux]
package-win origins="": fetch-ffmpeg-win
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ -n "{{ origins }}" ]]; then
        node tools/package-win.mjs --check-origins "{{ origins }}"
        export MOONBASE_BRIDGE_DEFAULT_ORIGINS="{{ origins }}"
    else
        unset MOONBASE_BRIDGE_DEFAULT_ORIGINS
    fi
    # Static CRT: a clean Windows has no VCRUNTIME140.dll. The remap keeps home paths out of the exe.
    export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C target-feature=+crt-static --remap-path-prefix=${HOME}=/build"
    just build-win-release
    just assemble-win "target/{{ win_target }}/release/moonbase-bridge.exe" "{{ origins }}"

# Pack an already built moonbase-bridge.exe and check the package
[linux]
assemble-win exe origins="":
    node tools/package-win.mjs --exe "{{ exe }}" --ffmpeg-dir "{{ ffmpeg_win_dir }}" --origins "{{ origins }}" --out target/package

# Build the Windows installer (setup.exe, NSIS, per-user) in target/package from the newest zip there, so run package-win first. Give the origins the package was built with. Needs: sudo apt-get install -y nsis=3.09-4ubuntu1 7zip
[linux]
installer-win origins="":
    node tools/installer-win.mjs --origins "{{ origins }}" --out target/package

# Build the check variant of the installer, install it on Windows into a test folder and check it (files, shortcuts, upgrade, uninstall). Needs the zip from package-win and nsis and 7zip as for installer-win. Uses ports 9773 and 9873 and touches only %LOCALAPPDATA%/Moonbase/Bridge/installer-check
[linux]
installer-check-win origins="":
    #!/usr/bin/env bash
    set -euo pipefail
    node tools/installer-win.mjs --origins "{{ origins }}" --out target/package --check-identity
    local_app_data="$(cd /mnt/c && cmd.exe /c 'echo %LOCALAPPDATA%' | tr -d '\r')"
    dir="$(wslpath "${local_app_data}")/Moonbase/Bridge/installer-check/run"
    rm -rf "${dir}"
    mkdir -p "${dir}"
    setup="$(ls -t target/package/installer-check/*-setup.exe | head -1)"
    cp "${setup}" tools/installer-check-win.mjs tools/package-common.mjs "${dir}/"
    cd "${dir}" && node.exe installer-check-win.mjs "$(basename "${setup}")" --origins "{{ origins }}"

# Start the newest package in target/package on Windows and check that it answers. Give the origins it was built with
[linux]
smoke-win origins="":
    #!/usr/bin/env bash
    set -euo pipefail
    zip="$(ls -t target/package/*.zip | head -1)"
    local_app_data="$(cd /mnt/c && cmd.exe /c 'echo %LOCALAPPDATA%' | tr -d '\r')"
    dir="$(wslpath "${local_app_data}")/Moonbase/Bridge/package-check"
    rm -rf "${dir}"
    mkdir -p "${dir}"
    unzip -q "${zip}" -d "${dir}"
    cp tools/smoke-win.mjs "${dir}/"
    folder="$(basename "${zip}" .zip)"
    cd "${dir}" && node.exe smoke-win.mjs "${folder}" --origins "{{ origins }}"

# Run Bridge on Windows with debug logs (stops a leftover instance first)
[linux]
run-win *args: stop-win build-win win-ffmpeg-beside
    #!/usr/bin/env bash
    set -euo pipefail
    dir="$(just _win-dir)"
    cp {{ win_exe }} target/{{ win_target }}/debug/ffmpeg.exe "$dir/"
    cd "$dir" && ./moonbase-bridge.exe --log-filter debug {{ args }}

# A folder on the Windows drive to run .exe files from. Windows refuses cameras to a program
# started from \\wsl.localhost, because camera consent is kept per program path.
[linux]
_win-dir:
    #!/usr/bin/env bash
    set -euo pipefail
    local_app_data="$(cd /mnt/c && cmd.exe /c 'echo %LOCALAPPDATA%' | tr -d '\r')"
    dir="$(wslpath "$local_app_data")/Moonbase/Bridge/dev"
    mkdir -p "$dir"
    echo "$dir"

# Rebuild and restart Bridge on Windows on every change in crates/
[linux]
watch-win *args:
    watchexec --restart --watch crates --watch Cargo.toml --exts rs,toml -- just run-win {{ args }}

# Print the displays, cameras and audio devices Windows reports, and every change (plug a camera in)
[linux]
devices-win:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo xwin build --target {{ win_target }} -p bridge-platform --example devices
    dir="$(just _win-dir)"
    cp target/{{ win_target }}/debug/examples/devices.exe "$dir/"
    cd "$dir" && ./devices.exe

# Open a camera, print its formats and the real frame rate, and save the last frame as camera.png
[linux]
camera-win camera="0" seconds="15" width="1920" height="1080" fps="30":
    #!/usr/bin/env bash
    set -euo pipefail
    cargo xwin build --target {{ win_target }} -p bridge-platform --example camera
    dir="$(just _win-dir)"
    cp target/{{ win_target }}/debug/examples/camera.exe "$dir/"
    (cd "$dir" && ./camera.exe {{ camera }} {{ seconds }} {{ width }} {{ height }} {{ fps }})
    if [ -f "$dir/camera.png" ]; then mv "$dir/camera.png" camera.png; fi

# List the audio inputs. With the number of one, also record it to audio.wav and print its drift against QPC and the packet spacing
[linux]
audio-win input="" seconds="30":
    #!/usr/bin/env bash
    set -euo pipefail
    cargo xwin build --target {{ win_target }} -p bridge-platform --example audio
    dir="$(just _win-dir)"
    cp target/{{ win_target }}/debug/examples/audio.exe "$dir/"
    if [ -z "{{ input }}" ]; then
        (cd "$dir" && ./audio.exe)
    else
        rm -f "$dir/audio.wav"
        (cd "$dir" && ./audio.exe {{ input }} {{ seconds }})
        if [ -f "$dir/audio.wav" ]; then mv "$dir/audio.wav" audio.wav; fi
    fi

# Play a 1 kHz tone at -50 dBFS through the real mixer on the default output, record it back with a loopback, and check delay, drift and gaps (H). No microphone is opened and nothing is written
[linux]
monitor-win seconds="60":
    #!/usr/bin/env bash
    set -euo pipefail
    cargo xwin build --target {{ win_target }} -p bridge-audio --example monitor
    dir="$(just _win-dir)"
    cp target/{{ win_target }}/debug/examples/monitor.exe "$dir/"
    cd "$dir" && ./monitor.exe {{ seconds }}

# Play a 1 kHz tone at -50 dBFS on the default output and capture it with process loopback (this process, all but this process) and endpoint loopback (I). No microphone is opened and nothing is written
[linux]
loopback-win:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo xwin build --target {{ win_target }} -p bridge-platform --example loopback
    dir="$(just _win-dir)"
    cp target/{{ win_target }}/debug/examples/loopback.exe "$dir/"
    cd "$dir" && ./loopback.exe

# Capture the main display for a few seconds and save the last frame as capture.png
[linux]
capture-win seconds="3":
    cargo xwin build --target {{ win_target }} -p bridge-platform --example capture
    ./target/{{ win_target }}/debug/examples/capture.exe {{ seconds }} capture.png

# List windows, capture one (by its number in the list) and print status and size changes; saves window.png
[linux]
window-win window="0" seconds="30":
    cargo xwin build --target {{ win_target }} -p bridge-platform --example window
    ./target/{{ win_target }}/debug/examples/window.exe {{ window }} {{ seconds }}

# GPU capture proof of concept: share a D3D11 texture with wgpu (D2). Pass criteria in docs/stage-8-devices.md
[linux]
gpu-share-win seconds="600" size="4k":
    cargo xwin build --target {{ win_target }} -p bridge-render --example gpu-share
    ./target/{{ win_target }}/debug/examples/gpu-share.exe {{ seconds }} {{ size }}

# Watch one display for 3 minutes while you disconnect and reconnect it
[linux]
unplug-win display="":
    cargo xwin build --target {{ win_target }} -p bridge-platform --example watch
    ./target/{{ win_target }}/debug/examples/watch.exe {{ display }}

# Cost of the memory path (copy, map, upload) at one frame size
[linux]
readback-win width="3840" height="2160":
    cargo xwin build --target {{ win_target }} -p bridge-render --example readback
    ./target/{{ win_target }}/debug/examples/readback.exe {{ width }} {{ height }}

# Draw the main display through the renderer on the GPU path and through memory, and compare
[linux]
screen-win seconds="5":
    cargo xwin build --target {{ win_target }} -p bridge-render --example screen
    ./target/{{ win_target }}/debug/examples/screen.exe {{ seconds }} screen

# Play 500 ms fades between two scenes through the Program loop and measure them; exits non-zero when
# a limit is missed (pass criteria in docs/stage-10-transitions.md). Needs a GPU, so it runs on Windows.
# Arguments: seconds (10, one switch a second), size (1080p; 720p, 1080p, 4k or WIDTHxHEIGHT), fps (60).
[linux]
transition-win seconds="10" size="1080p" fps="60":
    cargo xwin build --release --target {{ win_target }} -p bridge-render --example transition
    ./target/{{ win_target }}/release/examples/transition.exe {{ seconds }} {{ size }} {{ fps }}

# Run the tests as Windows binaries
[linux]
test-win:
    cargo xwin test --target {{ win_target }} --workspace

# Clippy for the Windows crates, as CI would run it
[linux]
lint-win:
    cargo xwin clippy --target {{ win_target }} -p bridge-platform -p bridge-audio -p bridge-encoder -p bridge-tray -p bridge-director -p moonbase-bridge --all-targets -- -D warnings

# Show the real tray icon in each state for a few seconds (ignored test, needs a desktop)
[linux]
tray-win:
    cargo xwin test --target {{ win_target }} -p bridge-tray -- --ignored --nocapture visible_icon

# Remove the D3D12 device in the middle of a stream and check the stream has no gap (D12)
[linux]
recovery-win:
    cargo xwin test --target {{ win_target }} -p bridge-encoder --test recovery -- --include-ignored --nocapture --test-threads 1

# FFmpeg for Windows: a pinned BtbN GPL build (ADR-003), checked by SHA-256.
# Autobuild tags are pruned upstream after a while; bump all values together.
ffmpeg_win_tag := "autobuild-2026-12-03-12-48"
ffmpeg_win_name := "ffmpeg-n8.1.4-win64-gpl-8.1"
ffmpeg_win_sha256 := "c20a76695d3f14e1a2fb5923782522d58ebda1937ec97c077ae39a5b388aa517"
ffmpeg_win_exe_sha256 := "3bd364dd830beeeb8e3f296ef67103af0caa47f4769d432ad518280095216d4e"
ffmpeg_win_license_sha256 := "8ceb4b9ee5adedde47b31e975c1d90c73ad27b6b165a1dcd80c7c545eb65b903"
ffmpeg_win_build_commit := "451e14d68f79cb7aa7916ff7f50961fc306ffb1f"
ffmpeg_win_source_commit := "b591b1fc0f69af869a2462963b96ef8aeeb456b6"
ffmpeg_win_dir := "target/ffmpeg/win64"

# Download the pinned ffmpeg.exe into target/ffmpeg/win64
[linux]
fetch-ffmpeg-win:
    #!/usr/bin/env bash
    set -euo pipefail
    dir="{{ ffmpeg_win_dir }}"
    if [[ -f "${dir}/ffmpeg.exe" ]]; then
        echo "ffmpeg.exe is already in ${dir}"
        exit 0
    fi
    mkdir -p "${dir}" target/ffmpeg/download
    zip="target/ffmpeg/download/{{ ffmpeg_win_name }}.zip"
    # FFMPEG_WIN_URL points to a mirror of the pinned zip. The SHA-256 check below still decides.
    curl -fL --retry 3 -o "${zip}" \
        "${FFMPEG_WIN_URL:-https://github.com/BtbN/FFmpeg-Builds/releases/download/{{ ffmpeg_win_tag }}/{{ ffmpeg_win_name }}.zip}"
    echo "{{ ffmpeg_win_sha256 }}  ${zip}" | sha256sum -c -
    unzip -o -j "${zip}" "{{ ffmpeg_win_name }}/bin/ffmpeg.exe" "{{ ffmpeg_win_name }}/LICENSE.txt" -d "${dir}"
    rm "${zip}"
    echo "ffmpeg.exe in ${dir}"

# Put ffmpeg.exe next to the Windows debug binary, where Bridge looks first
[linux]
[private]
win-ffmpeg-beside: fetch-ffmpeg-win
    cp -u {{ ffmpeg_win_dir }}/ffmpeg.exe target/{{ win_target }}/debug/

# Check audio files, overlay sounds, and picture against sound on a live stream (J, K). Starts its own Bridge on port 9573 in
# %LOCALAPPDATA%/Moonbase/Bridge/av-check and stops only that one. Needs MediaMTX (`just rtmp-up`)
# and the Windows Node. The RTMP address is the WSL one; pass `--rtmp rtmp://host:1935/live` to change it.
# Arguments: case names (file, file-missing, overlay, overlay-policy, routing, ffmpeg-killed, sync,
# sync-effects, sync-offset, fade run without names, in about 11 minutes; sync-long only by name; the
# sync cases start Bridge with `--av-sync-test`; `fade` needs the feature scene_transitions and
# says FAIL when Bridge does not advertise it), `--minutes N` for `file`, `sync-long` and `record-long`
# (3 or more), `--fps N` for the sync and record cases, `--size WxH` for `sync-long`, `record-long` and
# the record cases.
# The recordings of step R10 (record, record-stream, record-rtmp-killed, record-killed,
# record-bridge-killed, record-profile) run without names too, in about 5 more minutes, into a
# `recordings` folder beside the script; each says FAIL when Bridge does not advertise `recording`.
# The benchmark of the wizard (bench, bench-preempt, bench-refuse) runs without names too, in about a
# minute with one encoder, and prints its numbers; each says FAIL when Bridge does not advertise `benchmark`.
# The sound of video layers (video-sound, video-sound-fps (60 fps without `--fps`), video-sound-idle (nothing streamed: the film's meters), video-sound-uneven, video-sound-hidden, video-sound-scene,
# video-sound-twice, video-sound-mixer, video-sound-off) runs without names too, in about 11 minutes; each
# says FAIL when Bridge does not advertise `visual_audio`. `--monitor` lets Bridge play its monitor (on the PC's default output; for `video-sound-idle`).
# `media.control` (media-control, media-control-click, media-control-hold) runs without names too, in about 4 minutes; each says FAIL when Bridge does not advertise `media_control`.
# `browser` (a web page on Program and on RTMP, a reload on return and a killed page process;
# `--mutation opaque-page` must make it fail) says FAIL when Bridge does not advertise `browser_source`.
# `video-sound-long` only by name:
#   just av-check-win video-sound-long --minutes 120 --fps 30 --size 1920x1080
# `record-long` only by name. CPU, speed and GB per hour of the recorder at 1080p:
#   just av-check-win record --size 1920x1080 --fps 30   (and --fps 60)
# The two-hour soak: just av-check-win sync-long --minutes 120 --fps 30 --size 1920x1080
# With a recording as well: just av-check-win record-long --minutes 120 --fps 30 --size 1920x1080
[linux]
av-check-win *args: build-win win-ffmpeg-beside
    #!/usr/bin/env bash
    set -euo pipefail
    local_app_data="$(cd /mnt/c && cmd.exe /c 'echo %LOCALAPPDATA%' | tr -d '\r')"
    dir="$(wslpath "$local_app_data")/Moonbase/Bridge/av-check"
    mkdir -p "$dir"
    cp {{ win_exe }} target/{{ win_target }}/debug/ffmpeg.exe tools/av-check.mjs tools/linux-processes.mjs tools/video-sound.mjs tools/recording-checks.mjs tools/browser-check.mjs \
        crates/bridge-project/tests/fixtures/studio/elements-all.json "$dir/"
    wsl_ip="$(ip -4 -o addr show eth0 | awk '{print $4}' | cut -d/ -f1)"
    cd "$dir" && node.exe av-check.mjs --rtmp "rtmp://${wsl_ip}:1935/live" {{ args }}

# The same check on this Linux computer, with the ffmpeg of the system: `just av-check-linux record sync`. It needs an RTMP server (`just rtmp-up`) and a quiet computer, and it uses port 9573
[linux]
av-check-linux *args:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --release --locked -p moonbase-bridge
    dir=target/av-check
    mkdir -p "$dir"
    cp target/release/moonbase-bridge tools/av-check.mjs tools/linux-processes.mjs tools/video-sound.mjs tools/recording-checks.mjs tools/browser-check.mjs \
        crates/bridge-project/tests/fixtures/studio/elements-all.json "$dir/"
    ln -sf "$(command -v ffmpeg)" "$dir/ffmpeg"
    # The `browser` case needs the engine from `just fetch-browser-engine`. Without it the case fails.
    if [ "$(uname -m)" = x86_64 ]; then
        cargo build --release --locked -p moonbase-bridge-browser
        cp target/release/moonbase-bridge-browser "$dir/"
    fi
    if [ -d {{ browser_engine_dir }}/browser ]; then
        export MOONBASE_BRIDGE_MODULES_DIR="${MOONBASE_BRIDGE_MODULES_DIR:-$(realpath {{ browser_engine_dir }})}"
    fi
    cd "$dir" && node av-check.mjs --rtmp "${MOONBASE_BRIDGE_CHECK_RTMP:-rtmp://127.0.0.1:1935/live}" {{ args }}

# Kill a Bridge process left running on Windows
[linux]
stop-win:
    -taskkill.exe /IM moonbase-bridge.exe /F > /dev/null 2>&1

# Follow today's Windows log file
[linux]
logs-win:
    powershell.exe -NoProfile -Command '$f = Get-ChildItem "$env:LOCALAPPDATA\Moonbase\Bridge\logs" | Sort-Object LastWriteTime | Select-Object -Last 1; Get-Content -Wait -Tail 50 $f.FullName'

# --- Local RTMP (MediaMTX) ----------------------------------------------------
# Ingest for Bridge / FFmpeg tests. See docs/rtmp-dev.md.

rtmp_compose := "compose.rtmp.yaml"
rtmp_path := "live/moonbase"
rtmp_url := "rtmp://127.0.0.1:1935/" + rtmp_path
rtmp_hls := "http://127.0.0.1:8888/" + rtmp_path + "/index.m3u8"
rtmp_dev_dir := justfile_directory() + "/.rtmp-dev"
rtmp_conf := justfile_directory() + "/mediamtx.yml"
mediamtx_version := "v1.11.3"

# Resolve `docker` on Linux or through Docker Desktop on WSL2
[private]
rtmp-docker +cmd:
    #!/usr/bin/env bash
    set -euo pipefail
    win_docker="/mnt/c/Program Files/Docker/Docker/resources/bin/docker.exe"
    if [[ -x "${win_docker}" ]] && "${win_docker}" version >/dev/null 2>&1; then
        DOCKER="${win_docker}"
    elif command -v docker >/dev/null 2>&1 && docker version >/dev/null 2>&1; then
        DOCKER=docker
    else
        echo "Brak działającego Dockera. Uruchom Docker Desktop i włącz WSL integration." >&2
        exit 1
    fi
    cd "{{ justfile_directory() }}" && "$DOCKER" {{ cmd }}

# Stop the native MediaMTX process if it is running
[private]
rtmp-stop-native:
    #!/usr/bin/env bash
    set -euo pipefail
    pidfile="{{ rtmp_dev_dir }}/mediamtx.pid"
    if [[ -f "${pidfile}" ]]; then
        pid="$(cat "${pidfile}")"
        if kill -0 "${pid}" 2>/dev/null; then
            kill "${pid}" || true
        fi
        rm -f "${pidfile}"
    fi

# Start MediaMTX only when nothing answers on port 1935. `rtmp-up` makes the container again, which
# cuts every stream that runs.
_rtmp-ready:
    #!/usr/bin/env bash
    set -euo pipefail
    if timeout 2 bash -c '</dev/tcp/127.0.0.1/1935' 2>/dev/null; then
        echo "Using the RTMP server on port 1935"
    else
        just rtmp-up
    fi

# Start MediaMTX: Docker when available, otherwise a local binary
rtmp-up:
    #!/usr/bin/env bash
    set -euo pipefail
    if just rtmp-docker version >/dev/null 2>&1; then
        just rtmp-stop-native
        just rtmp-docker compose -f {{ rtmp_compose }} up -d --force-recreate
    else
        just rtmp-docker compose -f {{ rtmp_compose }} down 2>/dev/null || true
        echo "Docker niedostępny — uruchamiam MediaMTX z binarki (.rtmp-dev)…" >&2
        just rtmp-stop-native
        just rtmp-up-native
    fi
    just rtmp-print-urls

# Print publish / play URLs (WSL vs Windows — WSL2 ma inny address IP niż Windows)
rtmp-print-urls:
    #!/usr/bin/env bash
    set -euo pipefail
    wsl_ip="$(ip -4 -o addr show eth0 2>/dev/null | awk '{print $4}' | cut -d/ -f1)"
    if [[ -z "${wsl_ip}" ]]; then
        wsl_ip="$(hostname -I 2>/dev/null | awk '{print $1}')"
    fi
    path="{{ rtmp_path }}"
    echo "WSL — publikuj i odtwarzaj stąd (ffmpeg/ffplay w WSL):"
    echo "  RTMP  rtmp://127.0.0.1:1935/${path}"
    echo "  HLS   http://127.0.0.1:8888/${path}/index.m3u8"
    echo ""
    if [[ -n "${wsl_ip}" ]]; then
        echo "Windows — VLC / ffplay na hoście (address WSL eth0, nie localhost):"
        echo "  RTMP  rtmp://${wsl_ip}:1935/${path}"
        echo "  HLS   http://${wsl_ip}:8888/${path}/index.m3u8"
        echo "  (IP po restarcie WSL może się zmienić — ponów: just rtmp-urls)"
    else
        echo "Windows: nie wykryto IP WSL — w PowerShell: wsl hostname -I"
    fi

# Same as rtmp-print-urls (krótsza nazwa)
rtmp-urls: rtmp-print-urls

# MediaMTX in Docker (background); use `just rtmp-up` instead
rtmp-up-docker:
    @just rtmp-stop-native
    @just rtmp-docker compose -f {{ rtmp_compose }} up -d --force-recreate

# MediaMTX binary for WSL without Docker Desktop integration
rtmp-up-native:
    #!/usr/bin/env bash
    set -euo pipefail
    root="{{ justfile_directory() }}"
    conf="{{ rtmp_conf }}"
    dir="{{ rtmp_dev_dir }}"
    bin="${dir}/mediamtx"
    pidfile="${dir}/mediamtx.pid"
    arch="$(uname -m)"
    case "${arch}" in
        x86_64) suffix="linux_amd64" ;;
        aarch64) suffix="linux_arm64" ;;
        *) echo "Nieobsługiwana architektura: ${arch}" >&2; exit 1 ;;
    esac
    version="{{ mediamtx_version }}"
    url="https://github.com/bluenviron/mediamtx/releases/download/${version}/mediamtx_${version}_${suffix}.tar.gz"
    mkdir -p "${dir}"
    if [[ ! -x "${bin}" ]]; then
        echo "Pobieram MediaMTX ${version}…" >&2
        tmp="$(mktemp -d)"
        trap 'rm -rf "${tmp}"' EXIT
        curl -fsSL "${url}" -o "${tmp}/mediamtx.tgz"
        tar -xzf "${tmp}/mediamtx.tgz" -C "${tmp}"
        mv "${tmp}/mediamtx" "${bin}"
    fi
    if [[ ! -f "${conf}" ]]; then
        echo "Brak ${conf}" >&2
        exit 1
    fi
    nohup "${bin}" "${conf}" >"${dir}/mediamtx.log" 2>&1 &
    echo $! >"${pidfile}"
    sleep 0.5
    if ! kill -0 "$(cat "${pidfile}")" 2>/dev/null; then
        echo "MediaMTX nie wystartował. Log: ${dir}/mediamtx.log" >&2
        exit 1
    fi
    echo "MediaMTX pid $(cat "${pidfile}")"

# Stop MediaMTX (Docker or native)
rtmp-down:
    #!/usr/bin/env bash
    set -euo pipefail
    if just rtmp-docker compose -f {{ rtmp_compose }} ps -q 2>/dev/null | grep -q .; then
        just rtmp-docker compose -f {{ rtmp_compose }} down
    fi
    pidfile="{{ rtmp_dev_dir }}/mediamtx.pid"
    if [[ -f "${pidfile}" ]]; then
        pid="$(cat "${pidfile}")"
        if kill -0 "${pid}" 2>/dev/null; then
            kill "${pid}" || true
        fi
        rm -f "${pidfile}"
        echo "Zatrzymano natywny MediaMTX"
    fi

# Show container status
rtmp-status:
    @just rtmp-docker compose -f {{ rtmp_compose }} ps

# Follow MediaMTX logs (Docker or native)
rtmp-logs:
    #!/usr/bin/env bash
    set -euo pipefail
    if just rtmp-docker compose -f {{ rtmp_compose }} ps -q 2>/dev/null | grep -q .; then
        just rtmp-docker compose -f {{ rtmp_compose }} logs -f --tail 50
    else
        tail -f "{{ rtmp_dev_dir }}/mediamtx.log"
    fi

# Test pattern + tone (same idea as bridge-encoder lavfi milestone)
rtmp-publish-test path=rtmp_path:
    #!/usr/bin/env bash
    set -euo pipefail
    url="rtmp://127.0.0.1:1935/{{ path }}"
    echo "Publishing to ${url} (Ctrl+C to stop)"
    exec ffmpeg -hide_banner -loglevel warning -re \
        -f lavfi -i testsrc=size=1280x720:rate=30 \
        -f lavfi -i sine=frequency=440:sample_rate=48000 \
        -c:v libx264 -preset veryfast -pix_fmt yuv420p -g 60 \
        -c:a aac -ar 48000 -b:a 128k \
        -f flv "${url}"

# Play the default stream in ffplay (run rtmp-publish-test in another terminal)
rtmp-play path=rtmp_path:
    ffplay -hide_banner -fflags nobuffer -flags low_delay \
        "rtmp://127.0.0.1:1935/{{ path }}"

# Play via HLS (lower latency tuning is server-side; good VLC fallback)
rtmp-play-hls path=rtmp_path:
    ffplay -hide_banner "http://127.0.0.1:8888/{{ path }}/index.m3u8"

# The ignored tests of screen and audio capture on a private PipeWire and WirePlumber (needs both
# installed; no portal). Their names start with `pipewire_` (screen) or `pw_` (audio).
[linux]
pw-test:
    tools/pw-test-env.sh cargo nextest run -p bridge-platform --locked --run-ignored ignored-only --test-threads 1 -E 'test(/::(pipewire|pw)_[a-z0-9_]*$/)'

# The tests that bring their own portal or tray host, on a bus without the ones of this desktop
[linux]
dbus-test:
    dbus-run-session --config-file=tools/test-bus.conf -- cargo nextest run -p bridge-platform -p bridge-tray --locked --run-ignored ignored-only --test-threads 1 -E 'test(/linux::hotkeys::tests/) | test(/linux::tray::tests/)'

# Run Bridge with a simulated studio: the cameras and microphones of a pack (docs/simulation.md)
simulate pack *args:
    cargo run --release --locked -p moonbase-bridge -- --simulate-studio "{{ pack }}" --no-update-check {{ args }}

# Run a real Bridge and a director plugin on a simulated studio, and report what the director did (Linux)
[linux]
simulation-check pack *args:
    cargo build --release --locked -p moonbase-bridge
    node tools/simulation-check.mjs "{{ pack }}" {{ args }}
