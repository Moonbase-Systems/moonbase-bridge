# Etap 6: RTMP z planszą testową

Rozpisanie etapu 6 z [plan.md](./plan.md) (STU-19, STU-31, STU-18). Cel: przycisk Stream w Studio uruchamia w Bridge prawdziwy `ffmpeg`, który publikuje planszę testową i ton na serwer RTMP z dokumentu. Studio pokazuje stan RTMP i liczby wykonania, które zgłasza Bridge. Renderu jeszcze nie ma. Plansza zastępuje Program Output, a w etapie 7 jej miejsce zajmą surowe klatki na stdin.

## Stan

Kroki A–I są zrobione, J częściowo. Sprawdzone:

- testy na atrapie `fake-ffmpeg` (`crates/bridge-encoder/tests/`), także jako binarki Windows (`just test-win`);
- `just e2e-rtmp` na Linuksie: prawdziwy `ffmpeg` 6.1 publikuje na MediaMTX, `ffprobe` widzi H.264 1280×720 i AAC;
- Windows: sonda na `ffmpeg.exe` n8.1.4 znalazła `h264_amf` i `libx264` (NVENC i QSV odrzucone z czytelnym powodem). Ręczna publikacja AMF 1080p29.97 do MediaMTX w WSL: ~4,9 Mb/s, prędkość 1,06x.

Kamień milowy w przeglądarce na Windows sprawdzony 8 grudnia 2026 (punkty 1–9). Zostaje opcjonalny job e2e w CI.

Zmiany względem planu:

- Studio: nowe pola `settings.output` są w Zod opcjonalne, bez `.default(...)`. Domyślne wartości są w `models/stream-output.domain.ts` i w `#[serde(default)]` w Bridge. Stare dokumenty i fixtury się nie zmieniły.
- Ujemny lub zerowy bitrate nie jest `invalid_project`. Model w Bridge sprawdza tylko typ, a sesja odrzuca `stream.start` z `stream_not_configured` i `details.field`. Studio i tak nie zapisze takiej wartości (Zod).
- Doszedł powód `host_not_found` (adres się nie rozwiązuje).
- `-sc_threshold 0` jest tylko w argumentach `libx264`. AMF zgłaszał go jako nieużytą opcję.
- AMF (`-usage lowlatency`) ignorował `-g` i robił jedną klatkę IDR na początku. VLC, który dołączył później, pokazywał pachołek, a `ffprobe` widział obraz 0×0. Teraz AMF dostaje `-forced_idr 1`, a każdy koder `-force_key_frames expr:gte(t,n_forced*K)`. Sprawdzone na żywo: odbiorca, który dołączył po 9 s, widzi 1920×1080.
- Snapshoty argumentów to zwykłe porównania tekstu zamiast `insta`.
- Sonda zostaje przed `bind`: 0,1 s na Linuksie, 4 s na Windows, gdy `ffmpeg.exe` ładuje się ze ścieżki `\\wsl.localhost`. Z lokalnego dysku powinno być szybciej. Do pomiaru w paczce.
- Test przez WebSocket jest w `crates/bridge-encoder/tests/session.rs` (`FfmpegOutput` z atrapą za prawdziwym transportem). Sampler `runtime.stats` ma testy jednostkowe, przez WebSocket nie jest testowany.
- `ffmpeg.exe` to n8.1.4 (BtbN, tag `autobuild-2026-12-03-12-48`), nie 7.1. Tagi autobuild znikają po czasie, więc przy aktualizacji zmieniają się trzy wartości w `justfile`.
- Bridge na Windows nie dociera do MediaMTX w WSL przez `127.0.0.1`. W Studio trzeba wpisać IP WSL z `just rtmp-urls` (opis w `rtmp-dev.md`).
- Panel monitoringu jest w oknie opcji, w zakładce „Pomiar”, a nie w popoverze z paska. Powód błędu RTMP jest w etykiecie stanu transmisji, a podpowiedź „ustaw adres RTMP” w tooltipie „Bridge”.
- Pola transmisji widać tylko przy połączonym Bridge, jak w innych sekcjach „Po Bridge” z etapu 3. Wartości w dokumencie zostają, gdy Bridge zniknie.
- Po teście na Windows (4 grudnia 2026): Studio nie ma pauzy streamu (ADR-009). Studio trzyma kopię roboczą dokumentu w IndexedDB i po F5 ją przywraca, razem z rewizją Bridge, więc nic nie wysyła ponownie. Kontrakt 1.3 dodał `session.state.projectId` i `projectName`: karta z innym projektem nie nadpisze programu w trakcie transmisji.
- `SimulatedOutput` nie wysyła sztucznych liczb. Sampler działa także w symulacji i wysyła CPU i pamięć, a pola `ffmpeg` są `null`.

