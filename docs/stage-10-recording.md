# Etap 10, część 2: nagrywanie Program do pliku

Cel: Bridge zapisuje Program (obraz i zmiksowany dźwięk) do pliku na dysku, z transmisją albo bez niej, i nagranie przeżywa zamkniętą kartę, zabity Bridge i brak miejsca. Decyzja o architekturze to ADR-013, rozmowa z Studio jest w `contract.md` (1.9). Najpierw Windows.

## Stan wyjściowy

- **Studio.** Lokalny rejestrator (`recording-engine`) nagrywa w przeglądarce. Bridge o nim nie wie.
- **Bridge przed etapem.** Jeden `ffmpeg` publikuje po RTMP, jedno wyjście FLV. Miks dźwięku ma jedną szynę `PcmBus` z jednym czytelnikiem.
- **Kolor.** Strumień nie miał macierzy koloru (ADR-012). Naprawione przed nagrywaniem, bo plik dziedziczy te same argumenty.

## Decyzje

### D1. Osobny proces i osobne kodowanie

Rejestrator to drugi `ffmpeg` z własną subskrypcją `FrameBus`, własnym `FrameWriter` i drugą szyną `PcmBus` z miksera. Nie dzieli z transmisją kolejki, zegara ani rury. Awaria transmisji nie kończy pliku, wolny dysk nie gubi klatek transmisji, a każde z nich działa samo. Koszt: druga rura RGBA (około 250 MB/s przy 1080p30), druga konwersja RGB na YUV i jedna sesja kodera więcej.

Brak wolnej sesji kodera to `encoder_failed`. Bridge nie przechodzi po cichu na `libx264`, bo obciążyłby procesor w czasie transmisji na żywo.

### D2. Plik

- Matroska, `-cluster_time_limit 1000 -flush_packets 1 -n file:{ścieżka}`. Zabity Bridge zostawia plik, który się odtwarza, bez indeksu i bez łącznego czasu, i traci około sekundy. MP4 z indeksem na końcu nie wchodzi w grę.
- Stała jakość, nie stały bitrate: `libx264 -crf 20`, NVENC `-cq 20`, AMF `-qp 20`, QSV i VA-API `20`. Klatka kluczowa co 2 s, bez B-klatek. Dźwięk AAC 192 kb/s, 48 kHz, stereo.
- Macierz BT.709, zakres ograniczony, z oznaczeniem w pliku (ADR-012).
- Rozmiar i częstotliwość z `outputProfile` w chwili startu.
- Zmiana rozmiaru albo częstotliwości w czasie nagrywania to `Restart`: pierwszy plik jest kończony, drugi otwierany. Przerwa między plikami jest krótka, ale jest.

### D3. Folder i nazwa

- `--recording-dir` albo `MOONBASE_BRIDGE_RECORDING_DIR`. Domyślnie `MoonBase` w folderze Wideo użytkownika, a gdy go nie ma, w folderze domowym.
- Folder powstaje dopiero przy starcie nagrywania. Bridge, który nie nagrywa, niczego nie tworzy. Skrypty `tools/av-check.mjs` i `tools/smoke-win.mjs` same podają folder w swoim katalogu roboczym.
- Żadna komenda nie niesie ścieżki (ADR-013).
- Nazwa `{projekt}-{RRRRMMDD}-{GGMMSS}.mkv` w czasie lokalnym użytkownika. Gdzie strefy nie da się odczytać, jest UTC. Nazwa projektu to tekst z dokumentu, więc jest czyszczona. Zajęta nazwa dostaje `-2`, `-3`.

### D4. Jak rejestrator mówi prawdę

`ffmpeg -n` kończy się kodem 0, gdy plik istnieje (sprawdzone na wersji 6.1.1). Dlatego:

- nagranie jest *rozpoczęte* dopiero, gdy plik tego uruchomienia ma dane;
- *czyste zakończenie* wymaga kodu 0 od `ffmpeg` i pliku, który nadal ma dane (inaczej `not_finalized`);
- odmowa `-n` (`already exists`) to kolejna nazwa, do pięciu prób, a plik zostaje nietknięty;
- usuwany jest tylko plik, który ten sam przebieg utworzył i który nie dostał żadnych danych: pusty, albo z samym nagłówkiem i stopką. Zwykle to start przerwany przed pierwszymi danymi. Plik, który `ffmpeg` odmówił, i plik starszy niż przebieg zostają.

### D5. Dysk

| Wolne miejsce | Skutek |
| --- | --- |
| mniej niż 2 GiB przy starcie | odmowa, `disk_low` |
| mniej niż 5 GiB | `lowDisk: true` |
| mniej niż 1 GiB w czasie nagrywania | czyste zakończenie pliku, potem `error` z `disk_low` |
| ENOSPC wcześniej | `disk_full`, plik odtwarza się do tego miejsca |
| folder zniknął albo dysk nie odpowiada | `folder_unavailable` |

Miejsce jest sprawdzane co sekundę na osobnym wątku, jedno wywołanie naraz. Dysk sieciowy, który zawisł, blokuje jeden wątek, a nie `recording.stop`.

### D6. Stany końcowe

Każde z tych zdarzeń ma określony koniec i test w `crates/bridge-encoder/tests/recorder.rs`.

| Zdarzenie | Koniec |
| --- | --- |
| `Restart` po zmianie profilu | pierwszy plik zakończony, drugi otwarty. Gdy pierwszego nie da się zakończyć: `not_finalized` i koniec |
| `Stop` w czasie `starting` | `stopped`, a pusty plik tego przebiegu usunięty |
| `Stop` w czasie `Restart` | `stopped`, nic nie działa, pliki zakończone |
| zamknięcie Bridge w czasie startu | `ffmpeg` zatrzymany, nic nie raportowane, plik usunięty |
| zamknięcie Bridge w czasie nagrywania | plik zakończony (do 16 s) |
| folder znika | `folder_unavailable`, `ffmpeg` zatrzymany |
| `ffmpeg` zabity | `error` w `recording.state`, plik się odtwarza |

