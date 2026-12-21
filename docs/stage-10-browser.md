# Stage 10: a web page on Program (`browser`), checked on Windows

The case `browser` of `tools/av-check.mjs` (step S7 of the browser plan; it is in the default set since S8 and
S9). The judging is in `tools/browser-check.mjs`, with tests in `tools/browser-check.test.mjs` that run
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

## Life cycle and failures (steps S8, S9)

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

- Page sound (there is none; S10 and S11 are not approved).
- A locked computer and a display that is off.
- Any outside address.

## Wyniki na Windows (21 grudnia 2026)

- **Testy:** Linux `just test` 1230 z 1230, `just lint` czysty. Windows `just test-win` 1281 z 1281 (17 pominiętych), clippy dla Windows bez ostrzeżeń, `just deny` bez uwag.
- **Dwie poprawki testów.** Testy silnika stron liczą procesy przeglądarki całego programu testowego, więc przy równoległym `just test-win` trzy z nich padały. Biorą teraz tę samą blokadę co testy zasad stron i same idą po kolei. Dwa testy fazy filmu w `bridge-encoder::decode` dawały dekoderowi 600 ms od startu, a start programu pomocniczego z dysku WSL trwał tego dnia około 450 ms (zwykły program Windows: 50 ms). Padały też na `dev`. Mierzą teraz od pierwszej klatki. Granice zostały te same.
- **Pełny domyślny `av-check` z przypadkiem `browser`:** 565 z 571. Wszystkie 43 sprawdzenia stron przeszły, między innymi: 60,0 różnych klatek strony na sekundę na RTMP, najdłuższa przerwa 17 ms, kolory w granicach ±3 poziomów, powrót bez przeładowania, `refreshOnActivate` z jednym przeładowaniem i 0 klatek starego dokumentu, po zabiciu procesu strony pusta warstwa po 0,3 s i strona z powrotem po 3,0 s, `browser_crashed`, bez przerwy w streamie, 0 wystąpień tokenu w logach, 0 procesów przeglądarki po końcu Bridge.
- **Sześć odstępstw, wszystkie o czasie, nie o stronach.** W tle działał Bridge użytkownika ze stroną i filmem w pętli. Powtórzone osobno `fade`, `record` i `record-killed` przeszły (95 z 96). Zostało `media-control: stop then play: command to the first beep`: 116 i 128 ms przy granicy 100 ms. Ten sam przypadek na `dev` (7f03dcd) dał tego samego dnia 106 ms, wcześniej 72 i 85 ms. To nie jest skutek tego etapu. Do powtórzenia na spokojnym komputerze.
- **Logi:** `plans-stage10/win-logs/full-browser.log`, `full-browser-rerun.log`, `media-control-dev.log` (poza repozytorium).