## Stan wyjściowy

- Port `Output` w `bridge-session` (`driver.rs`): `available()` i `command(OutputCommand)`, raporty przez `Reporter` (`OutputEvent::Live`, `Failed`, `Stopped`, `StopFailed`). Implementacje: `NoOutput`, `SimulatedOutput`.
- `StreamSettings` ma tylko `width`, `height`, `frame_rate` z `settings.outputProfile`.
- `settings.output` w dokumencie to `{ profile?: string }` (Studio: `ProjectOutputSettings`, Bridge: `bridge_project::OutputSettings`). Nie ma adresu, klucza ani bitrate.
- `capabilities.encoders` jest puste. Studio dopuszcza Stream tylko przy `simulated_output`.
- `runtime.stats` jest w kontrakcie od 1.0 (`Measured<T>`, `null` przy braku pomiaru). Nikt go nie wysyła.
- `ErrorCode` nie ma kodu dla nieskonfigurowanej transmisji ani awarii wyjścia.
- Kamień milowy etapów 4–5 w przeglądarce na Windows nie jest jeszcze sprawdzony (krok 0).

## Decyzje

### D1. Ustawienia transmisji w dokumencie

ADR-010 w Studio: adres, klucz, rozdzielczość, klatki i bitrate należą do dokumentu. Rozdzielczości i klatek nie dublujemy: jedna ramka wyjścia to `settings.outputProfile`, a transmisja bierze ten sam kadr (architecture.md, „Program Output”). `settings.output` dostaje:

```ts
output: {
  profile?: string;                    // bez zmian
  destination?: {
    service: 'custom' | 'youtube' | 'twitch';  // preset podpowiada tylko adres w UI
    url: string;                       // rtmp:// albo rtmps://
    streamKey: string;                 // może być pusty (MediaMTX)
  };
  video?: {
    bitrateKbps: number;               // domyślnie 4500
    encoder: string;                   // 'auto' albo id z capabilities.encoders
    keyframeIntervalSec: number;       // domyślnie 2
  };
  audio?: {
    bitrateKbps: number;               // domyślnie 160
  };
}
```

- Pola opcjonalne z domyślnymi w Zod. Bez podbicia `formatVersion`: stary dokument bez pól jest poprawny, a Bridge i tak pomija nieznane pola (ADR-004).
- `destination` brakuje albo `url` jest pusty: transmisja nie jest skonfigurowana (D7).
- Częstotliwość i kanały audio biorą się z `settings.audio`.

### D2. Klucz transmisji

Klucz jest w dokumencie (ADR-010), więc trafia do zapisanego pliku i na loopback. Bridge:

- nigdy nie loguje klucza. Adres w logu i w `details` jest zawsze po `redact()`: `rtmp://host/app/****`;
- nie loguje pełnej linii poleceń `ffmpeg`, tylko argumenty po `redact()`.

Klucz jest w argumentach procesu `ffmpeg`, więc inny proces tego samego użytkownika może go odczytać. Akceptujemy to na maszynie operatora. `ffmpeg` nie czyta adresu wyjścia ze stdin, a obejście (lokalny proxy RTMP) nie mieści się w terminie.

Studio: pole hasła z przełącznikiem „pokaż”, bez klucza w logach i w tooltipach.

### D3. Wejście etapu 6: plansza testowa

```
-re -f lavfi -i testsrc2=size={W}x{H}:rate={R}
-re -f lavfi -i sine=frequency=1000:sample_rate={SR}
```

- `-re` na obu wejściach, bo `lavfi` bez niego generuje szybciej niż czas rzeczywisty.
- `crates/bridge-encoder` ma enum `Input { TestPattern, RawPipe }`. Etap 6 implementuje tylko `TestPattern`, ale budowanie argumentów i zatrzymanie (D6) już rozróżniają warianty. Etap 7 dopisuje `RawPipe` (`-f rawvideo -pix_fmt rgba -s WxH -r R -i pipe:0`).
- Liczba klatek z `f64` na ułamek: 23.976 → `24000/1001`, 29.97 → `30000/1001`, 59.94 → `60000/1001`, reszta przez `round(fps * 1000)/1000` po skróceniu. Funkcja w `rate.rs`, testy tabelaryczne.

### D4. Argumenty wyjścia

Wspólne:

