# Plan prac

Bridge to proces w Rust bez okna (na Windows z ikoną w zasobniku). Studio edytuje dokument, Bridge go wykonuje: jeden Program Output, miks, RTMP przez FFmpeg. Termin był 18 grudnia 2026. Mapa kodu i dokumentów: [README.md](./README.md). Zadania są w Linearze, projekt **Moonbase Bridge**. Zasady są w [architecture.md](./architecture.md), [decisions.md](./decisions.md) i w ADR-010 w `moonbase-studio-web`.

Stan na 25 grudnia 2026: etapy 1–10 są zamknięte na Windows, a etap 11 (realizator, instalator, zasobnik, skróty globalne, podgląd następnej sceny) jest zrobiony po stronie Bridge. Próby realizatora z ludźmi i kamerami jeszcze nie było. Wydania 0.1.0, 0.1.1, 0.2.0 i 0.3.0 (kontrakt `1.17`) wyszły 21 grudnia. Kod jest na kontrakcie `1.22`, jeszcze niewydanym. Linux ma kamery, ekran, dźwięk, realizatora, zasobnik, skróty i paczkę ([linux-plan.md](./linux-plan.md)); brakuje stron internetowych i prób na prawdziwym pulpicie ([linux-trial.md](./linux-trial.md)). Co zostało: rozdział 11.

Kolejność idzie dwoma szkieletami „od końca do końca”. Najpierw Studio widzi żywy Bridge. Potem Bridge publikuje planszę testową na RTMP. Render, kamery i miks wchodzą dopiero do działającej rury.

## 0. Środowisko

- [x] Rust w WSL: `rustup`, toolchain z `rust-toolchain.toml` (1.98), `just`, `taplo`, `typos`, `cargo-nextest`, `cargo-deny`, `committed`, `prek`. Zostaje `prek install` w klonie.
- [x] Windows: cross-kompilacja z WSL (`cargo-xwin`), `.exe` startuje z WSL jako proces Windows. Recepty `just *-win` i zadania VS Code, opis w README.
- [x] `moonbase-bridge` w `.code-workspace` Studio obok `moonbase-core`.
- [x] Lokalny serwer RTMP do testów: MediaMTX (`just rtmp-up`), odbiór w `ffplay` / VLC — [rtmp-dev.md](./rtmp-dev.md).

### Testy na Windows

WSL nie widzi kamer USB ani Media Foundation. Kamera, ekran i WASAPI wymagają procesu Windows. Wybrana droga A. B zostaje na wypadek potrzeby debuggera. Dwie drogi:

| Droga | Jak | Za | Przeciw |
| --- | --- | --- | --- |
| A. Cross-kompilacja z WSL | `cargo xwin build --target x86_64-pc-windows-msvc`, potem `./target/x86_64-pc-windows-msvc/debug/moonbase-bridge.exe` wprost z WSL. Proces startuje jako proces Windows | jeden klon, jedno IDE, ten sam target co CI | brak debuggera Visual Studio, `cargo-xwin` pobiera SDK MSVC |
| B. Drugi klon na dysku Windows | `C:\dev\moonbase-bridge`, rustup i Build Tools MSVC na Windows, VS Code z Windows | natywny build i debugger | dwa klony, synchronizacja przez git |

Klonu w `/mnt/c` z buildem w WSL nie robimy. `cargo` na `/mnt/c` jest bardzo wolny.

W obu drogach Bridge na Windows słucha na `127.0.0.1`. Przeglądarka na Windows łączy się z nim wprost. Dev serwer Studio w WSL jest widoczny z Windows pod `localhost:3000` (przekierowanie localhost WSL2).

## 1. Kontrakt Studio ↔ Bridge (STU-23)

Wszystko dalej zależy od tego kroku.

