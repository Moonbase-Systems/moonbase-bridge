# Etap 8: Urządzenia

Rozpisanie etapu 8 z [plan.md](./plan.md) (STU-26, STU-65). Cel: Bridge sam przechwytuje ekran i kamery, rysuje je na Program Output i zgłasza listę urządzeń. Studio wybiera ekran i kamerę z listy Bridge. W trybie połączonym edytor pokazuje podgląd źródła z Bridge, a nie z przeglądarki. Najpierw Windows: ekran, potem kamery i okna. Linux i rzeczy przeniesione z etapu 7 idą na końcu, ale nadal w tym etapie, przed etapem 9 (decyzja operatora z 9 grudnia 2026).

## Stan wyjściowy

- Etap 7 jest zamknięty, gałąź `feature/program-output` czeka w PR do `dev`. Ten etap jest na `feature/devices`, odbitej od niej.
- `bridge-render` rysuje kształty, tła, obrazy i tekst. Element `camera` i `screen` jest pusty na programie. Bridge wysyła wtedy `source.error` `unsupported`, raz na źródło.
- `devices.changed` istnieje w kontrakcie (`Device { id, kind, name, isDefault }`, `kind`: `camera`, `audio_input`, `audio_output`, `display`), ale Bridge zawsze wysyła pustą listę (`bridge-session/src/driver.rs`).
- `bridge-project`:
  - `CameraSource { deviceId, settings: { width, height, frameRate, audioInputDeviceId } }`;
  - `ScreenSource { displayId, width, height, settings.captureTarget: display | window }`.
- Studio:
  - Kamera otwiera się w przeglądarce przez `getUserMedia({ deviceId: { exact } })` (`composables/useCameraPreview.ts`). `deviceId` w dokumencie to więc identyfikator przeglądarki.
  - Ekran to `getDisplayMedia` w karcie (`components/properties-inspector/screen-preview-stream`). `displayId` nie jest wybierany z żadnej listy. Pola `captureTarget`, `displayId` i `restoreToken` w opcjach są wyłączone (`studio-option-catalog.ts`).
  - Element `screen` ma `settings.showCursor`.
- Zależności sprawdzone 9 grudnia 2026, licencje mieszczą się w `deny.toml`:
  - `windows-capture` 2.0.1 (MIT): Windows.Graphics.Capture;
  - `nokhwa` 0.10.11 (Apache-2.0): Media Foundation i V4L2;
  - `cpal`: lista urządzeń audio;
  - `windows-sys` 0.61 jest już w drzewie.

## Decyzje

### D1. Crate `bridge-platform`

Wszystko, co zależy od systemu, trafia do nowego crate'a `bridge-platform`: lista urządzeń, przechwytywanie ekranu i kamer. `bridge-render` nie zna systemu. Dostaje klatki przez port, tak jak w etapie 7 dostaje katalog assetów przez `AssetDir`.

```rust
pub struct VideoFrame {
    pub seq: u64,
    /// Chwila przechwycenia na zegarze `MediaClock` (D1a), w nanosekundach.
    pub captured_ns: u64,
    pub width: u32,
    pub height: u32,
    pub color: ColorInfo,
    pub pixels: FramePixels,
}
pub enum FramePixels {
    /// Klatka w pamięci CPU (ścieżka zapasowa, kamery USB, Linux bez DMA-BUF).
    Cpu { format: PixelFormat, data: Bytes, planes: SmallVec<[Plane; 2]> },
    /// Klatka na GPU: współdzielona tekstura na karcie renderera (D2).
    Gpu(SharedTexture),
}
/// Układ jednej płaszczyzny w `data`. BGRA ma jedną, NV12 dwie (Y, potem UV).
pub struct Plane { pub offset: usize, pub stride: usize }
pub enum PixelFormat { Bgra8, Nv12, Yuy2 }
pub struct ColorInfo { pub matrix: ColorMatrix, pub range: ColorRange }
pub enum ColorMatrix { Rgb, Bt601, Bt709 }
pub enum ColorRange { Full, Limited }

/// Źródło na żywo: ostatnia klatka, bez kolejki.
pub struct LiveSource {
    pub frames: watch::Receiver<Option<Arc<VideoFrame>>>,
    pub status: watch::Receiver<LiveStatus>,
    /// Którą ścieżką idą klatki i dlaczego (D2).
    pub path: watch::Receiver<CapturePath>,
}
```

- **Stride.** Mapowane klatki WGC i bufory Media Foundation mają wiersze wyrównane w górę, więc `width * 4` nie jest długością wiersza. Renderer wgrywa płaszczyzny z ich `stride` (`bytes_per_row`), bez przepisywania wierszy.
- **Kolor.** Ekran i okno to `Rgb` / `Full`. Kamera zgłasza macierz i zakres w typie nośnika Media Foundation (`MF_MT_YUV_MATRIX`, `MF_MT_VIDEO_NOMINAL_RANGE`). Bez tych pól przyjmujemy BT.601 / `Limited` poniżej 720p i BT.709 / `Limited` od 720p, tak jak przeglądarki. Shader YUV bierze macierz i zakres z klatki.
- **Rotacji nie ma.** WGC i kamery USB jej nie zgłaszają. Pole dojdzie razem z kamerami z telefonu, jeśli kiedyś będą.

#### D1a. Zegar mediów

`captured_ns` jest na jednym zegarze monotonicznym procesu, `MediaClock`. Na Windows to QPC: WGC podaje `SystemRelativeTime` w QPC, a próbka Media Foundation ma czas w jednostkach 100 ns, który przeliczamy na ten sam zegar przy odbiorze. Zegar programu z etapu 7 (`Instant`) też stoi na QPC.

W etapie 8 renderer nadal bierze ostatnią klatkę w swoim tiku i nie czeka na żadne źródło. `captured_ns` służy do:

- liczenia klatkażu i wieku klatki źródła w `runtime.stats.sources` (D10), czyli opóźnienia przechwytywania widocznego w „Pomiarze”;
- synchronizacji z dźwiękiem w etapie 9, który używa tego samego zegaru dla próbek audio.

Za `cfg(windows)` i `cfg(target_os = "linux")` są implementacje. Na innych systemach lista jest pusta, a źródło to `unsupported`. Testy `bridge-render` używają atrapy `LiveSource`, która podaje klatki z pamięci.

### D2. Ekran na Windows: GPU domyślnie, CPU jako ścieżka zapasowa

Aplikacja ma działać u różnych użytkowników, nie tylko na jednym komputerze: monitor 4K przy 144 Hz, laptop z dwiema kartami, słabszy procesor. Tak jak OBS, Bridge sam wybiera najszybszą możliwą ścieżkę, a gdy się nie da, przechodzi na zapasową i mówi dlaczego (decyzja operatora z 9 grudnia 2026).

**Ścieżka GPU (domyślna).** Windows.Graphics.Capture oddaje klatkę jako teksturę D3D11 na GPU.

- Urządzenie D3D11 do przechwytywania powstaje na tej samej karcie co wgpu (ten sam LUID z `RendererInfo`).
- Klatka z puli WGC jest kopiowana na GPU do własnej tekstury współdzielonej (`D3D11_RESOURCE_MISC_SHARED_NTHANDLE`), bo pula odzyskuje swoje tekstury.
- Strona D3D12 otwiera ją raz przez `OpenSharedHandle`, a wgpu dostaje ją przez `hal` (`texture_from_raw` na backendzie DX12).
- Synchronizacja idzie przez wspólny fence: renderer czeka na wartość fence'a z klatki, zanim jej użyje.
- Dwie tekstury na źródło na zmianę: jedna w zapisie, druga do odczytu.
- Koszt: jedna kopia GPU → GPU, ułamek milisekundy nawet w 4K, zero pracy CPU.

**Ścieżka CPU (zapasowa).** Klatka jest mapowana do pamięci, kopiowana do `VideoFrame` i wgrywana przez `queue.write_texture` do tekstury `Bgra8Unorm`. Bridge wybiera ją sam, gdy:

- monitor jest podłączony do innej karty niż renderer (laptop z dwiema kartami);
- renderer nie jest na DX12 (np. Vulkan na Windows albo WARP);
- otwarcie współdzielonej tekstury albo fence'a się nie udało (stary sterownik).

**Najpierw ścieżka CPU, potem próba GPU jako punkt decyzyjny.** Import tekstury przez `wgpu::hal` to najbardziej ryzykowny fragment etapu:

- `hal` jest niskopoziomową granicą wgpu i zmienia się między wersjami;
- trzeba zadbać o zgodność karty, formatu i wymiarów;
- trzeba pilnować życia uchwytów NT i synchronizacji dwóch API;
- trzeba poprawnie zwalniać zasoby przy usuwaniu urządzenia.

Dlatego:

1. Krok C najpierw kończy ścieżkę CPU. Ona sama wystarcza, żeby etap zamknąć funkcjonalnie.
2. Potem osobny program próbny (`examples/gpu-share.rs`, tylko Windows):
   1. urządzenie D3D11 na karcie renderera;
   2. jedna klatka WGC;
   3. kopia do tekstury współdzielonej;
   4. otwarcie jej przez D3D12;
   5. import do wgpu;
   6. narysowanie w `Compositor`, z porównaniem piksela z obrazem ze ścieżki CPU;
   7. pętla przez 10 minut przy 60 kl./s.

   Przy każdym obrocie pętli działa licznik uchwytów procesu i pamięci GPU. Na koniec jest wymuszona zmiana rozmiaru i zamknięcie sesji.
3. **Kryterium przejścia:** zero błędów walidacji wgpu i D3D12 (warstwa debug włączona), stała liczba uchwytów i stała pamięć GPU, piksel zgodny z CPU (± 2), czas kopii GPU poniżej 1 ms w 4K.
4. **Nie przechodzi:** ścieżka GPU wypada z etapu 8 do „Poza etapem” z opisem, co nie zadziałało. Etap kończy się na CPU, a „Pomiar” pokazuje `cpu` z przyczyną `gpu_path_disabled`. Etap nie czeka.

Kod `hal` jest w jednym module (`bridge-render/src/shared_texture.rs`) za własnym typem, a wersja wgpu jest przypięta dokładnie (`=30.0.2`). Podbicie wgpu wymaga ponownego przejścia próby, co zapisujemy w `decisions.md`.

**Zmiana rozdzielczości źródła.** Zmiana rozmiaru okna, zmiana trybu monitora albo nowy format kamery zmieniają `width` / `height` klatki. To jest zwykła rekonfiguracja, a nie błąd:

- **WGC:** przy innym `ContentSize` sesja odtwarza pulę klatek (`Recreate`) z nowym rozmiarem.
- **Ścieżka GPU:** zwalnia obie tekstury współdzielone i tworzy nowe. Stare są niszczone dopiero, gdy fence potwierdzi, że renderer ich nie czyta.
- **Renderer:** tworzy nową teksturę źródła, gdy rozmiar albo format klatki różni się od obecnej. Do tego czasu rysuje ostatnią poprawną.
- **Fit elementu:** dopasowuje się do nowego rozmiaru mediów w tym samym tiku.

**Biblioteka.** `windows-capture` obsługuje sesję WGC. Jeśli nie pozwala utworzyć sesji na urządzeniu D3D11 z wybranej karty albo nie daje dostępu do surowej tekstury klatki, sesję WGC piszemy sami przez crate `windows` (`Direct3D11CaptureFramePool`, `GraphicsCaptureSession`). To jest pierwsze, co sprawdza krok C.

**Ramka.** Na Windows 11 Bridge wyłącza żółtą ramkę przechwytywania (`IsBorderRequired = false`). Windows 10 jej nie wyłączy: zostaje, a log o tym mówi raz.

**Raport ścieżki.** `CapturePath` to `gpu` albo `cpu { reason }`. Trafia do logu przy otwarciu sesji i do `runtime.stats` (D10). Studio pokazuje go w „Pomiarze” przy każdym źródle, a przy `cpu` daje podpowiedź z przyczyną.

**Wybór karty.** Domyślnie Bridge bierze kartę o wysokiej wydajności (`PowerPreference::HighPerformance`), jak dziś. Flaga `--gpu <nazwa|indeks>` (`MOONBASE_BRIDGE_GPU`) wybiera inną, a `capabilities.renderer.adapters` podaje listę kart. Wybór karty w Studio przychodzi razem z kreatorem konfiguracji (etap 10), bo jest ustawieniem Bridge, nie dokumentu.

Klatki przychodzą z odświeżaniem monitora. Renderer bierze ostatnią w swoim tiku, kolejki nie ma.

### D3. `displayId`: stała ścieżka monitora

`HMONITOR` zmienia się po restarcie i po podłączeniu monitora, więc się nie nadaje. `displayId` to ścieżka urządzenia monitora z `QueryDisplayConfig` / `DisplayConfigGetDeviceInfo` (`monitorDevicePath`), stała między restartami.

`name` w liście to przyjazna nazwa monitora i rozdzielczość, np. „DELL U2720Q (3840×2160)”. `isDefault` dostaje monitor główny. Ekran, którego nie ma, daje `source.error` `device_lost` i element jest pusty, aż monitor wróci.

### D4. Przechwytywanie okna: lista na żądanie, identyfikator z programu i klasy okna

Operator potrzebuje okna w tym terminie (decyzja z 9 grudnia 2026). Okna różnią się od monitorów w dwóch sprawach:

- **Lista zmienia się co chwilę.** Nie idzie więc w `devices.changed`. Studio prosi o nią komendą `windows.list`, gdy operator otwiera wybór okna. Bridge odpowiada `ack` i zdarzeniem `windows.listed { windows: WindowInfo[] }`. `WindowInfo` to `{ id, title, app, width, height }`. Na liście są tylko okna widoczne, z tytułem, nie zminimalizowane i nie należące do Bridge.
- **`HWND` nie przetrwa restartu aplikacji.** `id` to `window:{exe}:{klasa okna}:{hwnd}`, np. `window:chrome.exe:Chrome_WidgetWin_1:0x1A2B3C`. Trafia do `ScreenSource.displayId` przy `captureTarget: window`. Przy wyborze Studio zapisuje też tytuł okna w nowym, opcjonalnym `ScreenSource.settings.windowTitle` (zmiana formatu dokumentu w Studio, pole opcjonalne, więc stare dokumenty dalej się czytają).

**Bridge nigdy nie zgaduje okna na antenie.** Puste pole jest lepsze niż pokazanie widzom innego okna, np. innej karty przeglądarki z prywatną pocztą. Dopasowanie:

1. `hwnd` wciąż istnieje, należy do tego samego `exe` i ma tę samą klasę: to okno, nawet jeśli tytuł się zmienił (przeglądarka zmienia tytuł z każdą kartą).
2. W przeciwnym razie kandydaci to okna tego samego `exe` i tej samej klasy:
   - dokładnie jeden kandydat: to okno;
   - kilku: zostają ci z tytułem równym `windowTitle`; dokładnie jeden to okno;
   - nadal kilku albo żaden z równym tytułem: **nic nie jest wybierane**. Bridge zgłasza `source.error` `window_ambiguous` z liczbą kandydatów w `message`, a Studio prosi o ponowny wybór.
3. Brak kandydatów: `device_lost`, element pusty, ponowna próba co 2 s.

Okno dopasowane w punkcie 2 dostaje nowy `hwnd` tylko w pamięci Bridge. Dokument zmienia dopiero Studio, gdy operator wybierze okno ponownie albo potwierdzi podpowiedź.

Przechwytywanie idzie przez tę samą sesję WGC co monitor (WGC przyjmuje `HWND`), więc okno ma te same dwie ścieżki co ekran (D2). Zmiana rozmiaru okna zmienia rozmiar klatki, a fit elementu dopasowuje się sam, bo rozmiar mediów pochodzi z ostatniej klatki. Okno zminimalizowane nie daje nowych klatek: zostaje ostatnia.

Na Linuksie okno wybiera użytkownik w oknie portalu (D11), więc `windows.list` zwraca pustą listę, a Studio pokazuje przycisk „Wybierz w systemie”.

### D5. Kursor

`ScreenElement.settings.showCursor` przekłada się na `IsCursorCaptureEnabled` sesji WGC. Jedna sesja przechwytywania przypada na parę (`displayId`, `showCursor`). Dwa elementy z tym samym ekranem i tym samym ustawieniem kursora dzielą sesję.

### D6. Sesje i ich odbiorcy

`SourceManager` w `bridge-platform` trzyma sesje przechwytywania. Każdy, kto potrzebuje klatek, trzyma subskrypcję. Subskrypcja to uchwyt RAII, tak jak `FrameSubscription` z etapu 7: `Drop` zwalnia odbiorcę.

```text
SourceManager
 ├── sesja kamery (deviceId)
 │    ├── odbiorca: Program Output
 │    └── odbiorca: podgląd w edytorze
 ├── sesja ekranu (displayId, showCursor)
 │    └── odbiorca: Program Output
 └── sesja okna (windowId, showCursor)
      ├── odbiorca: Program Output
      └── odbiorca: podgląd w edytorze
```

**Odbiorcy.**

- Program Output subskrybuje źródła sceny programu, dopóki renderer rysuje. Po „Na program” renderer subskrybuje nową scenę i dopiero wtedy zwalnia starą. Wspólne źródło nie spada więc do zera odbiorców nawet na chwilę.
- Podgląd źródła (D8) to osobny odbiorca, na czas otwartego połączenia HTTP.

**Zamknięcie sesji** następuje dopiero wtedy, gdy:

- nie ma żadnego odbiorcy;
- minęło 10 s od odejścia ostatniego;
- sesja nie jest właśnie otwierana ani odtwarzana po błędzie (D12).