```
-hide_banner -loglevel warning -nostats -progress pipe:1 -stats_period 1
... wejścia ...
-map 0:v -map 1:a
-vf scale=out_color_matrix=bt709:out_range=tv -colorspace bt709 -color_primaries bt709 -color_trc bt709
{koder wideo}
-b:v {B}k -maxrate {B}k -bufsize {2B}k -g {round(R*K)} -keyint_min {round(R*K)} -sc_threshold 0
-c:a aac -b:a {A}k -ar {SR} -ac {CH}
-f flv -flvflags no_duration_filesize {url}/{key}
```

Koder wideo:

| Koder | Argumenty |
| --- | --- |
| `libx264` | `-c:v libx264 -preset veryfast -tune zerolatency -profile:v high -pix_fmt yuv420p` |
| `h264_nvenc` | `-c:v h264_nvenc -preset p4 -tune ll -rc cbr -profile:v high -pix_fmt yuv420p` |
| `h264_qsv` | `-c:v h264_qsv -preset veryfast -profile:v high -pix_fmt nv12` |
| `h264_amf` | `-c:v h264_amf -usage lowlatency -quality speed -rc cbr -profile:v high -pix_fmt yuv420p` |
| `h264_vaapi` | `-vaapi_device /dev/dri/renderD128 -c:v h264_vaapi -rc_mode CBR` (filtr `format=nv12,hwupload` idzie za `scale` w tym samym `-vf`) |

- Kolor: `ffmpeg` bez tych opcji liczy RGB→YUV macierzą BT.601 i nie znakuje strumienia, a odtwarzacze czytają nieoznaczone HD jako BT.709. Zieleń MoonBase (33, 255, 136) docierała jako (14, 225, 133). Z `scale=out_color_matrix=bt709:out_range=tv` i znacznikami dociera jako (32, 254, 135). Jeden `-vf` (VA-API dokłada upload po `scale`). ADR-012.
- Budowanie argumentów to czysta funkcja `build_args(&EncoderJob) -> Vec<OsString>`. Testy snapshotów (`insta`) dla każdego kodera i 29.97.
- Złączenie adresu: `url` bez końcowego `/`, potem `/{key}`. Pusty klucz: sam `url`.
- Argumenty dostrajamy przy pierwszym teście na NVENC i QSV. Tabela w tym dokumencie zostaje źródłem prawdy.

### D5. Kiedy publikacja jest `live`

`ffmpeg` nie zgłasza wprost, że RTMP się połączył. Przyjmujemy:

- `Live`: pierwszy blok `-progress` z `progress=continue` i `total_size > 0`. Wtedy muxer FLV zapisał już dane do gniazda.
- `Failed`: proces skończył się przed `Live` albo minęło 10 s (`CONNECT_TIMEOUT`) bez `Live`. Po przekroczeniu czasu Bridge zatrzymuje proces (D6).
- Po `Live` każde zakończenie procesu, którego Bridge nie zlecił, to `Failed` (`live → error`).

Bez automatycznego ponownego łączenia w tym etapie. `error → connecting` robi operator przyciskiem „Wznów” (kontrakt już to ma). Ponawianie z backoffem może przyjść później jako opcja, bez zmiany stanów.

### D6. Cykl życia procesu

- Start: `tokio::process::Command` z `stdin`, `stdout`, `stderr` jako `piped()`, `kill_on_drop(true)`. Na Windows `creation_flags(CREATE_NO_WINDOW)`. Bez tego wydanie Bridge (bez konsoli, ADR-001) otwiera okno konsoli `ffmpeg`.
- Zatrzymanie: `q\n` na stdin dla `TestPattern`, zamknięcie stdin dla `RawPipe` (etap 7). Czekamy 5 s (`STOP_GRACE`), potem `kill()`. `Stopped` po wyjściu procesu, `StopFailed` tylko gdy `kill()` zwróci błąd.
- Pokolenie: każda komenda podbija licznik jak w `SimulatedOutput`. Raport zadania ze starego pokolenia (np. wyjście procesu po `stream.stop`, a przed nowym `stream.start`) jest odrzucany w adapterze, zanim dotrze do sesji.
- Pauza: kończy proces tak jak stop, ale raportuje nic (sesja już jest w `paused`). Wznowienie: nowy proces z tymi samymi ustawieniami (D8).
- Zamknięcie Bridge (sygnał): łagodne zatrzymanie z tym samym limitem 5 s przed wyjściem z `main`.
- Osierocony `ffmpeg`, gdy Bridge padnie: na Windows Job Object z `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, na Linuksie `PR_SET_PDEATHSIG` w `pre_exec`. Oba wymagają `unsafe` z komentarzem `// SAFETY:` w małym module `child_guard.rs`. Bez tego transmisja leci dalej po awarii Bridge, a następny start trafia w zajęty klucz.

### D7. Kody błędów: kontrakt 1.2