- [x] Typy w `bridge-contract`: `serde` + `schemars`. Ramki `{ type, id?, payload }` z korelacją żądania i odpowiedzi.
- [x] Powitanie: wersja kontraktu, wersja Bridge, OS, architektura, możliwości (lista koderów, platforma urządzeń). Różny `major` kończy rozmowę czytelnym błędem w Studio.
- [x] Stany sesji: `connected`, `initializing`, `ready`, `running`, `stopping`, `error`. Stan RTMP osobno: `idle`, `connecting`, `live`, `paused`, `error`.
- [x] Komendy: `session.load` (cały `ProjectFile`), `project.update`, `program.setScene`, `stream.start` / `stop` / `pause` / `resume`, `devices.list`.
- [x] Zdarzenia: stan sesji, stan RTMP, lista urządzeń, liczby wykonania, błąd źródła.
- [x] `just schema` zapisuje JSON Schema do `schema/`. CI pada, gdy plik jest nieaktualny (ADR-002).
- [x] Studio generuje typy TS z `schema/` (`json-schema-to-typescript`, `pnpm bridge:types`). Jedno źródło prawdy, ręcznie nie przepisujemy.

## 2. Transport: `bridge-server`

- [x] Axum na `127.0.0.1:9473`, zmiana flagą `--port` / `MOONBASE_BRIDGE_PORT`.
- [x] `GET /health`: wersja i kontrakt, bez sesji. Studio odpytuje go, żeby wykryć Bridge.
- [x] `GET /ws`: WebSocket na zdarzenia i komendy.
- [x] Bezpieczeństwo: lista dozwolonych `Origin` (produkcyjna domena Studio przez `--origin`, `http://localhost:3000` w dev). Inna strona w przeglądarce nie może sterować transmisją.
- [ ] Chrome: strona `https` łącząca się z loopback przechodzi przez Local Network Access (zgoda użytkownika, preflight). Preflight z `Access-Control-Allow-Private-Network` jest zaimplementowany. Zostaje sprawdzenie na produkcyjnym adresie Studio, nie tylko na dev.
- [x] Wiele kart Studio naraz. Każde gniazdo ma własny handshake i snapshot, zdarzenia idą do wszystkich, zerwanie jednej karty nie rusza programu ani RTMP (ADR-007).
- [x] Zerwanie WebSocketu nie dotyka programu ani RTMP.

## 3. Pierwsze połączenie w Studio (STU-7)

- [x] Port `BridgeClient` w `layers/studio/app/ports/`, adapter WebSocket w `layers/studio/app/infrastructure/bridge/`: wykrycie przez `/health`, powitanie, ponowne łączenie z backoffem (1, 2, 5, 10 s; przy niezgodnym `major` co 30 s bez WebSocketu).
- [x] Stan połączenia w osobnym store (`bridge-connection.store.ts`), nie w `ProjectFile` (ADR-010). Automat jest czystą funkcją w `application/bridge-connection.ts`.
- [x] Wskaźnik „Bridge” w `StudioTopBar.vue` czyta stan z tego store: `ok`, łączenie, `offline` i niezgodna wersja z tekstem „Zaktualizuj Bridge…”. Stream zostaje wyłączony do etapu 6.
- [x] Tryb Standalone i Connected: sekcje `Po Bridge` pokazują pola tylko przy gotowej sesji, a sekcja urządzeń listę z `devices.changed`. Zerwanie chowa pola i zostawia wartości w pliku. W etapie 3 „gotowa sesja” znaczy udany handshake (`isBridgeSessionUsable`), etap 5 zawęża to do `ready` / `running`.
- [x] **Kamień milowy:** Bridge na Windows (`just run-win`), Studio w przeglądarce na hoście, kropka „Bridge” zielona po handshake.

## 4–5. Model projektu i sesja: `bridge-project`, `bridge-session`

Robione razem. Szczegóły, decyzje i kolejność kroków: [stage-4-5-project-session.md](./stage-4-5-project-session.md).

- [x] Dokumenty: `ProjectFile` v4 zamiast v2. Kontrakt 1.1: `session.state.programSceneId`, `capabilities.projectFormatVersions`.
- [x] Fixtury: Studio generuje przykładowe projekty (`pnpm bridge:fixtures`) do `crates/bridge-project/tests/fixtures/`.
- [x] `bridge-project`: model `serde`, tylko odczyt. Nieznane pola i typy przechodzą, błędny znany typ odrzuca cały dokument.
- [x] `bridge-session`: automat sesji i RTMP jako czysty rdzeń, testowany bez urządzeń. Wyjście za portem `Output`, w tym etapie symulowane (`--simulate-output`).
- [x] Studio: `session.load` przy starcie sesji, potem `project.update` po każdej zatwierdzonej zmianie. Undo nie idzie przez transport. Cały dokument z rewizją, łatki dopiero, gdy rozmiar zacznie przeszkadzać. Edycja z dwóch kart nie jest wspierana.
- [x] Studio pokazuje stan, który zgłasza Bridge, a nie skutek kliknięcia: sesja, RTMP, scena programu, przyciski transmisji.
- [ ] **Kamień milowy:** Bridge na Windows z `--simulate-output`, Studio w przeglądarce na hoście: wczytany projekt, „Na program”, Stream → live → pauza → stop, przeładowanie karty w `live`. Sprawdzone przez WebSocket i na binarce, w przeglądarce jeszcze nie.

