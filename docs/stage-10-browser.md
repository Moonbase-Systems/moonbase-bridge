# Stage 10: a web page on Program (`browser`), checked on Windows

The decision is [ADR-014](./decisions.md). The code: `crates/bridge-platform/src/browser.rs` (keys, addresses,
limits), `browser_life.rs` (waits after a failure), `browser_runtime.rs`, and on Windows `windows/browser.rs`
(engine) and `windows/browser_guard.rs` (rules).

## The engine

- **Thread.** One STA thread `browser` (`RoInitialize(RO_INIT_SINGLETHREADED)`) with a `DispatcherQueue`, a
  `Compositor` and its own message loop. The top-level window is never shown. The page is hosted by a composition
  controller, and `GraphicsCaptureItem::CreateFromVisual` captures it.
- **Page set-up.** Background with alpha 0, so an empty place of the page is transparent. Rasterization scale 1.0,
  without following the monitor's scale. Always muted. `--autoplay-policy=no-user-gesture-required`, so films in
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

- **Reload:** a page that comes back (0 to 1 consumers) with `refreshOnActivate` reloads, a first open does not.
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

## Not checked

- Page sound. There is none, and building it is not approved. Feature name reserved in the plans: `browser_audio`.
- Two graphics cards, and Windows on arm64.
- A locked computer and a display that is off.
- Any outside address.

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
- **If page sound is built one day:** WebView2 hands out no PCM. The candidate was Windows process loopback of the browser's process tree, and the alternative is CEF (ADR-014).
