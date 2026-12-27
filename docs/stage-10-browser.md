# Stage 10: a web page on Program (`browser`)

Most of this document is about Windows. Linux has another engine and the same rules: [On Linux](#on-linux).

The decision is [ADR-014](./decisions.md). The code: `crates/bridge-platform/src/browser.rs` (keys, addresses,
limits), `browser_life.rs` (waits after a failure), `browser_runtime.rs`, and on Windows `windows/browser.rs`
(engine) and `windows/browser_guard.rs` (rules).

## The engine

- **Thread.** One STA thread `browser` (`RoInitialize(RO_INIT_SINGLETHREADED)`) with a `DispatcherQueue`, a
  `Compositor` and its own message loop. The top-level window is never shown. The page is hosted by a composition
  controller, and `GraphicsCaptureItem::CreateFromVisual` captures it.
- **Page set-up.** Background with alpha 0, so an empty place of the page is transparent. Rasterization scale 1.0,
  without following the monitor's scale. Always muted on Windows; on Linux the sound goes to the mix (ADR-024). `--autoplay-policy=no-user-gesture-required`, so films in
  a page start by themselves.
- **A still page sends no frames.** When the first frame does not come within 300 ms, the engine changes the
  opacity to 0.99 for a moment, which makes the compositor send one.
- **Times.** 20 s for a page to load, then `page_failed`. A page side is at most 4096 px. The other times and
  limits are in "Life cycle and failures".

## Rules for the page

Set by `protect` in `browser_guard.rs` before the first navigation. A rule that cannot be set fails the page.

| Rule | What happens |
| --- | --- |
| Main address, also after a redirect | Only `http` and `https`, at most 2048 characters, no spaces or control characters, no user and password, not Bridge's own port on this computer (`check_address`) |
| Frames in the page | Only `http`, `https`, `about:`, `data:`, `blob:` |
| New windows | None |
| Downloads | Cancelled |
| Permissions (camera, microphone, location, …) | Denied, except autoplay. Frames in frames too |
| Screen capture, links to other programs | Cancelled |
| `alert`, `confirm`, `prompt` | Off |
| Login window, client certificate, wrong server certificate | Cancelled |
| Bridge's port | Answered with 403 (two known gaps: ADR-014) |
| Developer tools, context menu, browser keys, autofill, passwords, error page, host objects, web messages | Off |
| User data | InPrivate. The folder `{local data}/Moonbase/Bridge/browser/{port}` is emptied at start. A folder with files but without Bridge's marker `.moonbase-browser-data` is refused, and links are not followed |
| Crash dumps | Stay on this computer |
| Logs | Only the scheme and the host of an address, because overlay addresses hold a token |

SmartScreen is not changed.

## The check: `av-check browser`

The case `browser` of `tools/av-check.mjs` is in the default set. The judging is in `tools/browser-check.mjs`, with tests in `tools/browser-check.test.mjs` that run
without Windows.

```
just av-check-win browser --allow-running         # --fps N sets the Program rate (60 without it)
just av-check-win browser --mutation opaque-page  # mutation: white page background, the patch checks must fail
```

- **Page:** a small HTTP server inside av-check, on `127.0.0.1` and a free port. The address holds a random
  token. The page has no sound and no audio element, and a transparent background. It draws four opaque
  patches, a red patch with alpha 0.5, an empty place and a counter in black and white cells (the number of
  the document and the count of the page's frames). The scene has the background `#206090`; the picture is
  640x360.
- **Checks:** patches within 12 levels, the half transparent patch as a blend with the background, the empty
  place in the colour of the background, at least 95 % of the frames that the Program rate promises (changes
  of the counter a second; `/program.mjpeg` gives 15 at most), no gap in the stream, the scene left for 3 s
  and entered again without a reload (one document), the token of the address in Bridge's logs (0 hits), no
  browser process below Bridge after it was killed.
- **Reload on return:** with `refreshOnActivate` exactly one reload when the scene comes back (not on the first
  open), and no frame of the old document. **A killed page process:** the layer is empty, the page is back
  within 10 s, the stream has no gap, `browser_crashed` is reported.
- **Evidence:** `evidence/browser-program.jpg` and `evidence/browser-rtmp.jpg` beside the script.

## Life cycle and failures

- **Reload:** a page that comes back (0 to 1 consumers) with `refreshOnActivate` reloads, a first open does not. A page that was hidden before its first document came stays dark and reloads too.
  The last consumer leaving clears the picture at once, in `consumers_changed(0)`, and blocks frames. The block
  ends when the new document has drawn two frames (not at `DOMContentLoaded` itself: the browser still shows
  the old document then). `intervalMs` (at least 1 s) reloads a shown page, pauses without consumers, and keeps
  the old picture until the new document has painted. `bypassCache` uses `Page.reload` with `ignoreCache`.
- **Limits:** 8 pages with consumers, 33 177 600 pixels together (four 3840x2160 pages), at most 8 idle pages
  (the oldest closes); the ninth shown page and a page over the pixels say `unsupported`. An idle page with the
  same address and other settings expires at once.
- **Failures:** a page that failed waits 2, 4, 8, 16, 32, 60 s (per key; 60 s of good running starts again) and
  says `Starting` meanwhile. `Failed` is published once. A lost browser process fails every page of its
  environment and the next page makes one new environment. A panic on the browser thread fails all pages, not
  Bridge. A watch thread pings the browser thread every 2 s; 10 s of silence fails all pages and ends the
  browser process through the handle that was opened when the environment came up. A page whose script never
  returns (no process fails) is found by a script that gets no answer for 10 s while the page has consumers;
  only that page fails. A page that is only slow, and one that nobody shows, is left alone.

## On Linux

The decision is [ADR-022](./decisions.md). The engine is the Chromium Embedded Framework, x86-64 only, and it is not in the package: Studio installs it as the package `browser` ([contract.md](./contract.md), `director.modules.install`).

```
Bridge                                         moonbase-bridge-browser (the helper)
  linux/browser.rs, thread `browser`             engine.rs   starts CEF, one private profile
    ├── Unix socket: open, close, reload, ping ─► page.rs     one page each, drawn off screen
    │◄── frame, loaded, failed, gone, pong, log   rules.rs    what a page may do
    └── memfd for each page ◄──────────────────── the frames, BGRA with premultiplied alpha
```

- `crates/bridge-pages` holds what both sides share: the rules for addresses, the messages (`wire.rs`) and the ring of frames (`frames.rs`).
- `crates/moonbase-bridge-browser` is the helper and the program of CEF's processes (`--type=renderer`, `gpu-process`, `utility`, `zygote`, `broker`). `--check` says whether the engine can run here.
- `crates/bridge-platform/src/linux/browser.rs` starts the helper with the first page, watches it, and ends it 30 s after the last page is gone. An engine that never ran here is started once before that, right after its check (the file `{port}.engine` beside the data folder names the one that did): its first start reads every font of the system into `~/.cache/fontconfig`, which can take many seconds. The start of the helper has a limit of its own, 90 s, and the 20 s of a page begin when the engine is ready. When Bridge ends, also when it is killed, the socket closes and the helper goes with it.
- Limits, waits after a failure, reloads, `refreshOnActivate`, `intervalMs` and idle pages are those of "Life cycle and failures", by the same shared code. Instead of a browser process that is lost, it is the helper; a killed page process fails its page alone.

### The rules and their tests

Tests in `linux/browser_rules_tests.rs`, all with the real engine and small sites on `127.0.0.1`: `just test-browser`. "Two layers" means that the engine itself, or another rule, still refuses when Bridge's handler is taken out, so the test shows the result and not that one handler.

| Rule | Test |
| --- | --- |
| Main address, also after a redirect | `a_page_cannot_send_itself_to_other_kinds_of_address`, `a_page_cannot_send_itself_to_bridges_port`, `a_main_page_redirected_to_bridges_port_is_refused_before_it_connects` |
| Frames in the page | `a_frame_may_only_go_to_web_and_inline_addresses` |
| New windows | `a_popup_opens_no_window` |
| Downloads (two layers) | `a_download_is_cancelled`, `an_address_that_is_a_download_fails` |
| Permissions | `permissions_are_denied`, `autoplay_is_allowed_and_silent` |
| Screen capture (two layers), other programs | `screen_capture_is_cancelled`, `other_programs_are_not_started` |
| `alert`, `confirm`, `prompt` (two layers) | `script_dialogs_return_at_once` |
| Login, wrong certificate | `a_login_request_is_cancelled`, `a_wrong_certificate_is_refused` |
| Bridge's port: requests, WebSocket, worker, redirect (two layers) | `bridges_port_cannot_be_reached_by_a_page`, `a_websocket_cannot_reach_bridges_port`, `a_worker_cannot_reach_bridges_port`, `a_redirect_to_bridges_port_is_not_followed` |
| A foreign name that leads to this computer: Bridge refuses the host of the request (ADR-022) | `a_foreign_name_for_this_computer_keeps_its_name`, and `a_foreign_host_name_is_refused` of `bridge-server` |
| Developer tools, the desktop | `the_engine_opens_no_port_and_knows_no_desktop` |
| Sandbox | `the_engine_runs_in_its_sandbox` |
| User data | `nothing_is_kept_between_runs`, `a_foreign_data_folder_is_refused` |
| Crash dumps | `a_crash_writes_and_sends_no_report` |
| Logs | `the_log_holds_no_address` |

Sound: `what_a_page_plays_reaches_the_mix_whole_and_with_its_picture` (level of both sides, no gap, time against the picture), `a_page_is_heard_from_the_moment_the_mix_listens`, `a_short_sound_after_a_long_silence_is_heard_from_its_beginning`, `a_page_that_reloads_keeps_the_beginning_of_its_sound`.

Pictures, reloads, failures, the watchdog and an upgrade under a running Bridge: `linux/browser_tests.rs`. CI runs all of them but the one that measures 60 frames a second at 1920x1080, because its machines draw on a few slow cores. What needs no engine, such as the limits for what a helper may write and send, is in `linux/browser.rs`. A real Bridge from the outside: `just check-browser-linux` (with `--install` it downloads the engine into the running Bridge), and `av-check browser`.

### Changing the engine

The versions are in `crates/bridge-modules/engines/linux-x86_64.json` (ADR-023). Every day the workflow `browser-engine.yaml` looks for a newer stable version, runs the page tests with it, pushes the branch `chore/browser-engine-<version>` and writes a comment with the steps in [PR 29](https://github.com/Moonbase-Systems/moonbase-bridge/pull/29), once for each version and outcome. GitHub sends it to the author of that pull request. The repository has no issues:

1. Open the pull request from the link in the comment, and merge it.
2. The owner of the key runs `just publish-browser-engines`. It shows what is new in the list on `dev`, asks, signs the list and pushes it to the branch `browser-engines`. Bridges take it within a day.

By hand, for example when the workflow does not run yet: `just browser-engine add`, then `just test-browser`, then a pull request. A version with a bad fault: `just browser-engine withdraw <version>`, a pull request, and publish.

The key is `~/.config/moonbase/bridge-engine/list-signing-key.pem` on the owner's computer, or the file named by `MOONBASE_ENGINE_KEY`. It never goes into a repository or into GitHub.

The helper keeps running newer engines without a change. To move the helper itself to a newer CEF:

1. Change `cef` in `crates/moonbase-bridge-browser/Cargo.toml`. An engine older than it does not run any more: set `maxBridge` in its entry to the last Bridge with the old helper, so that the new one does not offer it.
2. `cef-symbols.txt` lists the functions of the library that the crate names. When the link fails, add the missing ones.
3. The libraries that the new `libcef.so` needs (`readelf -d`) go into `ENGINE_LIBS` of `packaging/linux/install.sh`.
4. `just test-browser` and `just check-browser-linux --install`.

### Measured on Linux

On 25 December 2026, a PC with Arch, 32 threads, a GTX 1660 Ti and ffmpeg 9.1, release builds, while other programs used about half of the processor.

| What | Result |
| --- | --- |
| A real stream, page 640x360 | 60.0 different pictures a second at 60 fps, 30.0 at 30 fps, no gap over one frame. `av-check browser`: 47 of 47 at both |
| Sound of a page, 26 December 2026 | 39 to 52 ms behind its picture in ten runs. A tone of 1000 ms is heard whole, and so are tones of 50 ms after 3 and 6 s of silence and a tone after 4 minutes. No gap and no change of level |
| The signal that keeps the sound of a page coming (ADR-024), debug build | 3.7 % of one core for a page that stands still, which needs 0.1 % without it |
| Colours and the half transparent patch | Within 2 levels of the expected value on the stream |
| A page of 1920x1080, every pixel new with every frame | 58.8 and 59.5 pictures a second in two runs; 51 in a run with the computer busier |
| The engine for that page | 72 to 84 % of one core, 372 to 380 MB in 11 processes. Bridge itself 39 to 44 % and 261 to 266 MB, with a viewer of `program.mjpeg` |
| Bridge answers after its start, engine installed | 0.3 s in a debug build. The engine is tried beside the start |
| The page runs after its scene is asked for | About 0.2 s, engine start included; 0.4 s when Bridge itself has just started |
| A killed page process, a killed helper | `browser_crashed` after 15 to 36 ms, the page is back after 2.2 to 2.7 s (2 s of it is the wait). The stream has no gap |
| Bridge ends or is killed | No process of the engine is left after 0.2 to 0.9 s |
| Installing the engine | 340 MB in 18 s here, ready after 50 s |
| The first start of the engine, 2485 fonts, no font cache | Ready after 1.8 s, and the first page 0.07 s after that. With the cache 0.13 s |
| Changing the engine under an open page, 158.0.7 to 160.1.0 (beta, only for this trial), debug build | Downloaded and unpacked during a simulated stream, in use 1.5 s after its end. The page loaded again without a `source.error` and drew every frame. Back to 158.0.7 in 0.5 s |

On Ubuntu 26.04.1 started from a USB image, with AppArmor's restriction of user namespaces, 688 font files:

| What | Result |
| --- | --- |
| Without the permission of `README.txt` | The package says `load_failed` with the reason. With the permission and a restart of Bridge it works |
| Installing the engine | Ready after 38 s |
| A page | 60 pictures a second, Polish letters right |
| The first start of the engine | 11 s, once more than 20 s, before it was moved in front of the first page. Later starts 0.1 to 0.6 s |
| An upgrade under a running Bridge | The page goes on. A helper that has to start after it gets no permission, and the page says to restart Bridge |

## Not checked

- Page sound on Windows. There is none; whether it can be captured is an open question.
- Two graphics cards, and Windows on arm64.
- A locked computer and a display that is off.
- Any outside address.
- Linux: client certificates that the user installed.

## Wyniki na Windows (21 grudnia 2026)

- **Testy:** Linux `just test` 1230 z 1230, `just lint` czysty. Windows `just test-win` 1281 z 1281 (17 pominiętych), clippy dla Windows bez ostrzeżeń, `just deny` bez uwag.
- **Dwie poprawki testów.** Testy silnika stron liczą procesy przeglądarki całego programu testowego, więc przy równoległym `just test-win` trzy z nich padały. Biorą teraz tę samą blokadę co testy zasad stron i same idą po kolei. Dwa testy fazy filmu w `bridge-encoder::decode` dawały dekoderowi 600 ms od startu, a start programu pomocniczego z dysku WSL trwał tego dnia około 450 ms (zwykły program Windows: 50 ms). Padały też na `dev`. Mierzą teraz od pierwszej klatki. Granice zostały te same.
- **Pełny domyślny `av-check` z przypadkiem `browser`:** 565 z 571. Wszystkie 43 sprawdzenia stron przeszły, między innymi: 60,0 różnych klatek strony na sekundę na RTMP, najdłuższa przerwa 17 ms, kolory w granicach ±3 poziomów, powrót bez przeładowania, `refreshOnActivate` z jednym przeładowaniem i 0 klatek starego dokumentu, po zabiciu procesu strony pusta warstwa po 0,3 s i strona z powrotem po 3,0 s, `browser_crashed`, bez przerwy w streamie, 0 wystąpień tokenu w logach, 0 procesów przeglądarki po końcu Bridge.
- **Sześć odstępstw, wszystkie o czasie, nie o stronach.** W tle działał Bridge użytkownika ze stroną i filmem w pętli. Powtórzone osobno `fade`, `record` i `record-killed` przeszły (95 z 96). Zostało `media-control: stop then play: command to the first beep`: 116 i 128 ms przy granicy 100 ms. Ten sam przypadek na `dev` (7f03dcd) dał tego samego dnia 106 ms, wcześniej 72 i 85 ms. To nie jest skutek tego etapu. Do powtórzenia na spokojnym komputerze.
- **Logi** tych przebiegów nie są zachowane w repozytorium; liczby wyżej są z nich.

## Trzy poprawki silnika stron (21 grudnia 2026, po pierwszym CI do `main`)

Pierwsze CI na Windows do `main` padło (0xc0000005). Przy szukaniu przyczyny wyszły jeszcze dwa błędy. Wszystkie są w `crates/bridge-platform/src/windows/browser.rs`.

- **Awaria przy drugim starcie silnika (dad31ce).** `windows` trzyma fabryki aktywacji (`Compositor` z `dcomp.dll`) w zmiennych statycznych. Gdy wątek przeglądarki był ostatnim apartamentem COM w procesie, jego koniec zwalniał `dcomp.dll`, a następny `BrowserHost` wołał zwolnioną bibliotekę. Bridge startuje silnik raz i trzyma MTA, więc trafiało to tylko testy (CI: każdy test w osobnym procesie). Teraz silnik raz woła `CoIncrementMTAUsage` i nie oddaje go. Nowy test startuje silnik trzy razy z rzędu: bez poprawki pada 6 z 6, z nią 0 z 18. Test z CI: 0 z 18 przy 6 procesach naraz.
- **Jedna klatka starej strony po powrocie (f160a47).** Dwa `requestAnimationFrame` nowego dokumentu znaczą tylko, że renderer narysował dwie klatki. Kompozytor potrafi pokazać starą stronę jeszcze przez klatkę, a blokada otwierała się 1-2 ms wcześniej. Na Programie: jedna klatka starej nakładki przy około co dziesiątym powrocie z `refreshOnActivate`. Teraz blokada trwa jeszcze 100 ms po `Painted`, więc przy powrocie warstwa jest pusta 100 ms dłużej. Przy okazji: zmiana liczby odbiorców w czasie czekania na rysowanie i sprawdzenie z wcześniejszego przeładowania nie zdejmują już blokady. Test: stara klatka 7 z 80 przed, 0 z 100 po.
- **Strażnik zabijał zdrową przeglądarkę (acc5391).** Na tym komputerze (AMD Radeon RX 9070 XT) pierwsze urządzenie D3D11 w procesie powstawało 6-10 s. Kolejne powstają w około 40 ms, dopóki jakieś żyje. Wątek przeglądarki tworzy je przy starcie przechwytywania strony, a strażnik po 10 s ciszy oznaczał strony `browser_crashed` i zamykał przeglądarkę. W Bridge renderer zwykle trzyma kartę otwartą (urządzenie D3D12), więc to dotyczy głównie testów, ale też Bridge z rendererem na innej karcie albo zaraz po utracie urządzenia. Start przechwytywania liczy się teraz jako „długie wywołanie” do 60 s. Każda inna cisza nadal kończy się po 10 s, a testy zawieszenia przechodzą. Testy, jak renderer, trzymają kartę otwartą. Test przeładowania po dwa naraz: 34 z 40 padło przed, 0 z 20 po.

**Sprawdzenie po poprawkach (`dev` 2d1b913):** Linux `just test` 1230 z 1230, `just lint` czysty, `just deny` bez uwag. Wszystkie programy testowe Windows: 1282 z 1282 (16 pominiętych; jeden test więcej niż wcześniej). `just av-check-win browser`: 47 z 47, w tym 0 z 57 klatek starego dokumentu po powrocie, 60,0 klatek strony na sekundę na RTMP. Paczka zbudowana z tego kodu dla `https://app.moonbasestudio.pl`: `check-package` ok, `just smoke-win` ok.

**Nie sprawdzono:** pełnego domyślnego `av-check` po poprawkach (zmiany dotyczą tylko silnika stron, a przypadek `browser` przeszedł cały).

## Measurements of the trial (20 December 2026)

Made before the engine was built, with a separate trial program: WebView2 Runtime 159.0.4402.72, RX 9070 XT, monitor 2560x1440 at 200 Hz. They explain the choices above; the shipped engine was measured in the results above.

| What | Result |
| --- | --- |
| Start to the first frame | 353 to 381 ms, 766 ms the first time |
| Colours | Premultiplied BGRA; an empty place is exactly 0 |
| CPU | The program itself 1.7 to 2 % of a core, the WebView2 processes 23 to 33 % |
| Memory of the WebView2 processes | 187 to 203 MB |
| Two pages | One shared browser process |
| Page process killed | Reported, the first frame after a reload in 122 ms |
| GPU process killed | Reported, the frames go on |
| Browser process killed | Reported, a new environment with the page in 605 ms |
| Script of a page never returns | **Not reported** within 90 s. This is why Bridge asks each shown page with a script |
| The program is killed | All WebView2 processes are gone in 0.2 s |
| Still page | No frames. A nudge of the opacity brings one in 10 to 17 ms |

**The capture gave 50 fps at most** on the 200 Hz monitor, because the default shortest interval of Windows graphics capture reads 16 ms. Bridge now asks for 9 ms, for pages, screens and windows alike (`capture_pace.rs`, details in [stage-8-devices.md](./stage-8-devices.md)).

## Good to know

- **Pages are shared.** Program and the scene preview show the same instance of a page. A page with `refreshOnActivate` reloads when its scene becomes the next one, not when it goes on Program.
- **A director that cuts often** makes pages with `refreshOnActivate` reload often.
- **A token belongs only in the address field in Studio.** Bridge does not write it to its log, but a screenshot or an exported project shows it.
- **Page sound on Windows:** WebView2 hands out no PCM. The candidate is Windows process loopback of the browser's process tree. On Linux CEF hands it over (ADR-024).
