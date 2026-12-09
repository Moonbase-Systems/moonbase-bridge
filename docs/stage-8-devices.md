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
pub struct VideoFrame { pub seq: u64, pub width: u32, pub height: u32, pub pixels: FramePixels }
pub enum FramePixels {
    /// Klatka w pamięci CPU (ścieżka zapasowa, kamery USB, Linux bez DMA-BUF).
    Cpu { format: PixelFormat, data: Bytes },
    /// Klatka na GPU: współdzielona tekstura na karcie renderera (D2).
    Gpu(SharedTexture),
}
pub enum PixelFormat { Bgra8, Nv12 }

/// Źródło na żywo: ostatnia klatka, bez kolejki.
pub struct LiveSource {
    pub frames: watch::Receiver<Option<Arc<VideoFrame>>>,
    pub status: watch::Receiver<LiveStatus>,
    /// Którą ścieżką idą klatki i dlaczego (D2).
    pub path: watch::Receiver<CapturePath>,
}
```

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
- **`HWND` nie przetrwa restartu aplikacji.** `id` to `window:{exe}:{klasa okna}:{hwnd}`, np. `window:chrome.exe:Chrome_WidgetWin_1:0x1A2B3C`. Trafia do `ScreenSource.displayId` przy `captureTarget: window`, więc dokument się nie zmienia. Bridge szuka okna tak:
  1. `hwnd` wciąż istnieje i należy do tego samego `exe`: to okno;
  2. w przeciwnym razie okno tego samego `exe` i tej samej klasy, z tytułem najbliższym zapisanemu (`ScreenSource` nie trzyma tytułu, więc bierze pierwsze; Studio może dopisać tytuł do `name` źródła);
  3. brak okna: `device_lost`, element pusty, ponowna próba co 2 s.

Przechwytywanie idzie przez tę samą sesję WGC co monitor (WGC przyjmuje `HWND`), więc okno ma te same dwie ścieżki co ekran (D2). Zmiana rozmiaru okna zmienia rozmiar klatki, a fit elementu dopasowuje się sam, bo rozmiar mediów pochodzi z ostatniej klatki. Okno zminimalizowane nie daje nowych klatek: zostaje ostatnia.

Na Linuksie okno wybiera użytkownik w oknie portalu (D11), więc `windows.list` zwraca pustą listę, a Studio pokazuje przycisk „Wybierz w systemie”.

### D5. Kursor

`ScreenElement.settings.showCursor` przekłada się na `IsCursorCaptureEnabled` sesji WGC. Jedna sesja przechwytywania przypada na parę (`displayId`, `showCursor`). Dwa elementy z tym samym ekranem i tym samym ustawieniem kursora dzielą sesję.

### D6. Czas życia przechwytywania

`SourceManager` w `bridge-platform` trzyma sesje przechwytywania, których ktoś potrzebuje. Potrzebują ich:

- scena programu, gdy renderer rysuje (jest odbiorca klatek);
- otwarty podgląd źródła (D8).

Sesja nieużywana przez 10 s jest zamykana. Dzięki temu „Na program” tam i z powrotem nie otwiera kamery od nowa, a kamera nie świeci diodą bez potrzeby. Otwarcie sesji nie blokuje tiku: do pierwszej klatki element jest pusty, bez błędu.

### D7. Kamery na Windows: `nokhwa` z Media Foundation

- `deviceId` to symbolic link Media Foundation, stały dla tego samego portu USB.
- Format wybierany jest tak, żeby był najbliżej `settings` (rozdzielczość, potem klatkaż), a bez `settings` najbliżej `outputProfile`.
- Preferowane formaty: NV12, potem YUY2, potem MJPEG.
- NV12 idzie na GPU jako dwie płaszczyzny i jest konwertowane w shaderze (BT.709, zakres ograniczony). YUY2 i MJPEG są konwertowane na CPU do BGRA w wątku kamery.
- Kamera zajęta przez inny program daje `source.error` `device_busy`. Zablokowana w ustawieniach prywatności Windows daje `permission_denied`.

Jeśli `nokhwa` okaże się za mało stabilne na Windows, zamiennikiem jest bezpośrednie `IMFSourceReader` przez `windows`. Decyzja po kroku F.

### D8. Podgląd źródła w edytorze: z Bridge w trybie połączonym

`deviceId` i `displayId` w dokumencie pochodzą z listy Bridge. Przeglądarka nie otworzy kamery po symbolic linku Media Foundation, więc w trybie połączonym edytor Pixi pokazuje źródło z Bridge:

- `GET /sources/{sourceId}.mjpeg` to strumień tego samego rodzaju co `/program.mjpeg` z D13 etapu 7. Rozmiar jest pomniejszony do szerokości z `?width=`, domyślnie 640. Klatkaż jest niski (domyślnie 15 kl./s).
- Pixi rysuje `<img>` jako teksturę w miejscu elementu.
- Bez Bridge (tryb Standalone) zostaje `getUserMedia` / `getDisplayMedia` jak dziś, tylko lokalnie.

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
- Nowe kody `source.error`: `device_busy`, `permission_denied`. `device_lost` już jest.
- Komenda `windows.list` i zdarzenie `windows.listed { windows: WindowInfo[] }` (D4).
- `GET /sources/{sourceId}.mjpeg` (D8).
- `capabilities.features`: `screen_capture`, `window_capture`, `camera_capture`, `source_preview`.
- `capabilities.renderer.adapters?: { name, backend, software, selected }[]`: karty, które Bridge widzi (D2).
- `runtime.stats.sources?: { sourceId, path: 'gpu' | 'cpu', reason?, fps }[]`: ścieżka i klatkaż każdego źródła na żywo. Przyczyny `cpu`: `other_adapter`, `not_dx12`, `share_failed`.

### D11. Linux na końcu etapu

- Ekran: portal ScreenCast (`ashpd`) i PipeWire (`pipewire`) z tokenem przywrócenia. Pole `restoreToken` w opcjach Studio już czeka.
- Kamery: V4L2 przez `nokhwa`, `deviceId` to ścieżka z `/dev/v4l/by-id/`.

Portal wymaga zgody użytkownika w oknie systemu przy pierwszym wyborze. Portal sam pozwala wybrać monitor albo okno. To inny przepływ niż na Windows, więc jest osobnym krokiem pod koniec etapu.

## Kroki

### A. Kontrakt 1.5 i dokumenty (0,5 dnia)

- [ ] `contract.md` i typy według D10, `CONTRACT_VERSION` 1.5, `just schema`. Nowe przykłady: `devices-changed.json` z monitorem i kamerą, `windows-listed.json`, `source-error-device-busy.json`. Studio: `pnpm bridge:types`.
- [ ] `architecture.md`: `bridge-platform` i przepływ klatki źródła.

### B. `bridge-platform`: lista urządzeń na Windows (1 dzień)

- [ ] Monitory z `QueryDisplayConfig` (D3), kamery z Media Foundation, audio z `cpal`.
- [ ] Odpytywanie co 2 s, `devices.changed` przy zmianie, snapshot po handshake z aktualną listą (D9).
- [ ] Testy: porównanie list i kolejność bez systemu. Binarka Windows wypisuje listę (`just devices-win`).

### C. Ekran na Windows (3 dni)

- [ ] Najpierw rozpoznanie: czy `windows-capture` przyjmie urządzenie D3D11 z wybranej karty i odda surową teksturę klatki. Jeśli nie, sesja WGC przez crate `windows` (D2).
- [ ] Sesja WGC za portem `LiveSource` (D1), sesja na parę (`displayId`, `showCursor`) (D5), `SourceManager` z czasem życia 10 s (D6), ramka wyłączona na Windows 11.
- [ ] Ścieżka CPU: mapowanie klatki, `VideoFrame::Cpu`, tekstura `Bgra8Unorm` wgrywana przy nowym `seq`. Fit, crop i zaokrąglenie jak przy obrazie. Rozmiar mediów z ostatniej klatki.
- [ ] Ścieżka GPU: tekstura współdzielona z uchwytem NT, fence D3D11 ↔ D3D12, dwie tekstury na zmianę, import do wgpu przez `hal` (D2). Wybór ścieżki według LUID karty i backendu, przejście na CPU przy błędzie współdzielenia.
- [ ] `--gpu` / `MOONBASE_BRIDGE_GPU`, `capabilities.renderer.adapters`, `runtime.stats.sources` (D10). Studio: ścieżka każdego źródła w „Pomiarze” z podpowiedzią przy `cpu`.
- [ ] `source.error` `device_lost` i `source.recovered` przy odłączeniu i powrocie monitora. Zamiast `unsupported` dla `screen` z `captureTarget: display`.
- [ ] Testy: atrapa `LiveSource` w `tests/live.rs` (piksele, nowa klatka podmienia teksturę, brak klatki to pusty element). Wybór ścieżki jako czysta funkcja (ta sama karta i DX12, inna karta, Vulkan, błąd współdzielenia). Na Windows binarka testowa przechwytuje główny monitor przez 2 s obiema ścieżkami i porównuje piksel środka (± 2).
- [ ] **Mini kamień milowy:** ekran w VLC, `speed` około 1, ścieżka `gpu` w „Pomiarze”. Pomiar obu ścieżek (czas CPU Bridge, spóźnione klatki) przy 1080p30 i 4K → 1080p. Wymuszenie ścieżki CPU flagą diagnostyczną `--capture-path cpu` daje ten sam obraz.

### D. Studio: wybór ekranu i podgląd z Bridge (1,5 dnia)

- [ ] Bridge: `GET /sources/{sourceId}.mjpeg` na tym samym mechanizmie co `/program.mjpeg`, budzi `SourceManager`.
- [ ] Studio: w trybie połączonym wybór ekranu z listy `display` (zamiast `getDisplayMedia`). Zapis `displayId`, `width` i `height`.
- [ ] Studio: Pixi rysuje podgląd źródła z Bridge jako teksturę (D8). Pauza, gdy karta jest w tle, jak przy monitorze programu.
- [ ] Studio: bez Bridge zostaje `getDisplayMedia`.

### E. Kamery na Windows (1,5 dnia)

- [ ] `nokhwa` z Media Foundation za `LiveSource`, wybór formatu (D7).
- [ ] NV12 w shaderze (dwie tekstury, BT.709 ograniczony). YUY2 i MJPEG na CPU.
- [ ] `device_busy`, `permission_denied`, `device_lost`.
- [ ] Studio: wybór kamery i formatu z listy Bridge w trybie połączonym. Podgląd z `/sources/{id}.mjpeg`.
- [ ] Studio: dopasowanie kamery wybranej w trybie Standalone po nazwie (D8), testy w `application/`.
- [ ] Testy: konwersja NV12 na planszy kolorów (± 2), wybór formatu jako czysta funkcja.

### I. Okno na Windows (1 dzień, po E)

- [ ] `windows.list` / `windows.listed` (D4), enumeracja `EnumWindows` z filtrem widocznych okien z tytułem, `exe` z procesu.
- [ ] Odszukanie okna według D4, `device_lost` i ponowna próba co 2 s, zmiana rozmiaru okna bez zrywania.
- [ ] Studio: przełącznik „Ekran / Okno” w wyborze źródła, lista okien odświeżana przy otwarciu.
- [ ] Testy: dopasowanie okna jako czysta funkcja (ten sam `hwnd`, inne `hwnd` z tym samym `exe` i klasą, brak okna).

### F. Lista audio w Studio (0,25 dnia)

- [ ] Studio: `programMicDeviceId` i wyjście odsłuchu wybierane z listy Bridge w trybie połączonym. Dźwięk nadal `anullsrc` do etapu 9.

### G. Przeniesione z etapu 7 (2,5 dnia)

- [ ] Wideo z pliku: `ffmpeg` jako dekoder do `LiveSource` (asset z cache Bridge, pętla, pauza poza programem).
- [ ] Blur i maska alfa w `bridge-render` (efekty elementu).
- [ ] Obrys i cień tekstu.

### H. Linux (1,5 dnia)

- [ ] Ekran: portal ScreenCast i PipeWire z tokenem przywrócenia (D11). Studio zapisuje token w `restoreToken`.
- [ ] Kamery: V4L2 przez `nokhwa`.
- [ ] CI Linux: testy `bridge-platform` bez urządzeń.

### M. Kamień milowy i domknięcie (0,5–1 dnia)

- [ ] Sprawdzenie na Windows według listy niżej.
- [ ] `plan.md`: punkty etapu 8 odhaczone, sekcja „Stan” w tym dokumencie.

## Kamień milowy

Bridge na Windows (`just run-win`), MediaMTX w WSL, Studio w przeglądarce na hoście, VLC na Windows.

1. Opcje Studio pokazują monitory, kamery i urządzenia audio z Bridge. Podłączenie kamery USB dopisuje ją w ciągu 2–3 s.
2. Scena z ekranem (z kursorem i bez), oknem przeglądarki i kamerą. W edytorze podgląd z Bridge, w VLC to samo. „Pomiar” pokazuje ścieżkę `gpu` dla ekranu i okna. Bridge z `--capture-path cpu` daje ten sam obraz, a „Pomiar” pokazuje `cpu` z przyczyną.
3. Zmiana rozmiaru przechwytywanego okna i jego zamknięcie: fit dopasowuje się sam, po zamknięciu `device_lost`, po ponownym otwarciu aplikacji okno wraca samo.
4. Kamera wybrana bez Bridge, potem połączenie: Studio samo podmienia ją na kamerę Bridge o tej samej nazwie.
5. Przełączenie sceny z kamerą tam i z powrotem w ciągu 10 s: kamera nie otwiera się od nowa (dioda nie gaśnie).
6. Odłączenie kamery w trakcie `live`: `source.error` `device_lost`, reszta programu rysuje się dalej, transmisja trwa. Podłączenie z powrotem: obraz wraca sam.
7. Kamera zajęta przez inny program: `device_busy` w logu i w Studio.
8. 30 minut `live` 1080p30 z ekranem i kamerą: `speed` około 1,0, brak spóźnionych klatek, pamięć płaska.
9. Bez Bridge Studio nadal nagrywa lokalnie z `getDisplayMedia` i `getUserMedia`.

## Poza etapem

- Wybór karty i kreator konfiguracji w Studio (etap 10, D2).
- DXGI Desktop Duplication jako zapasowy sposób przechwytywania monitora (Windows 10 bez ramki, starsze systemy). Decyzja po pomiarze w C.
- Ścieżka GPU dla kamer (dekodowanie MJPEG na GPU) i dla Linuksa (DMA-BUF z PipeWire do Vulkana). Kamery USB i tak przesyłają dane przez CPU.
- Miks programu, mikrofon kamery i dźwięk z ekranu (etap 9).
- macOS.
- Przejścia między scenami (etap 10).

## Otwarte pytania

- **Termin.** Kroki A–M to około 12–13 dni pracy (ścieżka GPU dokłada 1,5 dnia do kroku C), a do 18 grudnia zostało 9 dni razem z etapem 9. Operator zdecydował 9 grudnia 2026: cały etap 8, łącznie z Linuksem i rzeczami z etapu 7, idzie przed etapem 9. Ryzyko: miks programu (etap 9) nie zdąży przed 18 grudnia. Przegląd postępu przy kamieniu milowym kroku C.
- **Tytuł okna w dokumencie.** `ScreenSource` nie ma pola na tytuł okna, więc przy kilku oknach tej samej aplikacji Bridge bierze pierwsze (D4). Jeśli to przeszkadza, dokument dostaje opcjonalne `settings.windowTitle` (zmiana formatu w Studio).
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
| Lista audio w Studio | Studio | F | B |
| Wideo z pliku, blur, maska, obrys i cień tekstu | Bridge | G | — |
| Linux: ekran i kamery | Bridge, Studio | H | C, E |
| Kamień milowy | Bridge, Studio | M | A–I |
