# Stage 10: a web page on Program (`browser`), checked on Windows

The case `browser` of `tools/av-check.mjs` (step S7 of the browser plan). The judging is in
`tools/browser-check.mjs`, with tests in `tools/browser-check.test.mjs` that run without Windows. The case
runs by name only, because its checks for steps S8 and S9 must fail until those steps exist.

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
- **Waits for S8:** `refreshOnActivate` (exactly one reload on return, no frame of the old document).
  **Waits for S9:** a killed page process (the layer is empty, the page is back within 10 s, no gap in the
  stream, `browser_crashed`). Their result lines say `[waits for S8: ...]` or `[waits for S9: ...]` while
  they fail.
- **Evidence:** `evidence/browser-program.jpg` and `evidence/browser-rtmp.jpg` beside the script.

## Not checked

- Page sound (there is none; S10 and S11 are not approved).
- A locked computer and a display that is off.
- Any outside address.