Nowy odbiorca w czasie odliczania anuluje zamknięcie. Dzięki temu „Na program” tam i z powrotem nie otwiera kamery od nowa, a kamera nie świeci diodą bez potrzeby. Otwarcie sesji nie blokuje tiku: do pierwszej klatki element jest pusty, bez błędu.

**Klucz sesji i różne ustawienia.**

- **Ekran i okno:** klucz to (cel, `showCursor`). Ten sam ekran z kursorem i bez to dwie sesje WGC. System na to pozwala, a koszt to druga kopia GPU.
- **Kamera:** klucz to samo `deviceId`. Kamery nie da się otworzyć dwa razy, nawet z innym formatem. Kilka źródeł z tą samą kamerą i różnymi `settings` dzieli jedną sesję. Sesja wybiera format dla największego żądanego rozmiaru, a potem klatkażu. Mniejsze elementy dostają pomniejszony obraz przy rysowaniu. Zmiana żądanego formatu (nowe źródło, zmiana `settings`) otwiera kamerę ponownie z nowym formatem. W tym czasie element pokazuje ostatnią klatkę, bez błędu.

`SourceManager` jest testowany bez systemu, na atrapie sesji: kolejność odbiorców, odliczanie, anulowanie, wybór formatu kamery.

### D7. Kamery na Windows: Media Foundation (`IMFSourceReader`; `nokhwa` odpadło)

- `deviceId` to symbolic link Media Foundation, stały dla tego samego portu USB.
- Format wybierany jest tak, żeby był najbliżej `settings` źródła (rozdzielczość, potem klatkaż). Rozdzielczość bez `settings` jest najbliżej `outputProfile`. Klatkaż bez `settings.frameRate` jest najbliżej `settings.capture.frameRate` (15, 30 albo 60, domyślnie 30), nie klatkażu programu.
- Preferowane formaty: NV12, potem YUY2, potem MJPEG.
- NV12 idzie na GPU jako dwie płaszczyzny i jest konwertowane w shaderze (BT.709, zakres ograniczony). YUY2 i MJPEG są konwertowane na CPU do BGRA w wątku kamery.
- Kamera zajęta przez inny program daje `source.error` `device_busy`. Zablokowana w ustawieniach prywatności Windows daje `permission_denied`.

Jeśli `nokhwa` okaże się za mało stabilne na Windows, zamiennikiem jest bezpośrednie `IMFSourceReader` przez `windows`. Decyzja po kroku F.

### D8. Podgląd źródła w edytorze: z Bridge w trybie połączonym

`deviceId` i `displayId` w dokumencie pochodzą z listy Bridge. Przeglądarka nie otworzy kamery po symbolic linku Media Foundation, więc w trybie połączonym edytor Pixi pokazuje źródło z Bridge:

- `GET /sources/{sourceId}.mjpeg` to strumień tego samego rodzaju co `/program.mjpeg` z D13 etapu 7. Rozmiar jest pomniejszony do szerokości z `?width=`, domyślnie 640. Klatkaż jest niski (domyślnie 15 kl./s).
- Pixi rysuje `<img>` jako teksturę w miejscu elementu.
- Bez Bridge (tryb Standalone) zostaje `getUserMedia` / `getDisplayMedia` jak dziś, tylko lokalnie.

**Podgląd nigdy nie spowalnia Program Output.** Program to pełna rozdzielczość i pełny klatkaż. Podgląd to pomniejszony obraz, niski klatkaż i osobna ścieżka kodowania, która może gubić klatki.

- **Pomniejszenie** robi `Compositor` w tiku, tylko dla źródeł z otwartym podglądem i nie częściej niż klatkaż podglądu: jedno przejście do małej tekstury i odczyt o klatkę później, bez czekania na GPU. To ten sam mechanizm co `request_preview` z etapu 7.
- **JPEG** koduje pula wątków podglądu (`spawn_blocking`). Kolejki nie ma: wątek bierze ostatnią pomniejszoną klatkę, a starsza jest wyrzucana. Wolne kodowanie obniża klatkaż podglądu, nie programu.
- **Limit:** najwyżej 8 otwartych podglądów naraz (`--max-previews`). Dziewiąte połączenie dostaje `503` z `Retry-After`, a Studio pokazuje podgląd tylko dla elementów widocznych na kanwie.
- **Rozłączenie klienta** kończy strumień przy następnym zapisie, który się nie uda. Subskrypcja podglądu jest zwalniana (D6) i sesja zaczyna odliczać 10 s.
- **Pomiar:** `runtime.stats.previews { open, encodeMs, droppedFrames }` (D10). Czas kodowania JPEG jest liczony osobno od czasu klatki programu.

Wybór kamery w trybie Standalone zapisuje identyfikator przeglądarki. Po połączeniu Studio dopasowuje ją do kamery Bridge po nazwie (decyzja z 9 grudnia 2026):

- Nazwa z `MediaDeviceInfo.label` jest porównywana z `Device.name` po normalizacji (małe litery, bez sufiksu `(vid:pid)`, który dopisuje Chrome).
- Dokładnie jedna pasująca kamera: Studio podmienia `deviceId` w dokumencie zwykłą komendą (wchodzi do historii, więc da się cofnąć).
- Zero albo kilka kamer: `deviceId` zostaje, Bridge zgłasza `device_lost`, Studio prosi o wybór z listy.

Dopasowanie to czysta funkcja w `application/` z testami.

### D9. Lista urządzeń

`bridge-platform` odpytuje system co 2 s i porównuje listę z poprzednią. `devices.changed` idzie tylko przy różnicy. Zdarzenia systemowe (`WM_DEVICECHANGE`, `WM_DISPLAYCHANGE`) mogą zastąpić odpytywanie później. Dwie sekundy wystarczą operatorowi, który podłącza kamerę.

- Monitory: `QueryDisplayConfig`.
- Kamery: enumeracja Media Foundation.
- Audio: `cpal` (WASAPI). Sama lista, miks jest w etapie 9.

### D10. Kontrakt 1.5

Zmiany wyłącznie dodające:

- `Device.video?: { width, height, frameRate? }`: natywny rozmiar monitora albo największy format kamery. Studio wpisuje go do `ScreenSource.width/height` przy wyborze, tak jak dziś z `getDisplayMedia`.
- `Device.formats?: { width, height, frameRate }[]` dla kamer. Studio pokazuje je w ustawieniach kamery.
- Nowe kody `source.error`: `device_busy`, `permission_denied`, `window_ambiguous`. `device_lost` już jest.
- Dokument projektu: opcjonalne `ScreenSource.settings.windowTitle` (D4). Pole dodaje Studio do schematu Zod i `bridge-project` do modelu, bez zmiany `formatVersion`.
- Komenda `windows.list` i zdarzenie `windows.listed { windows: WindowInfo[] }` (D4).
- `GET /sources/{sourceId}.mjpeg` (D8).
- `capabilities.features`: `screen_capture`, `window_capture`, `camera_capture`, `source_preview`.
- `capabilities.renderer.adapters?: { name, backend, software, selected }[]`: karty, które Bridge widzi (D2).
- `runtime.stats.sources?: { sourceId, path: 'gpu' | 'cpu', reason?, fps, ageMs }[]`: ścieżka, klatkaż i wiek ostatniej klatki każdego źródła na żywo (z `captured_ns`, D1a). Przyczyny `cpu`: `other_adapter`, `not_dx12`, `share_failed`, `gpu_path_disabled`.
- `runtime.stats.previews?: { open, encodeMs, droppedFrames }` (D8).

### D11. Linux na końcu etapu

- Ekran: portal ScreenCast (`ashpd`) i PipeWire (`pipewire`) z tokenem przywrócenia. Pole `restoreToken` w opcjach Studio już czeka.
- Kamery: V4L2 przez `nokhwa`, `deviceId` to ścieżka z `/dev/v4l/by-id/`.

Portal wymaga zgody użytkownika w oknie systemu przy pierwszym wyborze. Portal sam pozwala wybrać monitor albo okno. To inny przepływ niż na Windows, więc jest osobnym krokiem pod koniec etapu.

### D12. Utrata urządzenia GPU i odtwarzanie sesji

Reset sterownika (TDR), aktualizacja sterownika albo odłączenie karty zewnętrznej usuwają urządzenie. Dotyczy to też etapu 7: dziś Program Output po utracie urządzenia przestaje rysować.