## 6. RTMP z planszą testową: `bridge-encoder` (STU-19, STU-31)

Szczegóły, decyzje i kolejność kroków: [stage-6-encoder.md](./stage-6-encoder.md).

- [x] `ffmpeg` jako proces potomny (`tokio::process`). Najpierw wejście `lavfi testsrc` + `sine`, bez renderu.
- [x] Ustawienia transmisji z dokumentu: adres, klucz, rozdzielczość, klatki, bitrate. W Studio jako pola dokumentu (FR-02), rozdzielczość i klatki z `outputProfile`.
- [x] Start, stop, pauza, wznowienie z paska Studio. Pauza rozłącza RTMP, proces i projekt zostają.
- [x] Parsowanie `-progress`: FPS, bitrate, prędkość. `sysinfo`: CPU i pamięć. Zdarzenie co sekundę.
- [x] Wyjście `ffmpeg` to stan RTMP `error`. Bridge żyje dalej.
- [x] Panel monitoringu w Studio (STU-18). Brak pomiaru zostaje pustym polem.
- [x] Windows: `ffmpeg.exe` obok binarki (`just fetch-ffmpeg-win`), paczka w etapie 10. Wybór kodera NVENC / QSV / AMF z powrotem na `libx264`.
- [x] **Kamień milowy:** przycisk Stream w Studio, plansza testowa w VLC z lokalnego serwera RTMP. Sprawdzone w przeglądarce na Windows 8 grudnia 2026 (punkty 1–9 w `stage-6-encoder.md`). Wcześniej bez przeglądarki: `just e2e-rtmp` na Linuksie, AMF z `ffmpeg.exe` na Windows do MediaMTX w WSL.

## 7. Program Output: `bridge-render`

Szczegóły, decyzje i kolejność kroków: [stage-7-render.md](./stage-7-render.md).

Zamknięty 8 grudnia 2026: kamień milowy na Windows (RX 9070 XT, D3D12, AMF) sprawdzony, 30 minut 1080p30 bez zgubionych klatek i ze stałą pamięcią.

- [x] `wgpu` (D3D12 / Vulkan), kanwa z `settings.outputProfile`.
- [x] Kolejność to indeks `scene.elements`, 0 na spodzie, a członkowie grupy według `group.elementIds`, jak w Pixi. Widoczność, transform, crop, krycie, tło.
- [x] Rozmieszczenie zgodne z podglądem Pixi w `layers/studio/app/infrastructure/pixi/`. Testy porównawcze na tych samych fixturach.
- [x] Obrazy, tekst (`glyphon`, bez obrysu i cienia), kolor. Bajty assetów Studio wysyła do cache Bridge samo (`storageKey` zostaje).
- [x] Surowe klatki do stdin `ffmpeg` zamiast planszy testowej.
- [x] Monitor programu w Studio: MJPEG po HTTP o niskim klatkażu. Edytor zostaje w Pixi.
- [x] `program.setScene`: zmiana kompozycji bez zrywania RTMP (FR-06).

## 8. Urządzenia: `bridge-platform` (STU-26, STU-65)

Szczegóły, decyzje i kolejność kroków: [stage-8-devices.md](./stage-8-devices.md).

Zamknięty na Windows 14 grudnia 2026: kamień milowy sprawdzony (RX 9070 XT), 2 godziny 1080p30 z ekranem, oknem i kamerą, `speed` 1,0, bez spóźnionych klatek, ze stałą pamięcią i liczbą uchwytów. Linux przesunięty na sam koniec, plan w [linux-plan.md](./linux-plan.md).

