# Linux: plan implementacji

Cel: Bridge na Linuksie robi to samo co na Windows (ADR-001). Plan obejmuje całość: kamery, ekran i okna, dźwięk, realizatora, zasobnik, skróty, paczkę i strony internetowe.

**Stan na 25 grudnia 2026:** zakres potwierdzony przez właściciela („wszystkie punkty”). Części L0–L7 są zrobione i mają testy automatyczne. Na prawdziwym Linuksie sprawdza Mateusz według [linux-trial.md](./linux-trial.md).

## Części i kolejność

| Część | Zakres | Zależy od | Bez pulpitu sprawdzi się |
| --- | --- | --- | --- |
| L0 | Zależności, CI, moduł `src/linux/`, cechy zamiast `cfg!(windows)` | | wszystko |
| L1 | Kamery V4L2: lista, sesja, podgląd (STU-65) | L0 | lista, konwersje, błędy |
| L2 | Ekran i okna: portal i PipeWire, `screen.pick`, przycisk w Studio (STU-66) | L0 | tokeny, stany z atrapą portalu, strumień z prywatnego PipeWire |
| L3 | Dźwięk: lista, mikrofony, dźwięk systemu, odsłuch | L0 | całość na prywatnym PipeWire z wirtualnymi węzłami |
| L4 | Realizator, `mixer.set`, dźwięk filmów i nakładek | L3 | cechy i testy miksu |
| L5 | Zasobnik, skróty globalne, autostart, folder nagrań, karta VA-API | L0 | model menu, wybór karty |
| L6 | Paczka, wydanie, link w Studio | L1–L5 | instalacja i odinstalowanie w katalogu tymczasowym |
| L7 | Strony internetowe w osobnym procesie | L6 | całość na renderze programowym |

L1, L2 i L3 używają innych plików i mogą iść równolegle po L0. Wspólne są tylko `lib.rs`, `linux/mod.rs` i `main.rs`: L0 zakłada w nich puste miejsca. L7 jest ostatnie, bo jest największe i niczego nie blokuje: pierwsze wydanie może wyjść bez niego.

## Decyzje dla nowych części

Rozdziały od „Zanim zaczniesz” do „Sprawdzenie” opisują L0–L2 (dawne H1–H4) i pozostają w mocy z poprawkami:

- Kontrakt `dev` jest już 1.21, więc `screen.pick` wchodzi w **1.22**.
- Libclang z WSL (`libclang1-18`) wystarcza, `libclang-dev` jest potrzebne tylko w CI. Sprawdzone 25 grudnia 2026: `ashpd` 0.14.3, `pipewire` 0.10.1, `v4l` 0.14.0 i `ksni` 0.3.9 budują się na Ubuntu 24.04. `set_timeout` w `v4l` istnieje.
- Pytania 1, 3, 5, 6 i 7 z końca planu są przyjęte zgodnie z zaleceniem. Pytanie 2: testuje Mateusz. Pytanie 4: lista audio wchodzi w L3.

### L3: dźwięk

- **Odstępstwo od planu:** każda sesja, wyjście i lista urządzeń ma własne połączenie z PipeWire i własny wątek, zamiast jednego wspólnego. Awaria albo restart demona dotyczy wtedy jednego miejsca. Własne strumienie Bridge rozpoznaje po znaczniku instancji i numerze procesu, nie po połączeniu.
- Urządzenie to `node.name`. Wejścia: `Audio/Source`, wyjścia: `Audio/Sink`, domyślne z metadanych `default`.
- Mikrofon: strumień z `target.object`, F32, natywna liczba kanałów, do istniejącego `AudioSink`. Czas pakietu z `pw_stream_get_time_n`, przeliczony na `MediaClock`.
- Odsłuch: implementacja `AudioOutputFactory`. `OutputFeed::fill` już dziś nie alokuje i nie blokuje, więc może działać w wątku czasu rzeczywistego PipeWire.
- **Dźwięk systemu bez odsłuchu Bridge:** własny węzeł przechwytywania, do którego Bridge łączy porty każdego strumienia `Stream/Output/Audio` poza strumieniami własnego procesu. Nowe strumienie dochodzą z rejestru. To odpowiednik „process loopback z wykluczeniem” z Windows.
- **Zapas:** monitor domyślnego ujścia (`stream.capture.sink`). Wtedy Bridge ustawia `LoopbackState`, a mikser już dziś trzyma dźwięk systemu z dala od odsłuchu.
- Priorytet: PipeWire sam daje go swoim wątkom przez rtkit. Wątek miksera próbuje tego samego, a bez zgody systemu działa dalej.

### L4: realizator

