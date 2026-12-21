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
- Żadna komenda nie niesie ścieżki (ADR-013). `recording.openFolder` (1.13) otwiera ten folder w Eksploratorze: bez danych od klienta, po sprawdzeniu, że to folder, przez `explorer.exe` z katalogu Windows (bez powłoki), z limitem jednego uruchomienia na 2 s dla wszystkich kart. Folder, którego jeszcze nie ma, to `recording_failed` z `folder_unavailable`.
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
| folder zniknął albo dysk odpowiada błędem | `folder_unavailable` |
| dysk nie odpowiada, plik nie rośnie przez 15 s | `write_failed`: rejestrator jest kończony (do ok. 31 s od zatrzymania) |

Miejsce jest sprawdzane co sekundę na osobnym wątku, jedno wywołanie naraz. Dysk sieciowy, który zawisł, blokuje jeden wątek, a nie `recording.stop`. Zawieszone wywołanie niczego nie zgłasza, więc osobno pilnuje tego czuwak: co sekundę porównuje `total_size` z `ffmpeg`, a gdy nie zmienia się przez 15 s (liczone tykami, nie zegarem, żeby uśpiony komputer nie zabił dobrego nagrania), kończy rejestrator tą samą drogą co `Stop` i zgłasza `write_failed`.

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

- [x] R9. Typy 1.9, stan, przycisk, błędy, teksty.

- [x] R10. Odbiór na Windows: przypadki `record*` w `av-check`. Wyniki niżej.

Dalej: ~~R11 statystyki nagrywania (`runtime.stats.recording`, kontrakt 1.13)~~ zrobione, ~~R12 otwieranie folderu (`recording.openFolder`)~~ zrobione, R13 utwardzanie. Czuwak (zabicie rejestratora bez postępu przez 15 s) jest zrobiony; sync pliku co 5 s świadomie pominięty.

## Co jest sprawdzone

Linuks (WSL), `ffmpeg` 6.1.1, `libx264`, GPU programowe:

- Testy z `fake-ffmpeg` obejmują całą tabelę z D6 i wzajemną niezależność z transmisją: przy wolnym rejestratorze liczniki transmisji (pominięte klatki, `filled`, `dropped`) zostają na 0, a awaria jednej strony nie rusza drugiej.
- E2E z prawdziwym `ffmpeg` (`just e2e-rtmp`): plik to H.264 i AAC, rozmiar i częstotliwość z profilu, kolor (33, 255, 136) czytany jako BT.709 daje (32, 254, 135).
- Zabity `ffmpeg` po 10 s zostawia plik, który dekoduje się w całości (10,00 s, wymagane co najmniej 7 s).
- Obraz i dźwięk w pliku: średnia różnica +2,0 ms przy 30 fps (granica ±8 ms).
- Trzy cykle nagrywania w czasie transmisji do własnego MediaMTX: transmisja zostaje `live`, jej licznik pominiętych klatek zostaje 0.

Windows (RX 9070 XT, AMF, MediaMTX), 16 grudnia 2026:

| Pomiar | Wynik |
| --- | --- |
| `just av-check-win record-stream record-rtmp-killed record-killed record-bridge-killed record-profile fade` | 134 ze 134 punktów |
| `record` 1920x1080, 60 kl./s | 27 z 27, rejestrator 0,64 rdzenia, Bridge 0,57 rdzenia, dźwięk do obrazu −0,5 ms |
| `record` 1920x1080, 30 kl./s | 27 z 27, rejestrator 0,36 rdzenia, Bridge 0,39 rdzenia, dźwięk do obrazu +0,5 ms |
| Transmisja w czasie trzech nagrań | `filledMs`, `droppedMs` i `encoderSkippedFrames` zostają na 0 |
| Zabity rejestrator i zabity Bridge | plik dekoduje się w całości (9,0 z 9,0 s), po 5 s nie ma naszych procesów |
| `just test-win` | bez błędów |

- **Początek.** Pierwsze nagranie po starcie Bridge zaczyna się 0,7–0,9 s po komendzie, bo `ffmpeg` z AMF dopiero się otwiera. Następne zaczynają się po około 0,2 s. Do tego czasu stan to `starting`.
- **Zmiana w teście.** Pierwsza wersja liczyła klatki od komendy i padała przez ten start (577 i 404 klatki). `record` mierzy teraz osobno start (najwyżej 1 s) i odcinek od zmiany sceny do końca (±3 %). `record-stream` i `record-rtmp-killed` nie mają zmiany sceny, więc dopuszczają do 1 s klatek mniej. Uciętego końca pilnuje `record`.
- **Nazwa pliku** ma czas lokalny.

