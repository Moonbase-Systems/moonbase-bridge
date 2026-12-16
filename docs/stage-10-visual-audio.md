# Etap 10, część 3: dźwięk warstw wideo i animacji

Cel: warstwa wideo albo animacja z plikiem wideo gra swój dźwięk w miksie Program, razem z obrazem, z tą samą pętlą, tą samą pauzą i tym samym przewijaniem. Plan: `plans-stage10/plan-visual-audio-opus.md`. Ten dokument opisuje to, co jest zrobione po stronie Bridge (kroki 0 do 4). Kontrakt 1.11 dodaje cechę `visual_audio`. Studio jest osobno.

## Jak to działa

1. **Jeden `ffmpeg`, jedna rura.** Gdy klucz wideo ma `sound` (jakiś kanał miksera listuje źródło) i plik ma ścieżkę dźwięku, dekoder pisze obraz i dźwięk do jednego `-f avi pipe:1`. Obraz to surowe NV12 albo BGRA, dźwięk to `pcm_f32le` 48 kHz, mono albo stereo. Dzięki jednemu procesowi pętla i przewijanie dotyczą obu ścieżek naraz.
2. **Trzy wątki na przebieg.** `video-read` tnie rurę na obrazy (kolejka 4 klatek) i dźwięk (kolejka do 20 s, najstarsze odpada). Wątek obrazu to dawna pętla dekodera. Wątek `video-sound` oddaje dźwięk paczkami po 10 ms do pierścienia miksera.
3. **Jeden zegar.** Czas paczki to `PlayClock::at(pozycja)`, ten sam zegar, który wyznacza czas klatki. Pierwsza próbka klatki n ma czas klatki n. Pauza, wznowienie i opóźnienie zegara przesuwają obraz i dźwięk razem, a pierścień dostaje `mark_discontinuity`.
4. **Klucz sesji dźwięku to klucz obrazu.** `AudioKey::Video(VideoKey)` jest budowany tą samą funkcją co obraz (`scene_video_key`), więc miks gra dźwięk elementu, który widać na ekranie. Dwa elementy tego samego źródła to jedno wejście, grane jest pierwsze widoczne.
5. **Gdzie dźwięk trafia.** `VideoSounds` to rejestr: sesja audio (`VideoSoundSessions`) zapisuje w nim swój `AudioSink`, a dekoder wideo z niego czyta. Gdy nikt się nie zapisał, obraz gra dalej, a dźwięk jest gubiony. Sink zapisany później dostaje własny pierścień.
6. **Kiedy kanał gra.** Kanał jest włączony, gdy jest `global`, gdy widoczny `audioVisual` należy do kanału, albo gdy widoczny element sceny Program pokazuje źródło wideo z listy kanału. Obraz, GIF i inne sekwencje obrazów nadal nie są dźwiękiem (`NotAudio`).

## Co zostaje po staremu

- Klucz bez `sound`, plik bez ścieżki dźwięku, przebieg z `autoplay: false` i dogrywanie ostatniej klatki po końcu pliku używają dawnego polecenia `-an`, bez zmian. Testy `tests/decode.rs` i `args.rs` sprawdzają argumenty co do znaku.
- Mono zostaje mono (`channel_layouts=mono|stereo`), żeby nie obniżać poziomu o 3 dB przy powiększaniu do stereo.
- Błędy obrazu zgłasza renderer. Miks nie zgłasza błędów ani powrotów źródeł wideo, żeby nie powtarzać ich ani nie kasować.
- Źródła zwykłe dostają miejsca w miksie przed źródłami wideo (`MAX_INPUTS`), więc mikrofon nigdy nie traci miejsca na rzecz warstwy.

## Limity

- Dźwięk wideo nigdy nie wstrzymuje obrazu: brakujący dźwięk to cisza, spóźniony jest odrzucany. Spóźniona klatka jest odrzucana, dopóki dźwięk jest na czas (najwyżej 8 pod rząd), potem zegar się opóźnia, jak bez dźwięku.
- Kolejka dźwięku trzyma najwyżej 20 s. Pętla krótkiej ścieżki dźwięku przy dłuższym obrazie (i odwrotnie) jest równa dopiero na `ffmpeg` 8 albo nowszym. Na 6.1.1 druga pętla ma ucięty dźwięk (pomiar w kroku 0).
- `video.settings.volume`, `muted` i `AnimationSource.volume` nie są czytane: głośność i wyciszenie to ustawienia kanału.
- Przy pełnych 32 wejściach wideo, które się nie mieszczą, jest ciche, a Bridge loguje to raz.

## Pomiar kroku 0 (ffmpeg 8.1.4, Windows, 60 pętli, 30 kl/s)

Różnica między początkiem klatki z błyskiem a początkiem sygnału, w ms.

| Plik | Pary | Min / maks | Średnia |
| --- | --- | --- | --- |
| MP4, ścieżki równe | 61 | -13,3 / +13,4 | 0,1 |
| MP4, dźwięk krótszy | 61 | -16,6 / +16,2 | -0,3 |
| MP4, dźwięk dłuższy | 54 | -15,9 / +16,1 | 0,7 |
| WebM VP9 i Opus | 61 | 0 / +32,0 | 16,2 |

Wszystkie pary mieszczą się w 40 ms i nic nie rośnie od pierwszej pętli do ostatniej. Przy dłuższym dźwięku okres pętli to dłuższa ścieżka. Progi wejścia sygnału zmieniają średnią dla AAC, bo AAC narasta powoli: przy progu 0,1 średnia to +17 ms, przy 0,03 około 0.

## Czego nie sprawdzono

- Plików układu od właściciela (dwa prawdziwe projekty) jeszcze nie ma.
- Testu `flash_and_beep_stay_together_when_the_sound_is_shorter_than_the_picture` nie uruchomiono na `ffmpeg` 8: lokalnie jest 6.1.1 i test się pomija z komunikatem. Na Windows z przypiętym `ffmpeg.exe` powinien się wykonać.
- Brak sprawdzenia na prawdziwym urządzeniu i na słuch. Wszystko poszło przez `FakeAudioSessions` i sztuczny `ffmpeg`, a jeden test z prawdziwym `ffmpeg` mierzy błysk i sygnał.
- Studio (kroki 6 i 7) nie jest zrobione. Bridge ogłasza `visual_audio` tylko z miksem, rendererem, otwartym magazynem assetów i `ffmpeg` (testy w `main.rs`), a na Linuksie miks się nie ogłasza, więc cechy nie widać poza Windows.