Dwie nowe wartości `ErrorCode` i znaczenie `details`. Dodanie wartości enuma traktujemy jak minor, pod warunkiem że Studio czyta nieznany `code` jako błąd ogólny (do sprawdzenia w `infrastructure/bridge/server-frame.ts` przed zmianą).

| `code` | Gdzie | Kiedy |
| --- | --- | --- |
| `stream_not_configured` | odpowiedź na `stream.start` | brak `destination` albo pusty / niepoprawny `url` (schemat inny niż `rtmp`, `rtmps`). `details.field` |
| `output_failed` | `rtmp.state.error` | proces `ffmpeg` nie wystartował, skończył się albo nie połączył |

`output_failed.details`:

```json
{ "reason": "connection_refused", "exitCode": 1, "encoder": "h264_nvenc", "url": "rtmp://127.0.0.1:1935/live/****", "stderr": ["…ostatnie linie…"] }
```

`reason` to stabilny ciąg: `ffmpeg_missing`, `spawn_failed`, `connect_timeout`, `connection_refused`, `auth_failed`, `encoder_failed`, `exited`. Klasyfikacja po ostatnich 30 liniach stderr (`Connection refused`, `Input/output error`, `401`/`403`/`Unauthorized`, `Error while opening encoder`, `Cannot load nvcuda`/`No capable devices`). Nieznane: `exited`. Studio buduje tekst z `reason`, linie stderr idą do logu.

`CONTRACT_VERSION` 1.2, `just schema`, przykłady `rtmp-state-error.json`, `error-stream-not-configured.json`, `pnpm bridge:types` w Studio.

### D8. Ustawienia w trakcie transmisji

- `stream.start` zamraża `StreamSettings` z wczytanego dokumentu. `stream.resume` (także po `error`) używa zamrożonych ustawień, bo FR-03 mówi, że wznowienie nie wymaga ponownej konfiguracji.
- `project.update` w `running` zmieniający `settings.output` albo `outputProfile` nie rusza procesu. Bridge loguje `info` „zmiana ustawień transmisji wejdzie przy następnym starcie”. Studio pokazuje przy polach podpowiedź, gdy sesja jest `running`.

### D9. Wybór kodera

- Przy starcie Bridge sonda w tle: `ffmpeg -hide_banner -encoders`, potem dla każdego kandydata z listy krótkie kodowanie próbne (`-f lavfi -i color=s=256x144:d=0.2 -frames:v 3 -c:v X -f null -`, limit 5 s, równolegle). Lista kodera to nie dowód, że działa: `h264_nvenc` jest w każdym buildzie, także bez karty NVIDIA.
- Kandydaci: Windows `h264_nvenc`, `h264_qsv`, `h264_amf`, `libx264`. Linux `h264_nvenc`, `h264_vaapi`, `libx264`.
- Wynik w `capabilities.encoders` (`EncoderInfo { id, name, hardware }`), w kolejności preferencji. Sonda kończy się przed `Server::bind`, z łącznym limitem 6 s i logiem czasu. Kropka w Studio zapala się wtedy chwilę później, ale `bridge.hello` zostaje statyczne. Jeśli to przeszkadza, `Config.capabilities` przejdzie na `watch` i `bridge.hello` dostanie listę z chwili połączenia (do decyzji po pomiarze na Windows).
- `encoder: "auto"`: pierwszy z listy. Id spoza listy: `libx264` i `warn`. Pusta lista albo brak `ffmpeg`: `Output::available() == false`, `stream.start` odpowiada `not_supported` z `details.reason = "ffmpeg_missing"`.
- Bez ponowienia z `libx264` po awarii kodera sprzętowego w trakcie łączenia. `encoder_failed` mówi operatorowi, co zmienić. Do rozważenia po testach na sprzęcie.

### D10. Lokalizacja `ffmpeg`

Kolejność: `--ffmpeg <ścieżka>` / `MOONBASE_BRIDGE_FFMPEG`, potem `ffmpeg(.exe)` obok pliku wykonywalnego Bridge, potem `PATH`. Wersja z `ffmpeg -version` w logu przy starcie. Minimalna wersja 6.0 (`-stats_period`, `-flvflags`), starsza to `warn`.

### D11. Liczby wykonania