- [x] Wideo z pliku przez `ffmpeg` jako dekoder (przeniesione z etapu 7).
- [x] Blur, maska alfa, obrys i cień tekstu w `bridge-render` (przeniesione z etapu 7).
- [x] Pozostałe efekty elementu fali A (kontrakt `1.26`): chroma key, luma key, korekcja koloru, wyostrzanie, pikselizacja, winieta, miękkie krawędzie, odwrócona maska, cień, poświata i obrys, według [element-effects.md](./element-effects.md). Sprawdzone testami pikseli; bez próby na prawdziwej karcie i na antenie.
- [x] Efekty fali B (w tym samym kontrakcie `1.26`): LUT z pliku `.cube`, duotone i rozmycie tła (`backdrop-blur`). Sprawdzone testami pikseli; bez próby na prawdziwej karcie i na antenie, koszt rozmycia tła nie jest zmierzony.
- [x] Podgląd pojedynczego źródła z Bridge (kamera, ekran) jako tekstura w edytorze Pixi.
- [x] Najpierw Windows: lista kamer z Media Foundation, `deviceId` to symbolic link. Klatki do renderu.
- [x] Lista wejść i wyjść audio z Windows (`IMMDeviceEnumerator`, `windows/audio.rs`; pierwotnie planowany `cpal` nie jest używany).
- [x] Ekran: Windows.Graphics.Capture.
- [x] Linux: V4L2 (`/dev/v4l/by-id/...`), portal ScreenCast + PipeWire z tokenem przywrócenia. Bez próby na prawdziwym sprzęcie.
- [x] Studio: wybór `deviceId` kamery, `displayId`, okna i mikrofonu z listy Bridge.
- [x] Utrata źródła to błąd źródła. Reszta programu rysuje się dalej.

## 9. Miks programu: `bridge-audio` (STU-29)

- [x] Kanały z dokumentu: głośność, mute, balans.
- [x] DSP: EQ, kompresor, limiter, bramka. Testy na buforach, bez urządzeń.
- [x] PCM do `ffmpeg` razem z obrazem.
- [x] Utrata mikrofonu nie zatrzymuje obrazu. Wyjęcie i powrót mikrofonu USB w `live` sprawdzone z operatorem 17 grudnia 2026. Reszta punktów ręcznych (słuchawki w `live`, dwa mikrofony, echo, pomiary z tonem) jest w [stage-9-audio.md](./stage-9-audio.md).

## 10. Później w tym samym terminie

Zamknięty 20 grudnia 2026, po terminie 18 grudnia, przez przebiegi dwugodzinne. Kod jest na `dev`, kontrakt 1.14 (z obrazem stron). Pełny domyślny `av-check` na Windows: 526 z 528 sprawdzeń bez stron, oba odstępstwa wyjaśnione w [stage-10-visual-audio.md](./stage-10-visual-audio.md); 21 grudnia ze stronami 565 z 571, odstępstwa o czasie w [stage-10-browser.md](./stage-10-browser.md). Punkty, które nie weszły, są w rozdziale 11.

- [x] Przejścia między scenami na programie ([stage-10-transitions.md](./stage-10-transitions.md)).
- [x] Nagrywanie na maszynie Bridge: katalog, `mkv`, koder sprzętowy, statystyki nagrania, otwieranie folderu, czuwak zawieszonego zapisu ([stage-10-recording.md](./stage-10-recording.md)). Dwugodzinne nagranie 1080p30 z transmisją 19 i 20 grudnia: 52 z 52, plik 7196,8 s bez brakujących klatek, synchronizacja początek do końca 0,6 ms, pamięć +0,5 MB. Nie sprawdzono NVENC i QSV.
- [x] Dźwięk warstw wideo i animacji w miksie Program, sterowanie filmem, zgodność obrazu w edytorze z dźwiękiem i film bez migania przy zmianie dźwięku ([stage-10-visual-audio.md](./stage-10-visual-audio.md)). Dwugodzinny przebieg `video-sound-long` 19 grudnia: 38 z 38, średnia początek do końca −0,5 ms, pamięć +0,3 MB, uchwyty +2.
- [x] Kreator konfiguracji w Studio: pomiar renderera i koderów, propozycja rozdzielczości, klatkażu i kodera, cofanie zmian ([stage-10-benchmark.md](./stage-10-benchmark.md)). Wybór karty renderera i test łącza z Twitchem przeniesione do rozdziału 11.
- [x] Paczka `windows-x64` z CI i `release.yaml` (szkic wydania po tagu), sprawdzona na Windows z rozpakowanego zipa ([stage-10-release.md](./stage-10-release.md)). `release.yaml` na tagach dotąd pada w Preflight (brak `STUDIO_ORIGIN`), więc wydania powstają lokalnie ([releasing.md](./releasing.md)).
- [x] Przycisk „Pobierz Bridge” w Studio (czyta najnowsze wydanie z GitHuba).
- [ ] Paczki `windows-arm64`, `linux-x64`, `linux-arm64`: rozdział 11.
- [x] Źródło `browser` (nakładki StreamElements i Streamlabs), sam obraz: WebView2 w procesie Bridge (ADR-014), kontrakt 1.14, odświeżanie przy powrocie i co `intervalMs`, limity stron, powrót po awarii ([stage-10-browser.md](./stage-10-browser.md)). Dźwięk strony: rozdział 11.
- [x] Automatyczny realizator w Bridge zamiast osobnego Moonbase AI: rozdział 11, punkt 7.

