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