- `-progress pipe:1` co sekundę (`-stats_period 1`). Parser to czysta funkcja nad liniami `klucz=wartość`, blok kończy `progress=continue|end`. Pola: `fps`, `bitrate` (`4500.1kbits/s` albo `N/A`), `speed` (`1.00x` albo `N/A`), `drop_frames`, `total_size`. `N/A` to `None`.
- `sysinfo`: CPU i pamięć Bridge plus procesu `ffmpeg`, zsumowane. `cpuPercent` w skali całej maszyny (0–100), czyli `cpu_usage() / liczba rdzeni`. Opis pola w kontrakcie dostaje to zdanie (bez zmiany typu).
- `runtime.stats` wysyła osobne zadanie (`StatsSampler`) co sekundę, gdy sesja jest `running` albo `stopping`. W `paused` i `error` pola `ffmpeg` są `null`, CPU i pamięć zostają. Liczby nie przechodzą przez `Session`, bo to nie stan. Sampler czyta `watch<EncoderProgress>` z adaptera i `watch<SessionState>`, który `SessionApp` wystawia obok `project()`.
- `runtime.stats` nie wchodzi do snapshotu. Nowa karta dostaje pierwszą próbkę po najwyżej sekundzie.

### D12. Co zostaje z `--simulate-output`

Flaga zostaje do pracy nad Studio bez `ffmpeg`. Wybór wyjścia w `main.rs`: `--simulate-output` → `SimulatedOutput`, inaczej `FfmpegOutput` (który sam zgłasza `available() == false` bez `ffmpeg`). `NoOutput` zostaje do testów.

## Kroki

Każdy krok da się zmergować osobno, z zielonym CI. Szacunki zakładają jedną osobę.

### 0. Domknięcie etapów 4–5 (0,5 dnia)

- [ ] Kamień milowy 4–5 w przeglądarce na Windows (`just run-win --simulate-output`). Bez tego błędy Studio z etapu 5 wyjdą dopiero w etapie 6 i trudniej je będzie rozdzielić.
- [ ] Merge `feature/project-session`.

### A. Dokumenty i kontrakt 1.2 (Bridge) (0,5 dnia)

- [ ] `contract.md`: D7, opis `cpuPercent` (D11), zdanie o zamrożonych ustawieniach (D8), `capabilities.encoders` wypełnione od 1.2.
- [ ] ADR-003: lokalizacja `ffmpeg` (D10), sonda koderów (D9), zatrzymanie i strażnik procesu (D6). Nowy ADR-008: klucz transmisji (D2).
- [ ] `architecture.md`: `bridge-encoder` z „planowanych” do tabeli crate'ów, `FfmpegOutput` na schemacie sesji.
- [ ] `ErrorCode::StreamNotConfigured`, `ErrorCode::OutputFailed`, `CONTRACT_VERSION` 1.2, `just schema`, nowe przykłady.
- [ ] Studio: sprawdzenie, że nieznany `code` nie łamie `server-frame.ts`, potem `pnpm bridge:types`.

### B. Studio: ustawienia transmisji w dokumencie, FR-02 (1–1,5 dnia)

- [ ] `ProjectOutputSettings` i `projectFileSchema` według D1. Domyślne wartości w Zod, bez podbicia `formatVersion`. Test: dokument v4 bez nowych pól przechodzi i dostaje domyślne.
- [ ] Komenda domeny `updateOutputSettings` (undo i redo jak inne ustawienia projektu), więc zmiana idzie do Bridge przez istniejące `project.update`.
- [ ] Formularz „Transmisja” w ustawieniach projektu:
  - usługa: Własny / YouTube (`rtmp://a.rtmp.youtube.com/live2`) / Twitch (`rtmp://live.twitch.tv/app`); usługa wypełnia adres, operator może go zmienić;
  - adres serwera, walidacja `rtmp://` / `rtmps://`;
  - klucz jako pole hasła z „pokaż” (D2);
  - bitrate wideo i audio, interwał klatki kluczowej;
  - koder: „Automatycznie” plus lista z `capabilities.encoders`; bez Bridge tylko „Automatycznie” i zapisany id;
  - rozdzielczość i klatki tylko do odczytu z odnośnikiem do ramki wyjścia;
  - przy sesji `running` podpowiedź z D8.
- [ ] `pnpm bridge:fixtures`: nowa fixtura `output-rtmp.json` (pełne `settings.output`), reszta przegenerowana.

### C. `bridge-project`: model ustawień (0,5 dnia)

- [ ] `OutputSettings` z `destination`, `video`, `audio` według D1, z `#[serde(default)]` równymi Zod. `service` jako enum z `Unknown`.
- [ ] Testy: `output-rtmp.json` daje oczekiwane wartości, fixtury bez pól dają domyślne, `bitrateKbps` ujemne lub nie-liczba to `invalid_project` ze ścieżką.

### D. `bridge-encoder`: czyste części (1 dzień)

- [ ] Crate `crates/bridge-encoder`, zależy od `bridge-contract`. Bez tokio w modułach czystych.