## Czego nie sprawdzono

1. **Opcje sprzętowych koderów.** AMF działa na sprzęcie. NVENC, QSV i VA-API są według dokumentacji i nie były uruchomione.
2. **Rozmiar i jakość prawdziwego obrazu.** Testowa scena jest prawie nieruchoma, więc jej 0,03 GB na godzinę nic nie mówi o grze. Potrzebne nagranie z prawdziwą sceną.
3. **Przepustowość pamięci przy 1080p60** z transmisją i nagraniem naraz. Samo nagranie 1080p60 nadąża. Jeśli prędkość kodera spadnie poniżej 1, konwersja YUV przechodzi na GPU (jak w `stage-7-render.md`), a jakość transmisji nie jest obniżana.
4. **Limit sesji kodera** w NVENC (8 w nowych sterownikach, mniej w starych).
5. **Plik po utracie zasilania.** Matroska bez `fsync` może stracić więcej niż sekundę. Sync pliku co 5 s (R13) pominięto: nie da się go sprawdzić bez odcięcia zasilania, a mógłby spowolnić zapisy `ffmpeg`.
6. **`time` z `local-offset`** zwraca UTC na Linuksie w programie wielowątkowym, więc nazwa pliku ma tam czas UTC.
7. **Dysk wirtualny z limitem** (VHD) dla ręcznego sprawdzenia `disk_low` i `disk_full`. Automatyczne testy wstrzykują wolne miejsce.
8. **Ponad dwie godziny:** sprawdzone dwie godziny (`record-long`, niżej), dłużej nie.

## Wyniki na Windows dla R11 do R13 (17 grudnia 2026)

Drugi Bridge, port 9573, AMF i MediaMTX. Przypadki `record`, `record-stream`, `record-rtmp-killed`, `record-killed`, `record-stalled`, `record-bridge-killed`, `record-profile` i `open-folder`: 159 sprawdzeń, wszystkie przeszły.

- **Statystyki bez transmisji:** 17 z 17 próbek ma `recording`, `bytes` rosną, `skippedFrames` to 0, pola transmisji są puste, `freeBytes` zgadza się z systemem plików. Po `idle` nie przychodzi żadna próbka.
- **Statystyki przy transmisji:** `recording` jest ustawione w czasie każdego z trzech plików i `null` między nimi.
- **Zawieszony rejestrator:** `write_failed` po 32,0 s (limit 34 s), proces znika, liczniki transmisji się nie zmieniają, a nowe nagranie działa.
- **Folder:** dwa żądania dały jedno okno Eksploratora. Folder, którego nie ma, daje `folder_unavailable` i nie powstaje.

Nie sprawdzono: prawdziwie zawieszonego dysku (test zawiesza proces, nie dysk), utraty zasilania, tego, czy Eksplorator wychodzi na wierzch, NVENC i Quick Sync.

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

## Dwie godziny na Windows (19 i 20 grudnia 2026)

`just av-check-win record-long --minutes 120 --fps 30 --size 1920x1080 --allow-running`, wersja z `dev` (7f03dcd), osobny Bridge: **52 z 52.** Nagranie i transmisja przez cały czas.

- Plik 7196,8 s, 46 MB (prawie nieruchoma scena testowa, rozmiar nic nie mówi o grze). Nagranie skończyło się w stanie `idle`, bez błędu.
- Po 30 błysków na początku, w środku i na końcu pliku, każdy z piknięciem. Średnia dźwięk minus obraz 0,4, 1,6 i 1,0 ms; 0 brakujących i 0 podwójnych klatek w 1799 odstępach każdej części.
- Pamięć prywatna Bridge 622,0 do 622,5 MB, uchwyty 474 do 475 po rozgrzewce. `filledMs`, `droppedMs` i pominięte klatki kodera: 0 przez cały czas. Transmisja bez błędu RTMP.
- Rdzenie po rozgrzewce: Bridge 0,43, `ffmpeg` transmisji 0,46, `ffmpeg` nagrania 0,51. Prędkość kodera od 0,917 do 1.

Log: `plans-stage10/win-logs/long-record.log` poza repozytorium.