## 11. Po etapie 10

Kolejność proponowana, do uzgodnienia z właścicielem.

1. **Domknięcie z operatorem (krótkie, ręczne).** Słuchawki w `live` (zmiana wyjścia i odłączenie), dwa mikrofony naraz, echo przy dźwięku systemu, pomiary z tonem (`just monitor-win 60`, `600`, `just loopback-win`) za zgodą, klaśnięcie przed prawdziwą kamerą, dwa prawdziwe projekty z filmami. Lista w [stage-9-audio.md](./stage-9-audio.md) i [stage-10-visual-audio.md](./stage-10-visual-audio.md).
2. **`main`.** Zrobione: `dev` wchodzi do `main` jednym commitem na wydanie ([releasing.md](./releasing.md)), Studio wdraża się ze swojego `main`. Zostaje sprawdzenie dostępu do sieci lokalnej z prawdziwej strony HTTPS w różnych przeglądarkach ([stage-10-release.md](./stage-10-release.md)).
3. **Wydania Windows.** Zrobione: wydania na GitHubie (0.1.0 do 0.3.0), adres `https://app.moonbasestudio.pl` w paczce, licencja `MIT OR Apache-2.0`, bez podpisu. Zostaje: sprawdzenie na czystym Windowsie (podwójne kliknięcie, SmartScreen), wydanie kontraktu 1.21, działający `release.yaml` (zmienne `STUDIO_ORIGIN` i `FFMPEG_WIN_URL` albo nowszy przypięty FFmpeg). Podpis kodu płatnym certyfikatem jest poza zakresem (decyzja właściciela z 26 grudnia 2026). Decyzje: [releasing.md](./releasing.md).
3a. **Instalator Windows** ([stage-11-installer.md](./stage-11-installer.md), ADR-015). Zrobione: NSIS budowany na Linuksie, instalacja dla użytkownika bez uprawnień administratora, pliki sprawdzane z zipem, `just installer-win` i `just installer-check-win` (96 z 96 na Windowsie), kroki w `release.yaml` i `ci.yaml`. Zostaje: ręczne strony w obu językach, SmartScreen na pobranym pliku, Windows 10 i ARM64, sprawdzenie tożsamości wydania w CI przy pierwszym tagu, decyzje właściciela (ikona, VirusTotal, podpis). Pierwsza wersja z instalatorem: 0.1.1.
3b. **Ikona w zasobniku i aktualizacja jednym kliknięciem** ([stage-11-tray.md](./stage-11-tray.md), ADR-017). Zrobione: nowy crate `bridge-tray`, menu po polsku i angielsku z „Zatrzymaj transmisję” i „Zatrzymaj nagrywanie”, sprawdzanie wydań na GitHub co dobę, pobranie z sumą kontrolną i instalator uruchamiany z `/LAUNCH` i `/WAITPID`, opcje `--no-tray` i `--no-update-check`. Testy: `just test` 1388 zaliczonych (12 pominiętych), `smoke-win` 17 z 17, `installer-check-win` w trybie `--failure-path` 143 z 143. Zostaje: oko właściciela na ikonę, menu i dymki, prawdziwa aktualizacja między dwiema opublikowanymi wersjami, podpis aktualizacji.
4. **Kreator, część C i D.** Wybór karty renderera w czasie pracy z plikiem ustawień Bridge, potem test łącza z Twitchem (zasady ustalone, kodu nie ma: [stage-10-benchmark.md](./stage-10-benchmark.md), „Zaplanowane, niezbudowane”). Na tym komputerze da się sprawdzić tylko przełączenie na kartę programową.
5. **Dźwięk źródła `browser`.** Na Linuksie zrobiony 26 grudnia 2026: dźwięk strony w miksie Program ze sterowaną głośnością (funkcja `browser_audio`, [ADR-024](./decisions.md)). Na Windows zostaje do sprawdzenia, czy da się go przechwycić. Przed publicznym użyciem decyzja właściciela, czy WebView2 przenieść do osobnego procesu, i czy wyłączyć SmartScreen dla stron. Ręcznie: zablokowany ekran i wygaszony monitor przy stronie na Program.
6. **Linux** według [linux-plan.md](./linux-plan.md): zostały próby z [linux-trial.md](./linux-trial.md) i pierwsze wydanie paczek `linux-x64` i `linux-arm64`. Paczka `windows-arm64` przy okazji CI.
7. **Automatyczny realizator** (etap 11, ADR-016, [stage-11-director.md](./stage-11-director.md)). Zrobione A–J, K6, K8 i K7 (podgląd następnej sceny, kontrakt 1.20; bez pomiaru na Windows): mowa, zasłonięta kamera, pakiet twarzy do pobrania, automat z wyborem operatora i wstrzymaniem (także przyciskiem, `director.pause`), kontrakt 1.15–1.20. W wydaniu 0.2.0 jest część do 1.17. Awaria realizatora nie gasi RTMP. Etap 12 ([stage-12-director-plugins.md](./stage-12-director-plugins.md), ADR-025) zastąpił wbudowany realizator wtyczką, więc próba progów z etapu 11 już nie dotyczy Bridge. Zostaje pomiar podglądu i ręczne listy K6, K7 i K8b.
7a. **Suwaki i miniatury na żywo** (STU-91, kontrakt 1.21). Zrobione po stronie Bridge: `mixer.set` zmienia głośność, balans i wyciszenie w około 20 ms bez rewizji dokumentu, a `GET /sources/{id}.jpg` daje jedną klatkę źródła na klawisz pulpitu. Opis: [contract.md](./contract.md).
8. **Sprzęt, którego tu nie ma.** NVENC i QSV (nagrywanie i transmisja, limit sesji NVENC), opóźnienie słuchawek Bluetooth, laptop z dwiema kartami.