```
crates/bridge-encoder/src
├── lib.rs        # EncoderJob, Input, EncoderId, redact()
├── args.rs       # build_args (D4)
├── rate.rs       # fps → ułamek (D3)
├── progress.rs   # parser -progress (D11), EncoderProgress
├── classify.rs   # stderr + kod wyjścia → reason (D7)
├── select.rs     # kandydaci per OS, wybór z "auto" i fallback (D9)
├── locate.rs     # szukanie ffmpeg (D10)
├── probe.rs      # sonda koderów (proces)
├── process.rs    # FfmpegProcess: spawn, czytanie stdout/stderr, zatrzymanie (D6)
└── child_guard.rs # Job Object / PDEATHSIG
```

- [ ] Testy: `build_args` (snapshoty `insta` per koder, 29.97, pusty klucz, `rtmps`), `rate` (tabela), `progress` (nagrane wyjście `ffmpeg` 6 i 7, `N/A`, blok `end`, ucięta linia), `classify` (nagrane stderr dla każdego `reason`), `redact` (adres z kluczem, bez klucza, z `?query`), `select`.
- [ ] Nowe zależności przez `cargo deny`: `insta` (dev), `sysinfo`, na Windows `windows` z cechą `Win32_System_JobObjects`, na Linuksie `libc` (lub `nix`).

### E. `bridge-encoder`: proces i `FfmpegOutput` (1,5 dnia)

- [ ] `FfmpegProcess`: zadania czytające stdout (progress → `watch<EncoderProgress>`, wykrycie `Live` według D5) i stderr (pierścień 30 linii, przekazanie do `tracing` na `debug`, linie z `error` na `warn`).
- [ ] `FfmpegOutput: Output` w `bridge-encoder` (cecha `session`, zależność od `bridge-session`) albo w `moonbase-bridge`, jeśli zależność w tę stronę przeszkadza. `command()` nie blokuje, tylko wysyła do zadania aktora, które trzyma proces i pokolenie (D6).
- [ ] Atrapa `ffmpeg` do testów: binarka `fake-ffmpeg` w `crates/bridge-encoder/tests/` (albo `[[bin]]` z `required-features = ["test-support"]`). Scenariusz z argumentu albo zmiennej środowiska: `live`, `refuse`, `exit-after-live`, `hang-on-q`, `slow-connect`. Wypisuje bloki `-progress` jak prawdziwy proces.
- [ ] Testy na atrapie, bez sieci i bez prawdziwego `ffmpeg`, także w `just test-win`:
  - start → `Live` po pierwszym bloku z `total_size > 0`;
  - `refuse` → `Failed(connection_refused)`;
  - `slow-connect` → `Failed(connect_timeout)` i zabity proces;
  - `exit-after-live` → `Failed(exited)`;
  - stop → `q` → `Stopped`; `hang-on-q` → `kill` po `STOP_GRACE` → `Stopped`;
  - pauza → proces znika, brak raportu; wznowienie → nowy proces, te same argumenty;
  - raport starego pokolenia nie dociera do sesji;
  - brak pliku `ffmpeg` → `available() == false`.

### F. `bridge-session`: pełne ustawienia transmisji (0,5 dnia)

- [ ] `StreamSettings` rośnie o `destination`, `video_bitrate_kbps`, `audio_bitrate_kbps`, `keyframe_interval_sec`, `encoder`, `sample_rate`, `channels`.
- [ ] `stream.start` bez `destination` albo z pustym / złym `url` → `stream_not_configured`, sesja bez zmian.
- [ ] Sesja trzyma ustawienia z ostatniego `stream.start`. `OutputCommand::Resume` dalej bez danych, bo adapter pamięta zamrożone ustawienia (D8). Test: `project.update` z nowym adresem w `running`, potem `pause` i `resume`, adapter dostaje stary adres.
- [ ] `SessionApp::session_state()` → `watch::Receiver<SessionState>` dla samplera (D11).
- [ ] Testy tabelaryczne z etapu 5 dostają przypadki `stream_not_configured`.

### G. Binarka: wpięcie (1 dzień)