- **wgpu:** `Device::set_device_lost_callback` ustawia flagę. Pętla programu odtwarza `Gpu` i `Compositor` na nowo (tekstury obrazów i tekstu wczytają się od nowa, jak po starcie). W tym czasie `FrameBus` publikuje ostatnią klatkę, a pisarz do `ffmpeg` powtarza ją, więc RTMP trwa. Log i `renderLateFrames` pokazują przerwę.
- **D3D11 przechwytywania:** `DXGI_ERROR_DEVICE_REMOVED` albo `DEVICE_RESET` przy kopii albo `Present` zamyka sesję. `SourceManager` otwiera ją ponownie na nowym urządzeniu, z odbiorcami bez zmian.
- **Ścieżka GPU po odtworzeniu:** karta mogła się zmienić (np. odłączona karta zewnętrzna), więc wybór ścieżki zaczyna się od nowa.
- **Odstępy prób:** kolejne nieudane próby odtworzenia mają odstępy 1, 2, 5 i 10 s. Każde źródło zgłasza `device_lost`, a po powrocie `source.recovered`.

Test: `ID3D12Device5::RemoveDevice` w binarce testowej Windows usuwa urządzenie wgpu w trakcie pętli. Po odtworzeniu pętla znów publikuje klatki, a `ffmpeg` (atrapa) nie dostał przerwy w strumieniu.

## Kroki

### A. Kontrakt 1.5 i dokumenty (0,5 dnia)

- [x] `contract.md` i typy według D10, `CONTRACT_VERSION` 1.5, `just schema`. Nowe przykłady: `devices-changed.json` z monitorem i kamerą, `windows-listed.json`, `source-error-device-busy.json`, `source-error-window-ambiguous.json`, `runtime-stats-sources.json`. Studio: `pnpm bridge:types`.
- [x] `bridge-project` i schemat Zod w Studio: opcjonalne `ScreenSource.settings.windowTitle` (D4).
- [x] `architecture.md`: `bridge-platform` i przepływ klatki źródła.

Zmiany względem planu:

- `windows.list` ma pusty payload (`{}`), a do kroku I Bridge odpowiada pustą listą `windows.listed`, tak jak dziś `devices.list` pustym `devices.changed`.
- Doszła przyczyna ścieżki `cpu`: `device_memory`. Kamery USB i tak dostarczają klatki przez pamięć, więc „Pomiar” nie powinien pokazywać tego jak usterki.
- `runtime.stats.sources` zawsze jest w próbce (pusta lista bez źródeł), a `previews` to `null`, dopóki żaden podgląd nie jest otwarty. To ta sama zasada co przy reszcie pomiarów: pole zawsze jest, brak pomiaru to `null`.
- `Measured<T>` dla struktury (`PreviewStats`) generował schemat bez `null`. Generator dokleja teraz `anyOf` z `null` przy `$ref`.
- `capabilities.renderer.adapters` na razie zawiera tylko wybraną kartę. Pełną listę i `--gpu` dokłada krok C.
- Fixtura `sources-all.json` ze Studio ma źródło okna z `windowTitle`, a `bridge-project` ma test, że tytuł dochodzi.

### B. `bridge-platform`: lista urządzeń na Windows (1 dzień)

- [x] Monitory z `QueryDisplayConfig` (D3), kamery z Media Foundation, audio z MMDevice.
- [x] Odpytywanie co 2 s, `devices.changed` przy zmianie, snapshot po handshake z aktualną listą (D9).
- [x] Testy: porównanie list i kolejność bez systemu. Binarka Windows wypisuje listę (`just devices-win`).

Zmiany względem planu:

- Audio idzie przez `IMMDeviceEnumerator` z crate'a `windows`, nie przez `cpal`. Zależność już jest w drzewie (wgpu), `cpal` dokładałby crate i niczego nie dawał do samej listy, a identyfikator punktu końcowego MMDevice jest stały między restartami. Miks w etapie 9 wybierze własny sposób odczytu.
- Formaty kamery (`Device.formats`) nie są czytane w kroku B. Odczyt typów nośnika otwiera urządzenie: zapala diodę kamery i potrafi się nie udać, gdy trzyma ją inny program. Backend kamery czyta formaty w kroku E, gdy operator wybierze kamerę.
- Lista czyta każdy rodzaj osobno. Rodzaj, którego nie udało się odczytać, zachowuje poprzednie wpisy. Błąd jest zgłaszany do logu raz na rodzaj błędu, a nie co 2 s.
- Windows nie ma „domyślnej kamery”: `isDefault` dostaje pierwsza, którą wymienia Media Foundation.
- Na Windows sprawdzone ręcznie: 2 monitory (144 Hz i 59,94 Hz), 2 kamery, 3 wejścia i 7 wyjść audio.

### C. Ekran na Windows (3,5 dnia)

Zmiany względem planu:

- Próba GPU przeszła na RX 9070 XT: 35 617 klatek, 0 błędnych pikseli, 10 minut z 15 zmianami rozmiaru. Kopia D3D11 do ukończenia fence: mediana 0,56 ms, p99 0,88 ms. Uchwyty 799 → 797, pamięć grafiki 343 → 201 MiB po zakończeniu, więc bez wycieku.
- Po każdym ticku tekstury wracają do stanu `COMMON` (`transition_resources` do `PRESENT`), a renderer sygnalizuje fence `read_done`. Capture czeka na niego przed nadpisaniem miejsca, a gdy wolnego miejsca nie ma, pomija klatkę.
- `examples/screen.rs` (`just screen-win`) rysuje główny monitor obiema ścieżkami: GPU mediana 1,9 ms na tick, CPU 2,7 ms, różnica obrazów 0,000 (największa 0). Test z ±2 nie jest potrzebny, obrazy są identyczne.
- `--gpu` przyjmuje numer z listy adapterów albo część nazwy. `--capture-path cpu` (`MOONBASE_BRIDGE_CAPTURE_PATH`) wymusza pamięć.
- Odłączenie monitora: `GraphicsCaptureItem::Closed` nie przychodzi po wyjęciu kabla, a nieruchomy ekran i tak nie daje klatek. Sesja ma więc strażnika, który co sekundę sprawdza, czy monitor jest i ma ten sam uchwyt. Po utracie sesja odrzuca spóźnione klatki (jedna przychodzi jeszcze po zniknięciu i przestawiała status na `Live`). Sprawdzone wyjęciem kabla DP (`just unplug-win`): `device_lost` po ok. 1 s, obraz wraca ok. 1,5 s po podłączeniu.
- Pomiar kosztu obu ścieżek na RX 9070 XT (`just readback-win`, build debug, więc kopia w pamięci jest zawyżona; nie mam monitora 4K, więc klatki są syntetyczne):
  - 4K: ścieżka GPU kopiuje w 0,41 ms (p99 0,76), ścieżka pamięci potrzebuje 7,9 ms (p99 9,0): kopia do staging i Map 2,5, kopiowanie wierszy 2,0, wgrywanie do wgpu 3,4.
  - 1080p: GPU 0,56 ms, pamięć 1,9 ms.
  - Przy 30 kl./s klatka trwa 33 ms, więc pamięć mieści się z zapasem także w 4K, ale GPU zostawia sporo więcej CPU na kodowanie. Rysowanie 4K → 1080p to jeden przebieg shadera i nie zmienia wyniku (tick ze `screen`: GPU 1,9 ms, CPU 2,7 ms przy 1080p).
- Jeszcze nie zrobione: podpowiedź przy `cpu` w „Pomiarze” w Studio (krok D) i pomiar 4K → 1080p.

Najpierw ścieżka CPU, która sama wystarcza do zamknięcia etapu. Potem próba GPU jako punkt decyzyjny (D2).

- [x] `VideoFrame` z `captured_ns`, płaszczyznami i `ColorInfo`, `MediaClock` (D1, D1a).
- [x] `SourceManager` z subskrypcjami RAII, odliczaniem 10 s i kluczami sesji (D6). Testy na atrapie sesji: dwóch odbiorców, odejście jednego, „Na program” tam i z powrotem, anulowanie odliczania.
- [x] Rozpoznanie: czy `windows-capture` przyjmie urządzenie D3D11 z wybranej karty i odda surową teksturę klatki. Jeśli nie, sesja WGC przez crate `windows` (D2).
- [x] Sesja WGC za portem `LiveSource`, sesja na parę (`displayId`, `showCursor`) (D5), ramka wyłączona na Windows 11.
- [x] Ścieżka CPU: mapowanie klatki, `VideoFrame::Cpu` ze `stride`, tekstura `Bgra8Unorm` wgrywana przy nowym `seq`. Fit, crop i zaokrąglenie jak przy obrazie. Rozmiar mediów z ostatniej klatki. Rekonfiguracja przy zmianie rozmiaru (D2).
- [x] **Punkt decyzyjny GPU:** program próbny `examples/gpu-share.rs`, 10 minut, kryterium przejścia z D2. Wynik (przeszło albo co nie zadziałało) w tym dokumencie.
- [x] Po przejściu: ścieżka GPU w `shared_texture.rs`. Tekstura współdzielona z uchwytem NT, fence D3D11 ↔ D3D12, dwie tekstury na zmianę, import do wgpu przez `hal`. Wybór ścieżki według LUID karty i backendu, przejście na CPU przy błędzie współdzielenia. wgpu przypięte na `=30.0.2`. Bez przejścia: `gpu_path_disabled`, a ścieżka trafia do „Poza etapem”.
- [x] `--gpu` / `MOONBASE_BRIDGE_GPU`, `capabilities.renderer.adapters`, `runtime.stats.sources` (D10). Studio: ścieżka każdego źródła w „Pomiarze” z podpowiedzią przy `cpu`.
- [x] `source.error` `device_lost` i `source.recovered` przy odłączeniu i powrocie monitora. Zamiast `unsupported` dla `screen` z `captureTarget: display`.
- [x] Testy: atrapa `LiveSource` w `tests/live.rs`:
  - piksele;
  - nowa klatka podmienia teksturę;
  - brak klatki to pusty element;
  - zmiana rozmiaru klatki odtwarza teksturę;
  - `stride` większy niż `width * 4`.

  Wybór ścieżki jako czysta funkcja (ta sama karta i DX12, inna karta, Vulkan, błąd współdzielenia). Na Windows binarka testowa przechwytuje główny monitor przez 2 s obiema ścieżkami i porównuje piksel środka (± 2).