Drobne rzeczy do zrobienia przy okazji: próg wolnego miejsca dla 1080p60, zapis pliku nagrania co kilka sekund (dziś świadomie pominięty), zachowanie przejść z prawdziwymi kamerami, czy kanały sceny mają przenikać z obrazem.

## Bramki

- Kontrakt i schemat są, zanim Studio pisze klienta.
- [x] Kropka Bridge w Studio jest zielona, zanim jest RTMP.
- [x] Plansza testowa jest na RTMP, zanim jest render.
- Render jest zgodny z podglądem Pixi na fixturach, zanim są kamery.
- Kamera i miks są na tym samym Program Output, zanim jest start RTMP z prawdziwym obrazem.
- [x] Studio dostaje rzeczywisty stan RTMP, zanim panel pokazuje FPS i bitrate.

## Otwarte pytania

- [x] STU-23: zestaw komend i stanów jest w [contract.md](./contract.md). Kontrakt był wtedy w wersji 1.0, dziś jest 1.21.
- [x] Port `9473` na `127.0.0.1`, flaga `--port` / `MOONBASE_BRIDGE_PORT`. Produkcyjna domena Studio (`https://app.moonbasestudio.pl`) jest wkompilowana w wydane paczki; `--origin` albo `MOONBASE_BRIDGE_ORIGIN` ją zastępuje. W buildzie deweloperskim domyślnie `http://localhost:3000` i `http://127.0.0.1:3000`.
- [x] Wielu klientów naraz (ADR-007).
- [x] Format klatki programu w Studio: MJPEG po HTTP (stage-7-render.md, D13).
- Sprawdzenie Local Network Access na produkcyjnym HTTPS Studio.