- [ ] CLI: `--ffmpeg` / `MOONBASE_BRIDGE_FFMPEG`. Test parsowania.
- [ ] Start: `locate` → `ffmpeg -version` (log) → sonda koderów (D9) → `Capabilities.encoders` → `Server::bind`. Brak `ffmpeg` to `warn` i działający Bridge bez wyjścia.
- [ ] `App` dostaje wariant `Ffmpeg(SessionApp<FfmpegOutput>)` (D12).
- [ ] `StatsSampler`: zadanie co sekundę, `sysinfo` z odświeżaniem tylko dwóch PID (Bridge i `ffmpeg`), publikacja `runtime.stats` przez `Publisher` według D11.
- [ ] Zamknięcie: `shutdown` czeka na łagodne zatrzymanie `ffmpeg` (D6) przed `bridge stopped`.
- [ ] Test integracyjny w `moonbase-bridge/tests/` przez WebSocket z atrapą `ffmpeg` (`--ffmpeg` wskazuje `fake-ffmpeg`): `session.load` z `output-rtmp.json` → `stream.start` → `connecting` → `live` → kilka `runtime.stats` z liczbami → `pause` → `paused`, `runtime.stats` z `fps: null` → `resume` → `live` → `stop` → `ready` + `idle`. Osobno: `refuse` → `rtmp.state error` z `output_failed`, a Bridge odpowiada na kolejne komendy.

### H. Windows: `ffmpeg.exe` (0,5 dnia)

- [ ] `just fetch-ffmpeg-win`: pobiera przypiętą wersję buildu GPL z BtbN (`ffmpeg-n7.1-latest-win64-gpl`), sprawdza SHA-256 z `justfile`, rozpakowuje do `target/ffmpeg/win64/`. Pliku nie ma w repozytorium.
- [ ] `run-win` i `test-win` kopiują `ffmpeg.exe` obok `moonbase-bridge.exe` (D10).
- [ ] Licencja: build GPL (z `libx264`) dołączony jako osobny program. Do paczki w etapie 10 idą `LICENSE` FFmpeg i adres źródeł. Zapisane w ADR-003, decyzja o paczce nie blokuje etapu 6.
- [ ] Sprawdzenie na Windows: brak okna konsoli przy wydaniu (`build-win-release`), `ffmpeg.exe` znika po `taskkill /F` na Bridge (Job Object).
- [ ] Linux: `sudo apt install ffmpeg` w README, wersja ≥ 6.0.

### I. Studio: transmisja i monitoring, STU-18 (1–1,5 dnia)

- [ ] `canPublish` w `stream-controls.ts`: `capabilities.encoders` niepuste albo `simulated_output`. Plakietka „symulacja” zostaje dla `simulated_output`.
- [ ] Stream nieaktywny z podpowiedzią, gdy `settings.output.destination` jest puste (ta sama reguła co D7 po stronie Bridge, sprawdzana w `application/`, testy). `stream_not_configured` z Bridge i tak pokazuje komunikat.
- [ ] Teksty błędów z `output_failed.details.reason` w tooltipie wskaźnika RTMP: „Serwer odrzucił połączenie”, „Zły klucz transmisji”, „Koder {encoder} nie działa na tym komputerze”, „Brak FFmpeg”, „Przekroczono czas łączenia”. Nieznany `reason`: „Transmisja przerwana”.
- [ ] `bridge-connection.store`: ostatnia próbka `runtime.stats` i pierścień 60 próbek. Kasowane przy rozłączeniu i przy `ready`.
- [ ] `application/runtime-monitor.ts`: czysta funkcja z próbki i stanu na wiersze panelu z oceną `ok` / `warn` / `bad`: FPS względem `outputProfile.frameRate` (warn < 95 %, bad < 80 %), `speed` (warn < 0,98), przyrost `droppedFrames`, CPU (warn > 80 %). `null` to pusty wiersz „—”, nie zero. Brak próbki przez 3 s w `running`: „brak danych”.
- [ ] Panel monitoringu: popover z wskaźnika RTMP w `StudioTopBar.vue` (FPS, bitrate, speed, zgubione klatki, CPU, pamięć, czas od `since`, koder), wykres bitrate z pierścienia. Bez Bridge panel nie istnieje.

### J. Kamień milowy i testy końcowe (0,5–1 dzień)

- [ ] `just e2e-rtmp` (Linux, lokalnie): `rtmp-up`, Bridge z prawdziwym `ffmpeg`, klient WebSocket z testu integracyjnego, potem `ffprobe rtmp://127.0.0.1:1935/live/moonbase` sprawdza rozdzielczość, klatki i obecność audio. Test oznaczony `#[ignore]`, uruchamiany receptą.
- [ ] Opcjonalny job CI na Ubuntu: `apt install ffmpeg`, binarka MediaMTX, `just e2e-rtmp`. Jeśli job jest niestabilny, zostaje ręczny.
- [x] `plan.md`: punkty etapu 6 odhaczone, odnośnik do tego dokumentu. Kamień milowy w przeglądarce odhaczony 8 grudnia 2026.

## Kamień milowy

Bridge na Windows (`just run-win`, bez `--simulate-output`) z `ffmpeg.exe` obok, MediaMTX w WSL, Studio w przeglądarce na hoście, VLC na Windows z adresem z `just rtmp-urls`.