- [x] **Mini kamień milowy:** ekran w VLC, `speed` około 1, ścieżka `gpu` w „Pomiarze”. Pomiar obu ścieżek (czas CPU Bridge, spóźnione klatki) przy 1080p30 i 4K → 1080p. Wymuszenie ścieżki CPU flagą diagnostyczną `--capture-path cpu` daje ten sam obraz.

### D. Studio: wybór ekranu i podgląd z Bridge (1,5 dnia)

- [x] Bridge: `GET /sources/{sourceId}.mjpeg` według D8:
  - pomniejszenie w tiku tylko dla otwartych podglądów;
  - JPEG w puli wątków bez kolejki;
  - limit 8 podglądów i `503` ponad limit;
  - zwolnienie subskrypcji po rozłączeniu;
  - `runtime.stats.previews`.
- [x] Test: wolny klient podglądu (atrapa, która nie czyta) nie zmienia `renderFps` ani `renderLateFrames` programu. Rozłączenie zwalnia odbiorcę.
Zmiany względem planu (strona Bridge):

- Podgląd dołącza do sesji ekranu Program Output (`SessionKey::Display`), a nie otwiera drugiej. Na ścieżce GPU klatkę pomniejsza shader na karcie i do pamięci wraca tylko mały obraz. Gdy współdzielenie tekstury nie działa, podgląd schodzi na pełny odczyt w swoim klatkażu, a Program zostaje przy swojej ścieżce. JPEG koduje `spawn_blocking`. Szczegóły: `docs/preview-pipeline.md`.
- Źródło jest szukane w wczytanym dokumencie (`ProgramView`), tylko `screen` z `captureTarget` innym niż `window`. Inne źródła dają `404` do czasu kroków E i I.
- Strumień wysyła tylko nowe klatki (bez powtarzania), do 30 kl./s (domyślnie 15). `--max-previews` (domyślnie 8): ponad limit `503` z `Retry-After: 1`. Cechę `source_preview` zgłasza tylko Windows z rendererem.
- `runtime.stats.previews`: `open`, średni czas ścinania i kodowania z ostatniej sekundy oraz `droppedFrames` (klatki przechwycone, ale niezakodowane).
- Testy: wolny klient (nie czyta) zatrzymuje pobieranie klatek, rozłączenie zwalnia źródło, `404`, `503`, obcy `Origin`. Nie ma testu z `renderFps`, bo podgląd nie dotyka pętli programu.

- [x] Studio: w trybie połączonym wybór ekranu z listy `display` (zamiast `getDisplayMedia`). Zapis `displayId`, `width` i `height`.
- [x] Studio: Pixi rysuje podgląd źródła z Bridge jako teksturę (D8). Pauza, gdy karta jest w tle, jak przy monitorze programu.
- [x] Studio: bez Bridge zostaje `getDisplayMedia`.

Zmiany względem planu (strona Studio):

- Podgląd dostają tylko źródła elementów widocznych na kanwie aktywnej sceny. Element ukryty, całkiem przezroczysty albo poza kadrem go nie dostaje. Element w grupie dostaje go zawsze, bo grupa może go przesunąć.
- Naraz najwyżej 8 podglądów, tyle co `--max-previews`. Wygrywa większa widoczna powierzchnia, a przy remisie element wyżej na stosie.
- Podgląd pauzuje, gdy karta jest w tle albo układ monitora chowa edytor (sam Program). Nie pauzuje, gdy Studio nagrywa lokalnie, bo nagranie rysuje kanwę edytora. Pauza zamyka strumień i zwalnia miejsce w Bridge, ale zostawia ostatnią klatkę.
- `503`: Studio czeka tyle, ile mówi `Retry-After`, albo 1 s, plus do 0,5 s losowo. `404`: kolejne próby po 1, 2, 5 i 10 s. Inna odmowa (np. `403`): 10 s.
- `404` na `.rgba` i na `.mjpeg` znaczy, że źródła jeszcze nie ma (np. dokument nie doszedł do Bridge). Studio nie przechodzi wtedy na stałe na JPEG. Robi to dopiero, gdy `.mjpeg` pokaże obraz.
- Wybór ekranu idzie za cechą `screen_capture`, nie `source_preview`. Pusta lista daje komunikat zamiast `getDisplayMedia`. Ekran, którego Bridge nie widzi, ma w inspektorze i na kanwie własny napis.
- Wybór ekranu to jeden krok historii (`assignScreenDisplay`), nawet gdy dodaje nowe źródło. Przejście z okna na ekran usuwa `windowTitle`.
- Bridge: CORS udostępnia nagłówek `Retry-After` (`expose_headers`). Bez tego przeglądarka nie pokaże go Studio.
- Do sprawdzenia na Windows: dziewiąty widoczny ekran, pauza w tle, odłączenie monitora z otwartym podglądem.

### E. Kamery na Windows (1,5 dnia)

- [x] Media Foundation `IMFSourceReader` za `LiveSource` zamiast `nokhwa` (patrz uwaga niżej), wybór formatu (D7) jako czysta funkcja `pick_mode`.
- [x] NV12 w shaderze (dwie tekstury), macierz i zakres z `ColorInfo` (D1). YUY2 na CPU w wątku kamery. MJPEG dekoduje Media Foundation do NV12. Jedna sesja na `deviceId`, wybór formatu dla największego żądania (D6).
- [x] `device_busy`, `permission_denied`, `device_lost` (mapowane z HRESULT, do sprawdzenia na prawdziwej kamerze).
- [x] Studio: wybór kamery i formatu z listy Bridge w trybie połączonym. Podgląd z `/sources/{id}.mjpeg`.
- [x] Studio: dopasowanie kamery wybranej w trybie Standalone po nazwie (D8), testy w `application/`.
- [x] Testy:
  - konwersja NV12 na planszy kolorów dla BT.601 i BT.709, pełny i ograniczony zakres (± 2);
  - wybór formatu dla kilku źródeł z jedną kamerą jako czysta funkcja.

**Uwaga: `IMFSourceReader` zamiast `nokhwa`.** D7 dopuszcza ten zamiennik. `nokhwa` wiąże starszy crate `windows` niż reszta Bridge, a czytnik źródła oddaje NV12 tak, jak wysłał go sterownik, i dekoduje MJPEG systemowym dekoderem. Czytnik jest po `windows` 0.62, który już mamy.

**Jak to działa.**

- `Device.formats` i `video` kamer wypełnia lista urządzeń. Formaty czyta się raz na kamerę (otwarcie urządzenia zapala diodę w niektórych modelach), a kamera, której nie dało się odczytać, dostaje następną próbę po 30 s.
- Klucz sesji to `Camera { id, request }`. Renderer łączy żądania źródeł jednej kamery w największe, a `SourceManager::camera_key` dołącza nowego odbiorcę do sesji, która już jest otwarta. Sesja nieużywana, ale z innym żądaniem, ustępuje miejsca od razu, bez czekania 10 s, bo kamery nie da się otworzyć dwa razy.
- Podgląd kamery w edytorze idzie z `/sources/{id}.mjpeg` jak ekran. Obraz NV12 jest zamieniany na RGBA po stronie CPU.
- `just camera-win` otwiera kamerę, wypisuje formaty, rzeczywisty klatkaż i zapisuje ostatnią klatkę w `camera.png`.

- Czytnik działa asynchronicznie (callback). Synchroniczne `ReadSample` nie wracało dla części kamer po `Shutdown()` źródła i zamknięcie sesji wisiało.
- YUY2 jest konwertowane na CPU w wątku kamery. Zwykłe video processing nie ma przekształcenia YUY2 → NV12 (`0xC00D5212`).
- **Windows nie da kamery programowi uruchomionemu ze ścieżki `\\wsl.localhost\…`** (`0x80070490`, zgoda na kamerę jest przypisana do ścieżki programu). `just run-win`, `camera-win` i `devices-win` kopiują więc `.exe` do `%LOCALAPPDATA%\Moonbase\Bridge\dev` i stamtąd go uruchamiają.

