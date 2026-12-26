"""An example director plugin of MoonBase Bridge. The standard: docs/director-plugins.md.

It cuts to the scene of the person whose microphone is the loudest. Only the standard library.
"""

import json
import queue
import sys
import threading
import time

SPEECH_DB = -40.0  # Quieter than this is nobody speaking.
ANNOUNCE_S = 1.0


def send(message):
    # stdout carries messages only; write logs to stderr.
    print(json.dumps(message), flush=True)


def read_input(inbox):
    for line in sys.stdin:
        inbox.put(line)
    inbox.put(None)  # Bridge closed stdin: time to end.


class Director:
    def __init__(self):
        self.stage = {"microphones": [], "scenes": []}
        self.values = {"holdMs": 2000, "announce": True}
        self.can_cut = False
        self.program = None
        self.changed_at = 0.0  # When Program changed last.
        self.speaker = None  # (personId, sceneId) of the loudest microphone.
        self.announced = None  # (id, sceneId, time of the cut)
        self.count = 0
        self.scores = []

    def handle(self, message):
        kind = message.get("type")
        if kind == "hello":
            send({"type": "ready", "api": 1})
        elif kind == "stage":
            self.stage = message
        elif kind == "settings":
            self.values = message["values"]
        elif kind == "state":
            self.can_cut = message["canCut"]
            if message["programSceneId"] != self.program:
                self.program = message["programSceneId"]
                self.changed_at = time.monotonic()
        elif kind == "levels":
            self.listen(message["channels"])
        elif kind == "next.cancelled":
            self.announced = None
            self.changed_at = time.monotonic()  # Stay for another shot.
        # Unknown types are ignored, as the standard asks.

    def scene_of(self, person_id):
        """The available scene showing the person with the fewest other people."""
        scenes = [s for s in self.stage["scenes"] if person_id in s["personIds"]]
        return min(scenes, key=lambda s: len(s["personIds"]))["id"] if scenes else None

    def listen(self, channels):
        level = {c["channelId"]: c["rmsDb"] for c in channels}
        heard = [
            (level.get(mic["channelId"], -120.0), mic["personId"])
            for mic in self.stage["microphones"]
            if mic["personId"]
        ]
        self.scores = []
        for db, person in heard:
            scene = self.scene_of(person)
            if scene:
                score = max(0.0, min(1.0, 1.0 + db / 60.0))
                self.scores.append({"sceneId": scene, "score": score})
        db, person = max(heard, default=(-120.0, None))
        scene = self.scene_of(person) if db >= SPEECH_DB else None
        self.speaker = (person, scene) if scene else None

    def decide(self):
        now = time.monotonic()
        wanted = self.speaker
        if not self.can_cut or not wanted or wanted[1] == self.program:
            self.withdraw()
            return
        person, scene = wanted
        if now - self.changed_at < self.values["holdMs"] / 1000:
            return
        reason = {"code": "loudest", "personId": person}
        cut = {"type": "cut", "sceneId": scene, "reason": reason}
        if self.values["announce"]:
            if not self.announced or self.announced[1] != scene:
                self.count += 1
                self.announced = (f"n-{self.count}", scene, now + ANNOUNCE_S)
                send({"type": "next", "id": self.announced[0], "sceneId": scene,
                      "inMs": int(ANNOUNCE_S * 1000), "reason": reason})
                return
            if now < self.announced[2]:
                return
            cut["next"] = self.announced[0]
        send(cut)
        self.announced = None
        self.changed_at = now  # Also after a refusal: do not ask again at once.

    def withdraw(self):
        if self.announced:
            self.announced = None
            send({"type": "next", "id": None})


def main():
    for stream in (sys.stdin, sys.stdout):
        stream.reconfigure(encoding="utf-8", newline="\n")
    inbox = queue.Queue()
    threading.Thread(target=read_input, args=(inbox,), daemon=True).start()
    director = Director()
    told_at = 0.0
    while True:
        try:
            line = inbox.get(timeout=0.1)
        except queue.Empty:
            line = ""
        if line is None:
            return
        if line:
            director.handle(json.loads(line))
        director.decide()
        # A status at least once a second keeps the plugin alive.
        if time.monotonic() - told_at >= 0.5:
            told_at = time.monotonic()
            send({"type": "status", "scores": director.scores})


if __name__ == "__main__":
    main()