Bez nowego kodu realizatora. Warunek `cfg!(windows)` w `AudioSetup::new` (`main.rs`) zamienia się na pytanie do platformy, czy dźwięk działa. Od niego zależą `audio_mix`, `mixer_control`, `audio_monitor`, `director`, `system_audio`, `visual_audio` i `overlay_sounds`. Testy z `cfg!(windows)` dostają ten sam warunek.

### L5: pulpit

- **Zasobnik:** `ksni` (StatusNotifierItem), czysty Rust przez D-Bus. Model menu, teksty i kontroler w `bridge-tray` są wspólne. GNOME pokazuje ikonę tylko z rozszerzeniem AppIndicator, więc brak zasobnika nie jest błędem.
- **Aktualizacja:** tylko informacja i otwarcie strony wydania. `UpdateView::Available { install: false }` już to obsługuje.
- **Skróty globalne:** portal GlobalShortcuts (`ashpd`). Działa w KDE Plasma i w GNOME od 48. Klawisze przydziela użytkownik w oknie systemu, więc wynik `set` mówi, które skróty system przyjął. Bez portalu cecha nie jest ogłaszana.
- **Folder nagrań:** `xdg-open` na istniejącym folderze, z tymi samymi kontrolami co na Windows.
- **VA-API:** próba kodowania na każdym `/dev/dri/renderD*`, pierwszy działający zostaje. Dziś `renderD128` jest wpisany na stałe w `encoders.rs`.

### L6: paczka

- `moonbase-bridge-{wersja}-linux-{x64,arm64}.tar.gz` ze skryptem `install.sh`: instalacja do `~/.local` bez praw administratora, skrót w menu, ikona i jednostka `systemd --user`. Ten sam skrypt odinstalowuje. Działa tak samo na Arch, Fedorze i Ubuntu.
- `ffmpeg` pochodzi z systemu (ADR-003), a skrypt mówi, gdy go brakuje.
- Budowanie na Ubuntu 24.04, więc potrzebny jest glibc 2.39 (Ubuntu 24.04, Fedora 40, Debian 13 i nowsze).
- Informacje o licencjach z `tools/notices.mjs` obejmują też drzewo zależności Linuksa.
- Studio: `bridge-release.ts` i `bridge-download.ts` znają dziś tylko `windows-x64-setup.exe`. Dostają paczki dla Linuksa.

### L7: strony internetowe

- **CEF**, crate `cef` (Apache-2.0 albo MIT). Ma obraz poza ekranem i dźwięk strony. WebKitGTK jest związany z widżetami GTK, a drogi do obrazu poza ekranem nie potwierdzono.
- **Osobny proces** `moonbase-bridge-browser`. Awaria silnika nie kończy transmisji (ryzyko opisane w ADR-014), a CEF i tak potrzebuje własnego programu dla procesów potomnych.
- Klatki idą przez pamięć współdzieloną (`memfd`), polecenia i zdarzenia przez gniazdo Unix. Po stronie Bridge to zwykła sesja `Cpu(DeviceMemory)`.
- **Silnik pobiera się na żądanie** przez `bridge-modules`, jak pakiet twarzy: przypięty adres, rozmiar i SHA-256. Paczka Bridge nie rośnie o silnik.
- Zasady dla stron z `stage-10-browser.md` obowiązują w całości i są testowane pojedynczo. Limity stron i pikseli są już wspólne (`browser.rs`).
- Ograniczenia: standardowe buildy CEF nie odtwarzają H.264 ani AAC. Ktoś musi śledzić wydania Chromium i podnosić przypiętą wersję.
- Wymaga nowego ADR, bo ADR-014 na razie odrzuca CEF.