## Kroki

Bridge:

- [x] 0. Kolor BT.709 (ADR-012).
- [x] R1. Druga szyna miksu.
- [x] R2. Plik jako cel `ffmpeg`.
- [x] R3. Jak skończył się przebieg (`RunEnd`).
- [x] R4. Nazwa pliku i wolne miejsce.
- [x] R5. Kontrakt 1.9 i czysta maszyna sesji.
- [x] R6. Rejestrator (`FfmpegRecorder`).
- [x] R7. `--recording-dir`.
- [x] R8. Podłączenie w `main.rs`, ta dokumentacja, skrypty `av-check` i `smoke-win`.

Studio (osobna sesja):

- [ ] R9. Typy 1.9, stan, przycisk, błędy, teksty.

Dalej: R10 odbiór na Windows, R11 statystyki nagrywania (`runtime.stats.recording`), R12 otwieranie folderu, R13 utwardzanie (zabicie rejestratora bez postępu przez 15 s, sync pliku co 5 s).

## Co jest sprawdzone

Linuks (WSL), `ffmpeg` 6.1.1, `libx264`, GPU programowe:

- Testy z `fake-ffmpeg` obejmują całą tabelę z D6 i wzajemną niezależność z transmisją: przy wolnym rejestratorze liczniki transmisji (pominięte klatki, `filled`, `dropped`) zostają na 0, a awaria jednej strony nie rusza drugiej.
- E2E z prawdziwym `ffmpeg` (`just e2e-rtmp`): plik to H.264 i AAC, rozmiar i częstotliwość z profilu, kolor (33, 255, 136) czytany jako BT.709 daje (32, 254, 135).
- Zabity `ffmpeg` po 10 s zostawia plik, który dekoduje się w całości (10,00 s, wymagane co najmniej 7 s).
- Obraz i dźwięk w pliku: średnia różnica +2,0 ms przy 30 fps (granica ±8 ms).
- Trzy cykle nagrywania w czasie transmisji do własnego MediaMTX: transmisja zostaje `live`, jej licznik pominiętych klatek zostaje 0.

## Czego nie sprawdzono

Dane z Windows (RX 9070 XT, AMF) dostarczy użytkownik. Do tego czasu otwarte:

1. **Opcje sprzętowych koderów.** AMF (`-usage transcoding -quality balanced -rc cqp -qp_i 20 -qp_p 20`), NVENC, QSV i VA-API są według dokumentacji, ale nie były uruchomione na sprzęcie. Sprawdza je R10.
2. **Pomiary na Windows.** Procesor, prędkość kodera i GB na godzinę przy 1080p30 i 1080p60. Od nich zależy, czy wartości jakości zostają.
3. **Przepustowość pamięci przy 1080p60** z dwiema rurami RGBA. Jeśli prędkość kodera spadnie poniżej 1, konwersja YUV przechodzi na GPU (jak w `stage-7-render.md`), a jakość transmisji nie jest obniżana.
4. **Limit sesji kodera** w NVENC (8 w nowych sterownikach, mniej w starych).
5. **Zabicie na Windows.** Czy plik po zabiciu Bridge ma te same około 1–2 s straty, i czy po 5 s nie zostaje żaden nasz `ffmpeg` (zadanie `child_guard`).
6. **Plik po utracie zasilania.** Matroska bez `fsync` może stracić więcej niż sekundę. Rozważa R13.
7. **`time` z `local-offset`** zwraca UTC na Linuksie w programie wielowątkowym. Na Windows czas lokalny jest do potwierdzenia przy nazwie pliku.
8. **Dysk wirtualny z limitem** (VHD) dla ręcznego sprawdzenia `disk_low` i `disk_full`. Automatyczne testy wstrzykują wolne miejsce.
9. **Ponad dwie godziny** (`record-long`): pamięć Bridge rośnie o mniej niż 50 MB, uchwyty o mniej niż 20, synchronizacja początek do końca w granicach 5 ms.

## Kamień milowy

Windows, MediaMTX i AMF, według rozdziału 4 planu (`plan-stage10-recording-opus.md`):

1. `just test` i `just test-win` na zielono, bez zmiany istniejącego testu i tolerancji.
2. `record` (20 s, bez transmisji): sesja zostaje `ready`, 600 ± 3 % klatek przy 30 fps, średnia synchronizacji w ±8 ms, brak pominiętych klatek.
3. `record-stream` (3 cykle start i stop w czasie transmisji): transmisja zostaje `live`, jej `encoderSkippedFrames`, `filledMs` i `droppedMs` nie rosną, oba pliki w ±8 ms.
4. `record-rtmp-killed`, `record-killed`, `record-bridge-killed`, `record-profile`: stany końcowe z D6.
5. `av-check-win` z domyślnymi przypadkami dalej przechodzi bez zmian.

## Poza etapem

- Remux do MP4 po nagraniu.
- Wybór jakości w Studio.
- Plik ustawień Bridge i wybór folderu w kreatorze.
- Skrót `mod+Shift+R`.

## Otwarte pytania

1. Czy użytkownik chce nagrania w czasie, gdy Studio nie jest połączone? Dziś trwa dalej.
2. Czy zmiana projektu w czasie nagrywania ma być odmową (jak teraz), czy zatrzymaniem i nowym plikiem?
3. Czy 2 GiB / 5 GiB / 1 GiB to dobre progi dla nagrania 1080p60?