1. Log Bridge: wersja `ffmpeg`, lista koderów z sondy. Studio pokazuje je w polu „Koder”.
2. Studio: adres z `just rtmp-urls` (IP WSL, np. `rtmp://172.30.x.x:1935/live`), klucz `moonbase`. `127.0.0.1` z procesu Windows nie dochodzi do MediaMTX w WSL. Stream → `connecting` → `live`. VLC pokazuje `testsrc2` w rozdzielczości i klatkażu ramki wyjścia, słychać ton 1 kHz.
3. Panel monitoringu: FPS bliski docelowemu, bitrate bliski ustawionemu, `speed` ≈ 1,0x, CPU i pamięć niepuste.
4. Stop: VLC traci obraz, sesja wraca do `ready`, RTMP do `idle`, `ffmpeg.exe` znika. Studio nie ma pauzy strumienia (ADR-009). „Wznów” jest w punkcie 5, po błędzie RTMP.
5. `just rtmp-down` w trakcie `live`: `error` z „Serwer odrzucił połączenie” albo „Transmisja przerwana”. Bridge żyje. `just rtmp-up`, „Wznów” → `live`.
6. Zły klucz na serwerze z autoryzacją albo zły adres: `error` z czytelnym tekstem, w logu adres bez klucza.
7. Koder sprzętowy (jeśli maszyna go ma) i `libx264`: oba nadają.
8. Stop: `ffmpeg.exe` znika z Menedżera zadań w ciągu 5 s. `taskkill /F` na Bridge w trakcie `live`: `ffmpeg.exe` też znika.
9. Przeładowanie karty w `live`: Studio wraca do `live`, panel dostaje próbki po sekundzie.

## Poza etapem

- Render i surowe klatki na stdin (etap 7). `Input::RawPipe` jest tylko zapowiedziany.
- Miks programu zamiast `sine` (etap 9).
- Automatyczne ponowne łączenie z backoffem.
- Kilka celów naraz (multistream), nagrywanie (etap 10).
- Paczka release z `ffmpeg.exe` i licencją (etap 10).

## Otwarte pytania

- **Sonda przed `bind`.** Ile trwa na Windows z trzema koderami sprzętowymi. Powyżej ~2 s przechodzimy na `watch` w `Config.capabilities` (D9).
- **Nieznany `ErrorCode` w Studio.** Jeśli generowane typy odrzucają nieznaną wartość, kontrakt 1.2 łamie starsze Studio. Wtedy zamiast nowych kodów: `internal` z `details.reason` i nowe kody dopiero w 2.0.
- **`rtmps`.** Build BtbN ma TLS. Do sprawdzenia na YouTube przed oddaniem (Twitch i YouTube przyjmują też zwykłe `rtmp`).
- **Wybór kodera per maszyna.** `encoder` jest w dokumencie, a koder zależy od komputera. Projekt przeniesiony na inną maszynę dostaje fallback na `libx264` z `warn`. Jeśli to za mało, id kodera przechodzi do ustawień Bridge, a dokument trzyma tylko „auto” / „programowy”.

## Zadania w Linearze

| Zadanie | Repo | Kroki | Zależy od |
| --- | --- | --- | --- |
| Kamień milowy 4–5 w przeglądarce | Bridge, Studio | 0 | — |
| Kontrakt 1.2 i dokumenty etapu 6 | Bridge, Studio (typy) | A | 0 |
| Ustawienia transmisji w dokumencie (FR-02) | Studio | B | A |
| Model `settings.output` | Bridge | C | B (fixtura) |
| `bridge-encoder`: argumenty, progress, klasyfikacja | Bridge | D | A |
| `bridge-encoder`: proces, `FfmpegOutput`, atrapa | Bridge | E | D |
| Sesja: pełne ustawienia transmisji | Bridge | F | C |
| Wpięcie w binarkę, liczby wykonania (STU-31) | Bridge | G | E, F |
| `ffmpeg.exe` na Windows | Bridge | H | G |
| Panel monitoringu i błędy RTMP (STU-18) | Studio | I | A, G |
| Kamień milowy i e2e | Bridge, Studio | J | H, I |

D i E idą równolegle z B i C. I da się zacząć na `--simulate-output`, gdy `SimulatedOutput` zacznie wysyłać sztuczne `runtime.stats` (jedna linijka w G, warto ją zrobić na początku G). Łącznie ok. 8–10 dni pracy jednej osoby, przy terminie 18 grudnia na etapy 6–9 to dużo: jeśli trzeba ciąć, pierwsze odpadają sonda koderów sprzętowych (zostaje `libx264`), Job Object i job e2e w CI.