**Zrobione 25 grudnia 2026** ([ADR-022](./decisions.md), [stage-10-browser.md](./stage-10-browser.md#on-linux)). Pakiet `browser` to 340 MB do pobrania i 330 MB na dysku, tylko x64. Strona nie ma WebGL. Jej dźwięk jest w miksie od 26 grudnia ([ADR-024](./decisions.md)). Zostaje: przycisk w Studio, który pobiera pakiet `browser`, i próba na Ubuntu, które domyślnie nie pozwala na piaskownicę silnika.

## Zanim zaczniesz

### Środowisko

WSL ma `libpipewire-0.3-dev` 1.0.5, `libspa-0.2-dev` i `pkg-config`. Nie ma libclang, a `pipewire-sys`, `libspa-sys` i `v4l2-sys-mit` uruchamiają bindgen przy budowaniu. Bez libclang `cargo clippy` i `cargo test` w WSL przestaną działać, gdy tylko dojdą zależności linuksowe.

```bash
sudo apt install libclang-dev
```

WSL nie ma `/dev/video*`, modułu v4l2loopback, sesyjnego D-Bus, xdg-desktop-portal ani demona PipeWire. Przechwytywania nie da się tu uruchomić, tylko zbudować i przetestować logikę bez urządzeń.

CI nie instaluje tych bibliotek. Zadania Linux (lint, test, build x64 i arm64) w `.github/workflows/ci.yaml` potrzebują:

```bash
sudo apt-get update && sudo apt-get install -y libpipewire-0.3-dev libclang-dev pkg-config
```

Zadanie `deny` niczego nie buduje. Zadania Windows się nie zmieniają.

### Czas wykonania

Binarka linuksowa zacznie wymagać `libpipewire-0.3.so.0` (łączenie dynamiczne). Każdy pulpit z portalem ją ma, a `docs/moonbase-bridge.service` już ma `After=pipewire.service`. Trzeba to dopisać do README.

## Decyzje

### Kamery: `v4l`, nie `nokhwa`

- Backend linuksowy `nokhwa` to nakładka na `v4l` 0.14. Dokłada `image` i `mozjpeg` (budowanie C) i zamienia błędy na napisy, przez co ginie errno. Bez errno nie da się odróżnić `device_busy` od `permission_denied`.
- Windows już porzucił `nokhwa`. Wspólny kod w `camera.rs` zostaje: `pick_mode`, `CameraFormat`, `yuy2_to_bgra`, `nv12_to_bgra`.
- MJPEG dekoduje `zune-jpeg` 0.5.15. Jest już w `Cargo.lock` przez `image`.
- Gdyby `v4l` sprawiało kłopot: własna warstwa ioctl, około 250 linii na `libc`.

### Token przywrócenia w Bridge

Portal daje token, który działa raz. Każde `Start` zwraca nowy. Gdyby token był w dokumencie:

- byłby nieaktualny po każdym otwarciu sesji przez Bridge, także bez połączonego Studio;
- dwie sesje tego samego ekranu (z kursorem i bez) walczyłyby o jeden token;
- dokument zmienia tylko Studio, a token zmienia Bridge.

Katalog opcji Studio (`.ai/docs/ustawienia-dostepnosc.md:130`) już mówi „Token portalu należy do Bridge na Linuxie”. Dokument trzyma stały `displayId = "portal:<32 znaki hex>"`, a Bridge mapuje go na najnowszy token w pliku z prawami 0600. Wyłączona opcja `restoreToken` w Studio znika. Zapisać w `decisions.md`.

To zmienia tekst kroku H („Studio zapisuje token w `restoreToken`”), więc wymaga zgody operatora przed implementacją.

## Zależności

Tylko pod Linuksem, więc budowanie pod Windows się nie zmienia. `crates/bridge-platform/Cargo.toml`:

```toml
[target.'cfg(target_os = "linux")'.dependencies]
ashpd = { version = "0.14.3", default-features = false, features = ["tokio", "screencast"] }
pipewire = { version = "0.10.1", features = ["v1_0_0"] }   # Ubuntu 24.04 ma 1.0.5; nie włączać v1_2_0
v4l = "0.14.0"                                             # domyślna cecha v4l2 (v4l2-sys-mit, MIT)
zune-jpeg = "0.5.15"                                       # już w lock przez image
tokio = { workspace = true, features = ["rt", "sync", "time"] }
rustix = { version = "1.1", features = ["time"] }          # CLOCK_MONOTONIC dla wieku bufora V4L2
[target.'cfg(target_os = "linux")'.dev-dependencies]
tempfile.workspace = true
```

- Licencje: MIT, Apache, BSD-3 albo ISC (`ashpd`, `zbus`, `zvariant`, `pipewire`, `libspa`, `nom`, `cookie-factory`, `bindgen`, `clang-sys`, `libloading`, `system-deps`, `v4l`, `v4l2-sys-mit`). Powinny przejść `deny.toml`.
- Spodziewane podwójne wersje (tylko ostrzeżenia): `bitflags` 1 i 2, `bindgen` 0.65 (`v4l2-sys-mit`) obok 0.72 (`pipewire-sys`).
- Sprawdzenie, że Windows nie dostał nic nowego: polecenie niżej musi nic nie wypisać.

```bash
cargo tree -p bridge-platform --target x86_64-pc-windows-msvc | grep -E 'pipewire|ashpd|v4l|zbus'
```

## Gdzie wpiąć

- Sesje otwierają się po kolei na wątku `sources` (`SourceManager::sweep` woła `factory.open` bezpośrednio). **Linuksowe `open` nie może czekać na okno portalu**, bo zablokuje wszystkie inne źródła.
- `lib.rs` ma `system_sessions_with(slot)` z kroku J. Linux dokłada gałąź obok, bez zmiany sygnatury.
- `manager.rs`: `SessionKey::shares_with_renderer()` musi zwracać `false` dla identyfikatorów z prefiksem `portal:`. Sesje linuksowe nie używają GPU renderera, a restart po utracie GPU zużyłby token i wyczyścił obraz.
- `SessionKey::Video` z kroku G jest niezależny od systemu. Dekoder `ffmpeg` działa też na Linuksie, więc fabryka linuksowa deleguje do niego jak Windows.
- `crates/moonbase-bridge/src/main.rs`: bramki `cfg!(windows)` przy cechach i podglądzie źródeł (`preview_and_features`, `source_preview_hub`).
- `crates/bridge-platform/src/windows/camera.rs`: wzór wątku kamery, podglądu CPU i `video_modes`.

## Kod wspólny (testowany na Windows i Linuksie)

1. **`src/pick.rs` (nowy):**
   - `pub const PORTAL_ID_PREFIX: &str = "portal:";`
   - `pub enum PickTarget { Display, Window }`
   - `pub struct PickedScreen { id, target, width: Option<u32>, height: Option<u32> }`
   - `pub enum PickError { Cancelled, Busy, Failed(LiveError) }`
   - `pub trait ScreenPicker: Send + Sync { fn pick(&self, target: PickTarget) -> Result<PickedScreen, PickError>; }`. Blokuje, wołane ze `spawn_blocking`.
   - `pub struct CaptureSupport { screen, window, pick, camera: bool }`
2. **`frame.rs`:** `pub fn xrgb_to_bgra(width, height, stride, src: &[u8], swap_rb: bool) -> Option<Vec<u8>>`. Kopiuje wiersze do ciasnego BGRA, ustawia alfę na 255, przy RGBx/RGBA zamienia R i B. Bez nowego wariantu `PixelFormat`, który rozbiłby wyczerpujące dopasowanie w `bridge-render/src/live.rs`. Koszt: jedno przejście, około 1–2 ms przy 1080p, na wątku przechwytywania.
3. **`camera.rs`:** `ColorInfo::from_v4l2(colorspace, ycbcr_enc, quantization, height)`. REC709 → Bt709, SMPTE170M i 601 → Bt601, `QUANTIZATION_FULL_RANGE` → Full. Nieznane wartości → `camera_default` (reguła D1).
4. **`lib.rs`:**
   - `#[cfg(target_os = "linux")] mod linux;`
   - `system_backend()` na Linuksie zwraca `LinuxDevices`.
   - `system_sessions_with(slot)` na Linuksie zwraca `linux::LinuxSessions::shared()` i ignoruje `slot`.
   - `NoSessions` dostaje `cfg(not(any(windows, target_os = "linux")))`.
   - `device_platform()` na Linuksie to `V4l2`.
   - Nowe: `configure_state_dir(dir: PathBuf)` (raz, przed otwarciem sesji), `screen_picker() -> Option<Arc<dyn ScreenPicker>>`, `capture_support() -> CaptureSupport`. Windows: wszystko `true` poza `pick`. Linux pyta portal z limitem 1 s.
   - Stan procesu w `OnceLock<Arc<LinuxCapture>>`: wątek portalu, magazyn tokenów, zaparkowane sesje. Portal i tak jest jeden na proces, a sygnatury z kroku J zostają.

## `src/linux/` (tylko Linux)

### `mod.rs`

- `LinuxDevices: DeviceBackend`. Monitory: brak (wybiera portal, D4). Kamery: z `cameras.rs`. Audio: brak, do etapu 9 (pytanie 4).
- `LinuxSessions: SessionFactory`:
  - klucz `Display` albo `Window` z identyfikatorem `portal:` idzie do `screen.rs`;
  - identyfikator ekranu bez tego prefiksu (np. ścieżka z Windows ze wspólnego dokumentu) daje `device_lost` „wybierz ponownie na tym komputerze”;
  - klucz `Camera` idzie do `camera.rs`;
  - klucz `Video` idzie do dekodera `ffmpeg`, jak na Windows.

### `cameras.rs`: lista

- Przegląda `/dev/v4l/by-id/*`, rozwiązuje każdy link do `/dev/videoN` i zostawia węzły z `VIDEO_CAPTURE` w `device_caps`. To odrzuca węzły metadanych `-video-index1`. Duplikaty są usuwane.
- `name` to `cap.card`. Dopasowanie po nazwie z D8 już to obsługuje.
- Węzeł bez linku by-id (v4l2loopback, vivid) dostaje identyfikator `/dev/videoN`. Dopisać do `contract.md` (pytanie 5).
- `isDefault` dostaje pierwsza kamera.
- Formaty z `ENUM_FMT`, `ENUM_FRAMESIZES`, `ENUM_FRAMEINTERVALS`. Rozmiary schodkowe (stepwise) rozwijane do maksimum i typowych rozmiarów. Na V4L2 te zapytania nie startują strumienia, nie zapalają diody i działają, gdy kamerę trzyma inny program. Pamięć podręczna na parę (identyfikator, węzeł).
- Katalog główny i wywołanie querycap są wstrzykiwane, żeby testy działały na sztucznym drzewie.

### `camera.rs`: sesja

Ten sam kształt co `CameraCapture` na Windows: wątek, kanał `ready`, `Drop` zatrzymuje i dołącza wątek.

- Otwarcie urządzenia, `pick_mode(request)` spośród NV12/YUYV/MJPG, `S_FMT`, odczyt `G_FMT` (`bytesperline` i pola koloru), potem ustawienie klatkażu (ioctl parametrów strumienia).
- `MmapStream::with_buffers(&dev, Type::VideoCapture, 4)` z limitem 500 ms (`set_timeout`), żeby sprawdzać flagę zatrzymania.
- NV12 zostaje NV12 (płaszczyzny `[0, stride*h]`) i idzie do shadera. YUYV przez `yuy2_to_bgra`. MJPEG dekoduje zune-jpeg do BGRA jako `ColorInfo::RGB`. Zepsuty JPEG jest pomijany i logowany raz.
- Ścieżka `Cpu(DeviceMemory)`. Podgląd CPU tak jak w `windows/camera.rs`.
- `captured_ns = MediaClock::now_ns() - (CLOCK_MONOTONIC teraz - znacznik bufora)`. `Instant` na Linuksie to CLOCK_MONOTONIC.
- Mapowanie errno jako czysta funkcja `v4l_error_code(errno)` z testami:

| errno | `source.error` |
| --- | --- |
| `EBUSY` | `device_busy` |
| `EACCES`, `EPERM` | `permission_denied` |
| `ENOENT`, `ENODEV`, `ENXIO`, `EIO` w trakcie strumienia | `device_lost` |
| tylko H.264 albo inne nieznane formaty | `unsupported` |

### `tokens.rs`: magazyn tokenów

- Plik `<data_local_dir>/portal-tokens.json`, prawa 0600, zapis do pliku tymczasowego i zmiana nazwy.
- Zawartość: `{ id: { token, target, width, height, updated } }`. Metody `get`, `put`, `forget`. Najwyżej 32 najnowsze wpisy.
- Uszkodzony plik czytany jako pusty, z jednym ostrzeżeniem.

### `portal.rs`: wątek `portal`

Jeden wątek z runtime tokio `current_thread`, jednym proxy `ashpd::desktop::screencast::Screencast` i kanałem mpsc z żądaniami `Probe`, `Pick`, `Open`, `Close`.

- **Probe:** wersja interfejsu (tokeny od 4), `AvailableSourceTypes`, `AvailableCursorModes`. Brak magistrali albo usługi to brak portalu.
- **Pick:**
  1. `create_session`.
  2. `select_sources`: MONITOR albo WINDOW, `multiple = false`, kursor Embedded, persist ExplicitlyRevoked, bez tokenu.
  3. `start(&session, None, ..)` pokazuje okno systemu.
  4. Pierwszy strumień: rozmiar i nowy token. Nowy identyfikator `portal:`, token do magazynu.
  5. Otwarta sesja (fd z `open_pipe_wire_remote` i id węzła) czeka 30 s. Pierwsze `Open` z tym samym ustawieniem kursora bierze ją bez drugiego `Start`. To obsługuje też starsze portale bez tokenów.
  6. Nieużyta przez 30 s jest zamykana.
  7. Jeden wybór naraz. Drugi dostaje `PickError::Busy`.
- **Open:** te same kroki z zapisanym tokenem. Najnowszy token zapisywany po każdym `Start`. Mutex na identyfikator, żeby otwarcie, start i zapis były niepodzielne. Dwie sesje (z kursorem i bez) biorą tokeny po kolei.
- Po otwarciu zadanie słucha sygnału `Closed` sesji („Zatrzymaj udostępnianie”). Wtedy usuwa token i zgłasza `Failed(permission_denied)`.
- Mapowanie błędów jako czysty enum `PortalFailure`:

| Co się stało | Kod |
| --- | --- |
| `ResponseError::Cancelled` albo inna odmowa | `permission_denied`, token usunięty |
| Brak magistrali lub usługi, za stara wersja | `unsupported` |
| Zero strumieni | `device_lost` |
| Sygnał `Closed` | `permission_denied`, token usunięty |

### `screen.rs`: sesja ekranu albo okna

- `open()` wraca od razu:
  - jest zaparkowana sesja dla tego identyfikatora i kursora: bierze ją;
  - **nie ma tokenu: od razu `permission_denied` („wybierz ponownie w Studio”) bez wywołania portalu.** Inaczej ponowna próba co 2 s pokazywałaby okno systemu co 2 s;
  - w przeciwnym razie wysyła `Open` do wątku portalu i zwraca sesję w stanie `Starting`. Błędy przychodzą później przez `sink.set_status(Failed)`, a menedżer ponawia jak dziś. Gdy portal pokaże okno przy tokenie (np. zmienił się monitor) i użytkownik anuluje, token jest usuwany i kolejne próby kończą się od razu, bez okna.
- Gdy portal da fd i węzeł, startuje wątek `screen-pw`:
  - `pw::init()` raz, `MainLoop`, `Context::connect_fd(fd)`, `Stream::new` z właściwościami Video, Capture, Screen;
  - `connect(Input, Some(node), AUTOCONNECT | MAP_BUFFERS)`. Bez `RT_PROCESS`, żeby kopia nie szła w wątku czasu rzeczywistego;
  - zatrzymanie: `pw::channel` podpięty do pętli woła `quit()`.
- **Negocjacja formatu:**
  - EnumFormat: video/raw, format `[BGRx, BGRx, BGRA, RGBx, RGBA]`;
  - rozmiar: zakres 1×1 do 8192×8192, domyślnie rozmiar z portalu; klatkaż: zakres 0/1 do 240/1;
  - **bez właściwości `VideoModifier`.** Wtedy mutter, KWin i xdg-desktop-portal-wlr wysyłają pamięć współdzieloną;
  - w `param_changed(Format)` parsowanie `VideoInfoRaw` i `update_params` z Buffers `dataType = 1<<MemPtr | 1<<MemFd`, 2–16 buforów. Bez DMA-BUF.
- **Każda klatka (`process`):**
  - `dequeue_buffer`, `data[0]`; pominięcie, gdy rozmiar chunka to 0 albo chunk jest oznaczony jako uszkodzony;
  - stride z `chunk.stride()`, a gdy 0, `width*4`; offset z `chunk.offset()`;
  - `xrgb_to_bgra`, potem `VideoFrame::bgra(seq, MediaClock::now_ns(), ..)`, podgląd CPU, `publish`. Bufor wraca do PipeWire przy zwolnieniu.
- **Zmiana rozmiaru:** nowe `param_changed` ustawia rozmiar, renderer już odtwarza teksturę.
- **Stan strumienia:** `Error` albo `Unconnected` po starcie daje `Failed(device_lost)`, a menedżer otwiera ponownie z tokenem. Nieruchomy ekran to nie błąd: nie ma limitu czasu na klatkę.
- Ścieżka `Cpu(GpuPathDisabled)`. Kursor w trybie Embedded, a bez niego jeden wpis w logu i brak kursora.

## Kontrakt

Dodatek w wersji 1.22.

- `hello.rs`: `FEATURE_SCREEN_PICK = "screen_pick"`.
- Komenda `ClientFrame::ScreenPick { id, payload: ScreenPick { target: display | window } }`, `"screen.pick"`, ważna w każdym stanie sesji.
- Zdarzenie `ServerFrame::ScreenPicked { payload: { commandId, outcome: picked | cancelled | busy | failed, displayId?, captureTarget?, width?, height?, code?, message? } }`.
- Nigdzie w kontrakcie nie ma `restoreToken`.
- Pliki:
  - `frame.rs`: listy nazw i enumy;
  - `socket.rs` (około linii 416 i 431): identyfikator i nazwa nowej komendy;
  - `session.rs` (około linii 48): ważna w każdym stanie;
  - `bridge-session/src/driver.rs`: `with_screen_picker(Arc<dyn ScreenPicker>)`. Bez wybieracza `not_supported`. Z wybieraczem `ack`, potem `spawn_blocking(pick)`, potem `ScreenPicked`.
- `contract.md`: wiersze komendy i zdarzenia, cecha `screen_pick`, identyfikatory ekranów na Linuksie to `portal:…` (token zostaje w Bridge), identyfikator kamery to ścieżka by-id albo `/dev/videoN`, `permission_denied` oznacza też anulowane okno systemu albo zatrzymane udostępnianie, lista okien na Linuksie pusta.
- Przykłady: `screen-pick.json`, `screen-picked.json`, `screen-picked-cancelled.json`. Potem `just schema`, a w Studio `pnpm bridge:types`.

## `main.rs`

- `bridge_platform::configure_state_dir(..)` przed `open_renderer`. `logging::default_state_dir()` obok `default_asset_dir`.
- `preview_and_features`: `cfg!(windows)` zastąpić przez `capture_support()` (przy rendererze). Linux: zawsze `camera_capture`, a `screen_capture`, `window_capture` i `screen_pick` tylko po udanym sprawdzeniu portalu.
- `source_preview_hub`: `cfg!(windows)` → `cfg!(any(windows, target_os = "linux"))`. `previews.rs` już obsługuje klatki CPU.
- `wire()`: `with_screen_picker(picker)`, gdy `screen_picker()` coś zwraca. `with_windows` tylko na Windows. Linux nadal odpowiada pustą listą okien.

## Studio

Repo `moonbase-studio-web`, ta sama gałąź.

1. `pnpm bridge:types`.
2. `store/bridge-connection.store.ts`: `screenPick` z cechy `screen_pick`. `pickScreen(target)` wysyła `screen.pick` i zwraca obietnicę rozwiązywaną przez `screen.picked` z pasującym `commandId`, z limitem czasu.
3. `application/bridge-connection.ts`: `case 'screen.picked'`.
4. Nowy `application/bridge-portal.ts`: `BRIDGE_PORTAL_PREFIX = 'portal:'`, `isPortalScreen(id)`.
5. `application/bridge-source-preview.ts`:
   - `bridgePreviewKey`: identyfikator portalu daje klucz od razu, jak dziś `window:…`, bez sprawdzania listy urządzeń;
   - `bridgeScreenPick`: nowy stan `'portal'` zamiast `'missing'`.
6. `ScreenLayerInspector.vue`:
   - przy `screenPick` przycisk „Wybierz w systemie” dla Ekranu i Okna;
   - `picked` woła istniejące `assignScreenDisplay` (jeden krok historii, zapis `displayId`, `width`, `height`, `captureTarget`; bez `windowTitle`, portal nie podaje tytułu);
   - `cancelled` nic nie robi;
   - `busy` albo `failed` pokazuje komunikat według kodu;
   - `permission_denied` na źródle z portalu: „Udostępnianie zatrzymane w systemie” i przycisk wyboru.
7. i18n po polsku i angielsku.
8. `studio-option-catalog.ts`: usunąć wyłączoną opcję `restoreToken` i jej klucz i18n. W `.ai/docs/ustawienia-dostepnosc.md` wiersz mówi, że token trzyma Bridge.
9. Vitest: pomocniki prefiksu, klucz podglądu i stan wyboru, obietnica w store (rozwiązanie i limit czasu).

## Testy bez urządzeń (CI Linux)

- **Wszystkie systemy:**
  - `xrgb_to_bgra`: stride większy niż `w*4`, zamiana RGBx, alfa 255, za krótki bufor;
  - `ColorInfo::from_v4l2`;
  - mapowanie `PickedScreen` i `PortalFailure`;
  - driver: `ScreenPick` z atrapą wybieracza daje `ack`, potem `ScreenPicked`; bez wybieracza `not_supported`; drugi wybór `busy`;
  - schemat i przykłady kontraktu.
- **Tylko Linux (`cfg(target_os = "linux")`):**
  - magazyn tokenów: zapis, rotacja, usunięcie, odczyt z pliku, uszkodzony plik, prawa 0600 (tempfile);
  - `v4l_error_code`;
  - lista by-id na sztucznym drzewie: duplikaty, odrzucony węzeł metadanych, `/dev/videoN` bez linku;
  - rozwinięcie rozmiarów schodkowych do `VideoMode`;
  - `LinuxSessions` z atrapą portalu:
    - **brak tokenu: `permission_denied` i zero wywołań portalu** (brak pętli okien);
    - anulowanie przy przywracaniu usuwa token, a następne otwarcie nie woła portalu;
    - zaparkowana sesja użyta w ciągu 30 s i zamknięta po nich;
    - dwa warianty kursora biorą tokeny po kolei;
  - `LinuxDevices::list()` bez `/dev/v4l` zwraca `Ok(vec![])`.
- **Opcjonalnie, test ignorowany albo `just pw-test`:** PipeWire w prywatnym katalogu runtime ze źródłem GStreamer (`gst-launch-1.0 videotestsrc ! pipewiresink mode=provide`). Strumień łączy się przez `Context::connect(None)` i id węzła, bez portalu. Sprawdza negocjację, bufory w pamięci i stride, zapisuje PNG. W WSL wymaga `sudo apt install pipewire gstreamer1.0-pipewire gstreamer1.0-tools`. Pewnie działa, ale niesprawdzone. Na początku poza CI.
- **Bez atrapy portalu na D-Bus.** Ręczne sygnały Request i Response to około dnia pracy i testują tylko `ashpd`. Atrapa cechy pokrywa naszą logikę.

## Kolejność i podział

| Część | Czas | Gdzie sprawdzić | Zakres |
| --- | --- | --- | --- |
| H1 | 0,5 d | WSL, CI | Zależności, CI, README, `devicePlatform: v4l2`, lista kamer z formatami, magazyn tokenów, czyste konwersje, testy |
| H2 | 0,75 d | Linux z kamerą albo v4l2loopback | Sesja kamery V4L2 |
| H3 | 1–1,25 d | Linux z pulpitem | Wątek portalu, strumień PipeWire, `screen.pick` w kontrakcie i driverze, cechy, `main.rs` |
| H4 | 0,5 d | Vitest w WSL | Przycisk w Studio, identyfikatory portalu, i18n, usunięcie `restoreToken` |

H1 i H4 można robić równolegle. H3 wymaga H1. Nowe przepisy w `justfile` (tylko Linux): `devices-linux` (`examples/devices.rs`), `camera-linux` (`examples/camera.rs`), `screen-linux` (nowy `examples/pick.rs`: wybór, otwarcie, `screen.png`, klatkaż) i opcjonalny `pw-test`.

## Sprawdzenie

W WSL:

```bash
just lint
just test
just deny
just schema
just build-win
```

Potem `just run` i w `bridge.hello`: `devicePlatform: "v4l2"`, `camera_capture` i `source_preview` obecne, bez cech `screen_*` (WSL nie ma portalu), a log raz mówi, że portalu nie ma.

W Studio:

```bash
pnpm bridge:types && pnpm typecheck && pnpm test && pnpm lint
```

### Tylko na Linuksie z pulpitem (GNOME i KDE, jeśli się da)

- Okno portalu dla ekranu i okna.
- Restart Bridge otwiera źródło **bez** okna zgody, z tokenu.
- Anulowanie daje `permission_denied` i brak pętli okien.
- „Zatrzymaj udostępnianie” we wskaźniku systemu daje `permission_denied`.
- Mutter i KWin naprawdę wysyłają pamięć współdzieloną bez modyfikatora, a kolory BGRx są poprawne.
- Zmiana rozmiaru okna, zamknięte okno, odłączony monitor.
- Kursor włączony i wyłączony.
- Wydajność w 4K i 1080p (`speed`, spóźnione klatki).
- Kamery: prawdziwa kamera albo v4l2loopback (też MJPEG i NV12):

```bash
sudo modprobe v4l2loopback video_nr=10
ffmpeg -re -f lavfi -i testsrc2=size=1280x720:rate=30 -pix_fmt yuyv422 -f v4l2 /dev/video10
```

- `device_busy` (kamera otwarta w innym programie), `permission_denied` (`chmod 600 /dev/videoN`), odłączenie i ponowne podłączenie, nowa kamera na liście w ciągu 2–3 s, podgląd w Studio.

## Otwarte pytania z zaleceniami

1. **Token w dokumencie czy w Bridge?** Zalecenie: Bridge (rozdział „Decyzje”). Wymaga zgody operatora, bo zmienia tekst kroku H.
2. **Czy jest Linux z pulpitem do sprawdzenia?** Jeśli nie, H kończy się jako „zbudowane i przetestowane bez urządzeń”, a niesprawdzone punkty trafiają do „Do sprawdzenia”, jak przy Windows.
3. **`screen.pick` w 1.5 czy 1.7?** Wersja 1.6 to dźwięk (etap 9), więc `screen.pick` idzie do 1.7. Studio używa go tylko przy cesze.
4. **Lista audio na Linuksie w H?** Zalecenie: nie, do etapu 9 razem z miksem. Krok F już obsługuje pustą listę.
5. **Kamery bez linku by-id?** Zalecenie: pozwolić na `/dev/videoN` i zapisać w kontrakcie. Inaczej v4l2loopback, najprostszy test, nie zadziała.
6. **Binarka wymaga `libpipewire`.** Zalecenie: tak, Bridge na Linuksie to aplikacja pulpitu. Zapisać w README i notach wydania.
7. **Kursor przy wyborze.** Wybór używa Embedded. Sesja z drugim ustawieniem kursora przywraca się z tokenu, bez okna. Zalecenie: bez pola `cursor` w `screen.pick`.

## Poza zakresem

- DMA-BUF z PipeWire do Vulkana.
- Test portalu z atrapą D-Bus.

## Próby na prawdziwym Linuksie

Pełna lista z miejscem na wyniki: [linux-trial.md](./linux-trial.md).