Sprawdzone 11 grudnia na kamerach wirtualnych (Smart Connect z telefonem: YUY2 1280×720, 30 kl/s, poprawne kolory; DroidCam: YUY2 1920×1080, 21–22 kl/s, limit źródła, bo build release daje tyle samo) i na 6 kolejnych zamknięciach sesji. Nie sprawdzone: kamera USB z NV12 lub MJPEG, `device_busy`, `permission_denied`, odłączenie. Testy automatyczne obejmują wybór formatu, konwersję kolorów (CPU i shader, ± 2), lustro i wspólną sesję.

Zmiany względem planu (strona Studio):

- Studio nie miało wyboru kamery ani kamery w panelu dodawania. Doszły oba. W trybie połączonym lista i formaty idą z Bridge. Bez Bridge lista idzie z `enumerateDevices`, z prośbą o dostęp, gdy przeglądarka nie podaje nazw.
- Wybór kamery i formatu to jeden krok historii (`assignCameraDevice`). Kamera zmienia źródło na miejscu, więc wszystkie elementy z tym źródłem idą za nią. Format „Automatycznie” usuwa `width`, `height` i `frameRate`, a Bridge wybiera według D7.
- Inna kamera zachowuje format tylko wtedy, gdy go ma. W przeciwnym razie format wraca na „Automatycznie”.
- Wybór bez Bridge zapisuje nazwę z `MediaDeviceInfo.label` jako nazwę źródła. Dopasowanie bierze nazwę z `enumerateDevices` dla tego `deviceId`, a gdy przeglądarka jej nie poda, nazwę źródła.
- Dopasowanie (D8) działa raz na parę: źródło i identyfikator przeglądarki. Cofnięcie go nie uruchamia ponownie. Gdy nie ma pasującej kamery albo jest ich kilka, Studio próbuje znowu po zmianie listy kamer Bridge. Kilka źródeł zmienia się w jednym kroku historii.
- Identyfikator Bridge (`\\?\…`, `/dev/…`) nigdy nie jest podmieniany po nazwie. Bez Bridge Studio go nie otwiera i prosi o połączenie.
- W trybie połączonym Studio nie otwiera kamery w przeglądarce i zamyka otwarte strumienie, bo kamery nie da się otworzyć dwa razy. Podgląd idzie z `/sources/{id}.mjpeg` jak ekran.
- Lustro robi Studio przy rysowaniu, po przycięciu, tak jak renderer Bridge. Podgląd z Bridge nie jest odbity.
- `device_busy`, `permission_denied`, `device_lost` i kamera, której Bridge nie widzi, mają własny napis na kanwie i w inspektorze.
- Do sprawdzenia na Windows: wybór i format, zajęta kamera, blokada w ustawieniach prywatności, odłączenie z otwartym podglądem, dopasowanie po połączeniu.


### I. Okno na Windows (1 dzień, po E)

- [x] `windows.list` / `windows.listed` (D4), enumeracja `EnumWindows` z filtrem widocznych okien z tytułem, `exe` z procesu.
- [x] Odszukanie okna według D4: bez zgadywania, `window_ambiguous` przy kilku kandydatach, `device_lost` i ponowna próba co 2 s, zmiana rozmiaru okna bez zrywania.
- [x] Studio: przełącznik „Ekran / Okno” w wyborze źródła, lista okien odświeżana przy otwarciu, zapis `windowTitle`. Przy `window_ambiguous` prośba o ponowny wybór przy elemencie.
- [x] Testy: dopasowanie okna jako czysta funkcja:
  - ten sam `hwnd` ze zmienionym tytułem;
  - inny `hwnd` i jeden kandydat;
  - trzy okna Chrome, jedno z równym tytułem;
  - trzy okna Chrome bez równego tytułu (`window_ambiguous`);
  - brak okna.

Zmiany względem planu:

- Dopasowanie okna to czysta funkcja `match_window` w `bridge-platform/src/window.rs`. Kandydaci to okna widoczne, z tytułem, nie ukryte (`DWMWA_CLOAKED`) i nie narzędziowe. Okno zminimalizowane jest kandydatem, ale nie ma go na liście dla Studio.
- `exe` i klasa są porównywane bez wielkości liter. W identyfikatorze `exe` jest małymi literami. Klasa może zawierać `:`, więc `hwnd` to część po ostatnim dwukropku.
- Okno znalezione po klasie i tytule Bridge zapamiętuje tylko w pamięci. Przy kolejnym otwarciu sesji sprawdza je zaraz po zapisanym `hwnd`.
- Strażnik sesji co sekundę sprawdza, czy pod `hwnd` jest ten sam proces. Zamknięcie okna albo `hwnd` zajęty przez inny program daje `device_lost`. Ponowną próbę co 2 s robi menedżer sesji, tak jak przy ekranie. `window_ambiguous` też jest ponawiane co 2 s, więc zamknięcie nadmiarowych okien samo przywraca obraz.
- `width` i `height` w `windows.listed` to rozmiar całego okna w pikselach fizycznych (`DWMWA_EXTENDED_FRAME_BOUNDS`), a nie obszar klienta. Tyle daje WGC, niezależnie od DPI. Kontrakt i schemat mówią to teraz wprost.
- Po zmianie rozmiaru okna jedna klatka ma jeszcze stary rozmiar puli. Bridge kopiuje z niej tylko widoczną część (`CopySubresourceRegion`), dla ekranu to cała tekstura.
- Sesja WGC ekranu i okna ma wspólny początek (`capture::start`) i wspólne sprzątanie (`Running`). Ekran ma swojego strażnika monitora, okno swojego strażnika `hwnd`.
- `windows.list` czyta listę w wątku blokującym. `windows.listed` przychodzi po `ack`.
- Odmowa dostępu przy `CreateForWindow` (`E_ACCESSDENIED`, np. okno administratora) daje `permission_denied`. Okna programu, którego `exe` nie da się odczytać, nie ma na liście.
- Ścieżka jest wybierana przy otwarciu, według karty monitora, na którym jest okno. Przeniesienie okna na inny monitor nie zrywa sesji.
- Element okna był wcześniej zgłaszany jako `unsupported`. Ten kod zniknął z renderera, bo żadne źródło ekranu go już nie zgłasza.
- `source.error` zgłasza tylko Program. Okno tylko w scenie edytora czeka na obraz bez komunikatu `window_ambiguous`, tak jak dziś ekran.
- Aplikacje UWP mają ten sam `exe` i klasę (`ApplicationFrameHost.exe`, `ApplicationFrameWindow`). Po restarcie rozróżnia je tylko tytuł.
- Studio: przełącznik „Ekran / Okno” pokazuje się przy cesze `window_capture`. Klucz podglądu okna to sam `displayId` (`window:…`), bez sprawdzania listy urządzeń. Wybór okna to jeden krok historii, a powrót do ekranu usuwa `windowTitle`. Przy `window_ambiguous` inspektor pokazuje prośbę i przycisk „Wybierz okno”, a kanwa napis zamiast „Czekam na podgląd”.
- `just window-win [numer] [sekundy]` wypisuje okna, przechwytuje jedno, wypisuje zmiany statusu i rozmiaru i zapisuje `window.png`. Sprawdzone 11 grudnia: 5 okien na liście (Spotify, Claude, Cursor, Opera, Smart Connect), okno Spotify 1979×1108 przechwycone ścieżką pamięci, rozmiar klatki równy rozmiarowi z listy.
- Do sprawdzenia na Windows: zmiana rozmiaru przeciąganiem, minimalizacja, zamknięcie i ponowne otwarcie programu, trzy okna Chrome ze zmienionymi tytułami, okno uruchomione jako administrator, monitor 150% DPI, okno na monitorze innej karty, Windows 10.

### J. Odporność (1 dzień, po C)

- [x] Utrata urządzenia wgpu: odtworzenie `Gpu` i `Compositor` w pętli programu, ostatnia klatka na `FrameBus` w tym czasie (D12). Dotyczy też obrazów i tekstu z etapu 7.
- [x] Utrata urządzenia D3D11 przechwytywania: ponowne otwarcie sesji z tymi samymi odbiorcami, ponowny wybór ścieżki, odstępy 1, 2, 5, 10 s.
- [x] Wstrzykiwanie błędów w testach:
  - atrapa `LiveSource`, która przestaje dawać klatki, zgłasza błąd i wraca;
  - wymuszony błąd współdzielenia (przejście na CPU w trakcie);
  - `ID3D12Device5::RemoveDevice` w binarce Windows;
  - atrapa `ffmpeg` sprawdza, że strumień nie miał przerwy.

Zmiany względem planu:

- Utratę urządzenia wykrywają cztery miejsca: callback `wgpu`, błąd OOM albo wewnętrzny `wgpu`, `GetDeviceRemovedReason` renderera i panika `wgpu` w pętli (`poll` panikuje na utraconym urządzeniu). Stan jest sprawdzany też przed publikacją klatki.
- Błąd walidacji `wgpu` to nie utrata. W buildzie debug panikuje, w release trafia raz do logu.
- Pierwsze odtworzenie rusza od razu, kolejne po 1, 2, 5 i 10 s. Utrata do 5 s po odtworzeniu liczy odstępy dalej.
- Cztery pierwsze próby biorą tylko kartę sprzętową, potem może być programowa. Karta z `--gpu`, której nie ma, ustępuje domyślnej. `capabilities.renderer` się nie zmienia.
- Po resecie renderera od nowa otwierają się tylko sesje ekranu i okna, bo korzystają z jego karty. Kamery działają dalej i nie zgłaszają `device_lost`. Ekran i okno zgłaszają `device_lost`, a po powrocie `source.recovered`.
- Zwykłe ponowne próby (brak monitora, okna albo kamery) zostają co 2 s (D4). Odstępy 1, 2, 5, 10 s obowiązują tylko po utracie urządzenia, do powrotu źródła.
- Stare subskrypcje źródeł żyją, aż nowy `Compositor` zasubskrybuje, więc sesje się nie zamykają.
- Sesja przechwytywania sprawdza swoje urządzenie D3D11 co sekundę i przy błędach kopii.
- `wgpu` jest przypięte na `=30.0.2`, bo odtwarzanie zależy od tego, jak ta wersja zgłasza utratę.
- Atrapa `ffmpeg` ma scenariusz `report`: liczba klatek, najdłuższa przerwa i czarne klatki po pierwszym obrazie.
- `just recovery-win` usuwa prawdziwe urządzenie Direct3D 12 w trakcie strumienia. Na RX 9070 XT przechodzi: strumień bez przerwy, ekran wraca na ścieżkę `gpu`, po 8 resetach liczba uchwytów nie rośnie. Ten test nie usuwa urządzenia D3D11 przechwytywania.
- Do sprawdzenia ręcznie: `Win+Ctrl+Shift+B` w trakcie `live` (kamień milowy, punkt 10).

### F. Lista audio w Studio (0,25 dnia)

- [x] Studio: `programMicDeviceId` i wyjście odsłuchu wybierane z listy Bridge w trybie połączonym. Dźwięk nadal `anullsrc` do etapu 9.

Zmiany względem planu:

- Pola `programMicDeviceId` nie ma w dokumencie. Mikrofon programu to źródło `audio` na kanale miksera. W trybie połączonym wybór mikrofonu w mikserze pokazuje listę `audio_input` z Bridge i zapisuje identyfikator punktu końcowego MMDevice w `deviceId`. Wiersz w opcjach zostaje wyłączony, tak jak kamera po kroku E.
- Wyjście odsłuchu jest w dokumencie: `settings.audio.monitorDeviceId`. Brak pola to wyjście systemowe. W etapie 9 odsłuch gra Bridge, bo tam jest miks, a Bridge dostaje tylko dokument. Bridge pomija nieznane pola, więc kod Bridge się nie zmienia. Pole dochodzi do `bridge-project` w etapie 9.
- Do etapu 9 dźwięk gra przeglądarka. Studio otwiera mikrofon i wyjście przeglądarki o tej samej nazwie co urządzenie Bridge. Bez pasującej nazwy kanał nie ma poziomu, a odsłuch gra na wyjściu systemowym.
- Mikrofon wybrany bez Bridge jest dopasowywany po nazwie, jak kamera (D8). Nazwa MMDevice to ta sama nazwa, którą podaje przeglądarka. Wpis „Domyślne” z Chrome dopasowuje się po nazwie za myślnikiem, a bez niej do urządzenia z `isDefault`. Nazwa źródła się nie zmienia.
- Lista audio z Bridge jest używana tylko wtedy, gdy Bridge ją zgłasza. Bridge bez listy audio (Linux) zostawia wybór z przeglądarki, więc nie ma osobnego napisu o pustej liście.
- Przeglądarka nadal prosi o dostęp do mikrofonu także w trybie połączonym, bo bez nazw nie da się znaleźć urządzenia o tej samej nazwie.
- Napisy o mikrofonie (brak w Bridge, kilka o tej samej nazwie, brak w przeglądarce, potrzebny Bridge) są w inspektorze kanału.
- Do sprawdzenia na Windows: dwa takie same mikrofony USB, zmiana wyjścia odsłuchu w trakcie, dopasowanie po połączeniu.

### G. Przeniesione z etapu 7 (2,5 dnia)

- [x] Wideo z pliku: `ffmpeg` jako dekoder do `LiveSource` (asset z cache Bridge, pętla, pauza poza programem).
- [x] Blur i maska alfa w `bridge-render` (efekty elementu).
- [x] Obrys i cień tekstu.
- [x] Element `animation`: wideo z pliku przez dekoder wideo, GIF / WebP / APNG jako pierwsza klatka.

Zmiany względem planu:

Efekty:

- Bridge liczy efekty jak Studio. Działa pierwszy włączony blur i pierwsza włączona maska. Pozostałe efekty Bridge pomija i ostrzega o nich w logu. (Tak było na etapie 8; od kontraktu `1.26` Bridge rysuje wszystkie efekty z [element-effects.md](./element-effects.md).)
- Element z efektem jest najpierw rysowany na osobnej warstwie, przed głównym przebiegiem. Tryb mieszania działa na całą warstwę.
- Blur to algorytm Pixi w pikselach wyjścia. Wychodzi poza ramkę elementu o dwa razy siłę blura, tak jak w Pixi.
- Maska to obraz rozciągnięty na ramkę elementu. Jest nakładana po blurze. O przezroczystości decyduje kanał czerwony razy alfa, jak w Pixi.
- Gdy brakuje obrazu maski, element nie jest rysowany, a źródło maski zgłasza `asset_missing`. Studio rysuje wtedy element bez maski. Na program nie może trafić to, co maska miała zakryć.
- Gdy warstwa jest za duża dla karty, element bez maski jest rysowany bez blura. Element z maską nie jest rysowany.

Tekst:

- Obrys to prawdziwy kontur pod wypełnieniem (`zeno`, łączenie `miter` 10). Blok tekstu rośnie jak w Pixi.
- Cień rzucają tylko obrys i wypełnienie, nie podkreślenie ani przekreślenie. Rozmycie to Gauss o sigmie `blur / 2`.
- Obrys ma najwyżej 256 px, a rozmycie cienia najwyżej 512 px.

Wideo:

- Dekoder to sesja `SourceManager`. Klucz to plik, początek, koniec, pętla, tempo, liczba klatek na sekundę, `autoplay` i `restartOnSceneActivate`. Elementy z równym kluczem dzielą jeden dekoder.
- `ffmpeg` oddaje klatki NV12 (z alfą: BGRA) w tempie programu. Tempo trzyma Bridge, bez `-re`: nieczytany potok zatrzymuje `ffmpeg`.
- Wideo poza programem stoi. Po 10 s proces się zamyka, a Bridge pamięta pozycję. Z `restartOnSceneActivate` wideo po powrocie gra od początku.
- Bez pętli zostaje ostatnia klatka. Z `autoplay: false` zostaje pierwsza.
- Liczą się ustawienia elementu, tak jak w Studio. Studio nie używa dziś `startTime`, `endTime`, `playbackRate`, `autoplay` ani `restartOnSceneActivate`, więc przy wartościach domyślnych obraz jest ten sam. `playbackRate` jest ograniczone do 0,25–4.
- Alfa działa dla plików z kanałem alfa, w tym WebM VP8 i VP9 (dekoder `libvpx`).
- Gdy `ffmpeg` padnie, źródło zgłasza `decode_failed`. Po 2 s Bridge otwiera je od tej samej pozycji.
- Brak pliku w cache to `asset_missing`, brak `ffmpeg` to `unsupported`.
- Poza zakresem: wideo spod `remoteUrl` (`unsupported`), dźwięk z pliku i zmniejszanie dużych klatek w dekoderze.

Animacja:

- Element `animation` rysuje się jak w Studio. `mediaKind: video` gra przez ten sam dekoder co wideo z pliku. Każdy inny rodzaj (GIF, WebP, APNG) to pierwsza klatka, jak `drawStill` w Pixi.
- Ze źródła liczy się tylko `playbackMode`: `loop` to pętla. Wideo gra od razu, od początku, w normalnym tempie. Bez pętli zostaje ostatnia klatka.
- Studio używa `trigger`, `startOffsetMs`, `startPositionMs`, `durationMs`, `repeatCount`, `playbackRate`, `endBehavior`, `resetOnSceneStart`, `pauseOnHide` i `volume` tylko w podglądzie w inspektorze. Bridge też ich nie używa, więc program pokazuje to samo co edytor. Domyślne `trigger: manual` nie zatrzymuje animacji.
- Dopasowanie `contain`, bez zaokrąglenia rogów, jak w Pixi.
- Błędy jak przy obrazie i wideo: brak pliku `asset_missing`, plik spod `remoteUrl` `unsupported`, zły plik `decode_failed`. `browser` nadal zgłasza `unsupported`.
- Poza zakresem: animowany GIF, WebP i APNG (Studio też pokazuje pierwszą klatkę), wyzwalacze i `endBehavior`.

