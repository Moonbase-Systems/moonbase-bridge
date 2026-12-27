"""An example director plugin of MoonBase Bridge that reads the sound of the microphones.

It logs the level of each microphone once a second and never cuts. This is the place where a
speech recogniser would take the samples. The standard: docs/director-plugins.md, "Microphone
sound". Only the standard library.
"""

import array
import json
import math
import sys
import threading
import time
import urllib.request

PERIOD_S = 0.1  # How often each microphone is asked. The standard allows 20 times a second.


def send(message):
    # stdout carries messages only; write logs to stderr.
    print(json.dumps(message), flush=True)


def log(text):
    print(text, file=sys.stderr, flush=True)


def read(url, start):
    """The samples from index `start` (None: the newest), their first index and the next one."""
    if start is not None:
        url = f"{url}?from={start}"
    samples = array.array("h")
    with urllib.request.urlopen(url, timeout=2) as answer:
        next_sample = int(answer.headers["X-Moonbase-Next-Sample"])
        if answer.status == 204:  # Nothing new yet.
            return samples, next_sample, next_sample
        samples.frombytes(answer.read())
        first = int(answer.headers["X-Moonbase-First-Sample"])
    if sys.byteorder == "big":
        samples.byteswap()  # The samples are little-endian.
    return samples, first, next_sample


def listen(stage):
    """Asks for every microphone of the latest stage, on its own thread."""
    next_sample = {}  # microphone id -> index to ask from
    heard = {}  # microphone id -> samples since the last log line
    logged_at = time.monotonic()
    # Bridge is on this computer: never go through a proxy.
    urllib.request.install_opener(urllib.request.build_opener(urllib.request.ProxyHandler({})))
    while True:
        time.sleep(PERIOD_S)
        microphones = stage.get("microphones", [])
        for mic in microphones:
            if not mic["audioUrl"]:
                continue
            asked = next_sample.get(mic["id"])
            try:
                samples, first, next_sample[mic["id"]] = read(mic["audioUrl"], asked)
            except (OSError, ValueError) as error:
                log(f"{mic['name']}: {error}")
                continue
            if asked is not None and first != asked:
                log(f"{mic['name']}: a gap, {asked} to {first}")
            heard.setdefault(mic["id"], array.array("h")).extend(samples)
        if time.monotonic() - logged_at < 1:
            continue
        logged_at = time.monotonic()
        for mic in microphones:
            samples = heard.pop(mic["id"], None)
            if samples:
                rms = math.sqrt(sum(s * s for s in samples) / len(samples)) / 32768
                level = 20 * math.log10(rms) if rms > 0 else -120.0
                log(f"{mic['name']}: {level:.1f} dB over {len(samples)} samples")


def keep_alive():
    # A status at least once a second keeps the plugin alive.
    while True:
        send({"type": "status"})
        time.sleep(0.5)


def main():
    for stream in (sys.stdin, sys.stdout):
        stream.reconfigure(encoding="utf-8", newline="\n")
    stage = {}
    for line in sys.stdin:
        message = json.loads(line)
        kind = message.get("type")
        if kind == "hello":
            send({"type": "ready", "api": 1})
            threading.Thread(target=keep_alive, daemon=True).start()
            threading.Thread(target=listen, args=(stage,), daemon=True).start()
        elif kind == "stage":
            stage.update(message)
        # Every other message is ignored. When Bridge closes stdin, the plugin ends.


if __name__ == "__main__":
    main()