Do sprawdzenia ręcznie na Windows:

- MP4 i WebM z alfą widoczne w VLC.
- Animacja MP4 z `playbackMode` `once` i `loop` widoczna w VLC.
- Przejście na inną scenę i powrót.
- Zabicie `ffmpeg.exe` dekodera w trakcie odtwarzania.
- Blur i maska obok monitora programu w Studio.

### H. Linux (około 3 dni, przesunięty na koniec)

Operator przesunął Linuksa na sam koniec 12 grudnia 2026, po dalszych etapach. Cały plan, z decyzjami, punktami styku, testami i pytaniami: [linux-plan.md](./linux-plan.md). Rozpoznanie zmieniło trzy rzeczy względem pierwotnego planu: kamery idą przez `v4l`, nie `nokhwa`, token przywrócenia ma trzymać Bridge, nie dokument (do zgody operatora), a praca zajmie około 3 dni, nie 1,5.

- [ ] Ekran: portal ScreenCast i PipeWire z tokenem przywrócenia (D11).
- [ ] Kamery: V4L2 przez `v4l`.
- [ ] CI Linux: testy `bridge-platform` bez urządzeń.

### M. Kamień milowy i domknięcie (0,5–1 dnia)

- [x] Sprawdzenie na Windows według listy niżej.
- [x] `plan.md`: punkty etapu 8 odhaczone, sekcja „Stan” w tym dokumencie.

## Stan

Etap 8 zamknięty na Windows 14 grudnia 2026. Kroki A–G, I i J są zrobione, kamień milowy przeszedł. Gałąź `feature/devices-cameras` w obu repozytoriach, jeszcze bez PR.

- Otwarte: krok H (Linux) przesunięty na koniec, po dalszych etapach. Plan w [linux-plan.md](./linux-plan.md).
- Poza etapem: źródło „Przeglądarka” na Program Output czeka na decyzję o silniku (`plan.md`, punkt 10). Bridge zgłasza je jako `unsupported`.
- Listy „Do sprawdzenia” przy krokach zostają jako sprawdzenia przy okazji (np. Windows 10, 150% DPI, dwa takie same mikrofony USB).

## Kamień milowy

Bridge na Windows (`just run-win`), MediaMTX w WSL, Studio w przeglądarce na hoście, VLC na Windows.

1. Opcje Studio pokazują monitory, kamery i urządzenia audio z Bridge. Podłączenie kamery USB dopisuje ją w ciągu 2–3 s.
2. Scena z ekranem (z kursorem i bez), oknem przeglądarki i kamerą. W edytorze podgląd z Bridge, w VLC to samo. „Pomiar” pokazuje ścieżkę `gpu` dla ekranu i okna. Bridge z `--capture-path cpu` daje ten sam obraz, a „Pomiar” pokazuje `cpu` z przyczyną.
3. Zmiana rozmiaru przechwytywanego okna i jego zamknięcie: fit dopasowuje się sam, po zamknięciu `device_lost`, po ponownym otwarciu aplikacji okno wraca samo. Przy trzech oknach Chrome i zmienionych tytułach Bridge nie pokazuje żadnego, a Studio prosi o wybór (`window_ambiguous`).
4. Kamera wybrana bez Bridge, potem połączenie: Studio samo podmienia ją na kamerę Bridge o tej samej nazwie.
5. Przełączenie sceny z kamerą tam i z powrotem w ciągu 10 s: kamera nie otwiera się od nowa (dioda nie gaśnie).
6. Odłączenie kamery w trakcie `live`: `source.error` `device_lost`, reszta programu rysuje się dalej, transmisja trwa. Podłączenie z powrotem: obraz wraca sam.
7. Kamera zajęta przez inny program: `device_busy` w logu i w Studio.
8. 2 godziny `live` 1080p30 z ekranem, oknem i kamerą oraz otwartymi podglądami w edytorze: `speed` około 1,0, brak spóźnionych klatek, pamięć procesu i liczba uchwytów płaskie, `ageMs` źródeł stały.
9. Bez Bridge Studio nadal nagrywa lokalnie z `getDisplayMedia` i `getUserMedia`.
10. Restart sterownika karty w trakcie `live` (`Win+Ctrl+Shift+B`): RTMP trwa, program wraca w ciągu kilku sekund, źródła zgłaszają `device_lost` i `source.recovered`.

### Wyniki

- Punkty 1–7, 9 i 10 sprawdzone ręcznie przez operatora na Windows 14 grudnia 2026, bez uwag.
- Punkt 8 (12 grudnia 2026, RX 9070 XT): około 2 godzin `live` 1080p30 z ekranem, oknem, kamerą, animacją MP4 i otwartymi podglądami. `speed` 1,0, zero spóźnionych klatek. Próbki co 5 minut: uchwyty 1202–1212, pamięć prywatna 618–631 MB, bez wzrostu. CPU Bridge około 0,7 rdzenia. W logu brak błędów, tylko znane ostrzeżenia (źródło przeglądarki `unsupported`, brakujące assety starych elementów).

## Poza etapem

- Wybór karty i kreator konfiguracji w Studio (etap 10, D2).
- DXGI Desktop Duplication jako zapasowy sposób przechwytywania monitora (Windows 10 bez ramki, starsze systemy). Decyzja po pomiarze w C.
- Ścieżka GPU dla kamer (dekodowanie MJPEG na GPU) i dla Linuksa (DMA-BUF z PipeWire do Vulkana). Kamery USB i tak przesyłają dane przez CPU.
- Rotacja klatki (kamery z telefonu) (D1).
- Synchronizacja obrazu z dźwiękiem: etap 9, na `captured_ns` (D1a).
- Miks programu, mikrofon kamery i dźwięk z ekranu (etap 9).
- macOS.
- Przejścia między scenami (etap 10).

## Otwarte pytania

- **Termin.** Kroki A–M to około 15 dni pracy (ścieżka GPU z próbą dokłada 2 dni do kroku C, odporność z kroku J 1 dzień), a do 18 grudnia zostało 9 dni razem z etapem 9. Operator zdecydował 9 grudnia 2026: cały etap 8, łącznie z Linuksem i rzeczami z etapu 7, idzie przed etapem 9. Ryzyko: miks programu (etap 9) nie zdąży przed 18 grudnia. Przegląd postępu przy kamieniu milowym kroku C.
- **Laptop z dwiema kartami.** Ścieżka CPU działa, ale kosztuje: 4K60 to około 2 GB/s w każdą stronę. Jeśli pomiar w C pokaże spóźnione klatki, trzeba zdecydować, czy Bridge ma podpowiadać przełączenie renderera na kartę z monitorem (jak OBS), czy kopiować między kartami na GPU.

## Zadania w Linearze

| Zadanie | Repo | Kroki | Zależy od |
| --- | --- | --- | --- |
| Kontrakt 1.5 i dokumenty etapu 8 | Bridge, Studio (typy) | A | — |
| Lista urządzeń na Windows | Bridge | B | A |
| Ekran na Windows | Bridge | C | B |
| Wybór ekranu i podgląd źródła z Bridge | Bridge, Studio | D | C |
| Kamery na Windows | Bridge, Studio | E | B, D |
| Okno na Windows | Bridge, Studio | I | C, D |
| Odporność: utrata GPU i urządzeń | Bridge | J | C |
| Lista audio w Studio | Studio | F | B |
| Wideo z pliku, blur, maska, obrys i cień tekstu | Bridge | G | — |
| Linux: ekran i kamery | Bridge, Studio | H | C, E |
| Kamień milowy | Bridge, Studio | M | A–J |

## Dopisane później: częstość klatek przechwytywania

Windows.Graphics.Capture czeka na pełną liczbę odświeżeń monitora, a domyślny najkrótszy odstęp klatek to 16 ms. Na monitorze 200 Hz dawało to najwyżej 50 kl./s, zauważone przy stronach `browser` 20 grudnia 2026. Bridge prosi teraz o 9 ms dla ekranów, okien i stron (`crates/bridge-platform/src/capture_pace.rs`).

Zmierzone na 200 Hz: odstęp 1 ms daje 200 kl./s, 8 ms 100, 9 ms 99, 12 ms 67, 15 ms 59. Wybrano 9 ms, bo daje co najmniej 60 kl./s przy każdym popularnym odświeżaniu (60 do 360 Hz, test w tym samym pliku) i nie leży na granicy całych odświeżeń, gdzie odstępy klatek skakały.
