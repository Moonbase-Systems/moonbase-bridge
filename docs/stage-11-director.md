# Etap 11: automatyczny realizator

> **Zastąpione przez etap 12** ([stage-12-director-plugins.md](./stage-12-director-plugins.md), ADR-025) w częściach o analizach, regułach, decyzji i pakiecie twarzy: Bridge nie ma już własnego realizatora. Skróty globalne, podgląd sceny i pakiet `browser` z tego dokumentu obowiązują dalej.

Decyzja: [ADR-016](./decisions.md). Stan na 25 grudnia 2026: części A–J, K6, K7 i K8b są w kodzie na `dev`, a wydanie 0.3.0 ma je do kontraktu 1.17 (część J). **Próby z ludźmi, kamerami i mikrofonami nie było.** Progi i czasy w tym dokumencie to punkt startu, nie wynik pomiaru. Jak ją zrobić: [stage-11-director-trial.md](./stage-11-director-trial.md).

## Dokument (format 5)
Bridge czyta `project.studio`, `scene.settings.director.enabled` i `project.settings.director`. Szczegóły pól: `crates/bridge-project/src/studio.rs`. Brak pól to dokument bez studia: realizator nie ma czego wybierać.

## Kogo pokazuje scena
Suma `target.personIds` kamer studia, których `sourceId` rysuje widoczny element sceny, w kolejności `studio.people`. Wspólna fixtura: `crates/bridge-project/tests/fixtures/studio/studio-room.json`.

## Kontrakt 1.15
Przy scaleniu z `dev` (21 grudnia 2026) numery przesunięto o jeden: 1.14 na `dev` to źródło `browser`.

Flaga `director` (tylko z `audio_mix`), polecenie `director.setMode { mode: auto | manual }` i zdarzenie `director.state { mode, failed, decision, signals, scores }` (od 1.17 także `paused`). Pełny opis: `docs/contract.md` (po `media_control`). Typy: `crates/bridge-contract/src/director.rs`, przykłady: `tests/examples/director-*.json`.

## Kontrakt 1.16
Cecha `director_modules`, polecenie `director.modules.install { id }` i zdarzenie `director.modules.state { modules }` (część H). Opis: `docs/contract.md`, a pobierany pakiet: sekcja „Pakiet twarzy (część H)” niżej.

## Kontrakt 1.17 (część J)
`program.setScene { sceneId, keepAuto? }` i `director.state.paused`. Z `keepAuto: true` wybór sceny w trybie `auto` zostawia automat, a scena spoza realizatora go wstrzymuje. Wznowienie: `director.setMode { auto }`. Opis: `docs/contract.md`, a zachowanie: sekcja „Wybór operatora w trybie Automat (część J)” niżej.

## Kontrakt 1.18 (część K6)
`director.pause {}`: w trybie `auto` automat przestaje przełączać i zostawia Program (`paused: true`, powód `operator`, `at` bez zmian); w `manual` odpowiedź to `invalid_state`. Wznawia `director.setMode { auto }`, a po tym wstrzymaniu blokada ujęcia (`minShotMs`) liczy się dalej od ostatniej zmiany Programu. Opis: `docs/contract.md`, a zachowanie w tabeli części J niżej.

## Kontrakt 1.19 (część K8b)
Cecha `global_hotkeys`, polecenie `hotkeys.set { enabled, bindings }` i zdarzenie `hotkeys.state`. Opis: `docs/contract.md`, a zachowanie: sekcja „Skróty globalne (część K8b)” na końcu.

## Kontrakt 1.20 (część K7)
Cecha `scene_preview`, polecenie `preview.setScene { sceneId }` i `GET /preview.mjpeg`. Opis: `docs/contract.md`, a zachowanie: sekcja „Podgląd następnej sceny (część K7)” na końcu.

## Realizator na dźwięku (część E)
Crate `crates/bridge-director`. Przepływ:

```
wątek miksera -> zadanie levels (15/s) -> publish_lossy(audio.levels) -> Studio
                                       -> Handle::push_levels (kolejka 8, try_send)
                                               |
                  wątek "director" (recv_timeout 100 ms, catch_unwind)
                    czyta watch<ProgramView> (dokument + scena Programu) i stan sesji
                    Director::evaluate -> Option<SceneId>
                    pod blokadą Shared: SessionApp::set_program_scene -> session.state, renderer, mikser
                    publish/publish_lossy(director.state)

zadanie gniazda -> App::handle
   director.setMode -> Handle::set_mode
   director.pause -> Handle::pause
   program.setScene -> Handle::operator_scene(scene, keepAuto, || session.set_program_scene) -> manual albo wybór w auto / wstrzymanie
App::snapshot -> Handle::repeat (po monitor.state)
```

Kolejność blokad: bramka snapshot/polecenie serwera, potem `director.Shared`, potem `session.core`, potem `publisher.hub`. Wątek realizatora nie bierze bramki serwera.

Wyścig z operatorem: wątek przełącza scenę pod blokadą `Shared` i po ponownym sprawdzeniu, że `mode == Auto && !failed && !paused && pick.is_none()`. Przyjęte `program.setScene` ustawia `manual` (albo, z `keepAuto`, wybór lub wstrzymanie) pod tą samą blokadą, więc spóźnione przełączenie automatu nie nadpisze wyboru operatora. Co tick wątek kopiuje `director.paused()` do `Shared.paused` (pomija, gdy czeka wybór, wstrzymanie albo wznowienie), więc inny projekt zdejmuje wstrzymanie także tam. `setMode auto` zawsze prosi o wznowienie, a realizator pomija prośbę, gdy nie jest wstrzymany. Wątek bierze `Shared` (wybór, wstrzymanie, wznowienie) przed odczytem widoku Programu: sesja wysyła nowy Program wewnątrz `apply`, pod tą blokadą, więc wybór widać dopiero, gdy jego scena jest już w `watch`. `Handle::evaluates` czyta `watch` przed zablokowaniem `Shared` (kolejność blokad `Shared`, `core`, `watch`). Awaria (panika) wyłącza tylko automat: `failed: true`, tryb `manual`, `decision: null`; transmisja, RTMP i nagranie idą dalej.

### Reguły
Sygnały (`speaker`): na osobę z mikrofonem `speaking` (1/0 po podtrzymaniu `speakerHoldMs`) i `audio_level` (`(rmsDb + 60) / 60`), ważne 500 ms. Kanał mówi, gdy `rmsDb >= speechThresholdDb` i `rmsDb >= najgłośniejszy mikrofon - 12 dB` (przesłuch).

Wartości reguł są w 0..1, ocena `score = sum(w * v) / sum(w)` po regułach z wagą > 0, a wkłady sumują się do oceny:
- `speaker`: mówiący `S` puste lub scena bez osób: 0.5; `S` nie ma na scenie: 0.0; inaczej `0.5 + 0.5 * |S ∩ osoby sceny| / |S|`.
- `shot` (średnia z kamer sceny): jeden mówiący: zbliżenie, które go pokazuje, 1.0; zbliżenie kogoś innego 0.0; średnie 0.5; ogólne 0.0. Zero lub kilku mówiących: ogólne 1.0, średnie 0.5, zbliżenie 0.0. Nieznane ujęcie 0.5. Zbliżenie milczącej osoby nie dostaje punktów, żeby wynik nie zależał od wag (fixtura Studia ma wagę mówcy 1).
- `priority`: średnia `(priorytet - 1) / 4` kamer sceny.

Decyzja: najlepsza scena (przy remisie wcześniejsza w dokumencie) wygrywa, gdy minęło `minShotMs` od ostatniej zmiany Programu i prowadzi o co najmniej `switchMargin`. Pierwsza decyzja po starcie albo po wczytaniu innego projektu nie czeka `minShotMs`. Scena Programu, której realizator nie ocenia (np. „Przerwa”), jest opuszczana od razu. Odmowa sesji: kolejna próba najwcześniej po 1 s. Poza `ready` i `running` realizator nie przełącza. Gdy wszystkie reguły są wyłączone albo mają wagę 0, realizator nie przełącza. Edycja tego samego projektu (`project.update`) nie zeruje czasu ani mówców; pełny reset tylko przy zmianie `project.id`.

Domyślne: `minShotMs` 3000, `switchMargin` 0.15, `speakerHoldMs` 1000, `speechThresholdDb` -40, wagi `speaker` 5, `shot` 3, `priority` 1 (wagi 0..5). Scena bez `settings.director` jest niedostępna dla realizatora. Powód decyzji opisuje sytuację, nie scenę: na scenie, której realizator nie ocenia, w ciszy powód to `silence_wide`, dopóki automat jej nie opuści.

Decyzje przyjęte w tej części:
1. Odczyt poziomu jest po suwaku i po wyciszeniu (miernik kanału): wyciszony mikrofon nie jest mówcą, a `speechThresholdDb` odnosi się do poziomu po suwaku.
2. Tryb zaczyna się jako `manual`, trwa do restartu Bridge i nie jest w dokumencie.

Scenariusz z dwoma mikrofonami (test `two_microphones_drive_the_program`): Anna mówi, Program idzie na zbliżenie Anny (ocena około 0.97, ogólna około 0.61, zbliżenie Marka około 0.08); Marek zaczyna mówić po 6 s i dostaje Program; cisza po podtrzymaniu daje ogólną z powodem `silence_wide`; ręczne `setScene` przełącza na `manual`.

## Wybór operatora w trybie Automat (część J)
„Scena realizatora” to scena w `Stage::from_project(...).scenes` (włączona, ze studiem i z widoczną kamerą studia). Tablica bez `director` albo scena z ukrytą kamerą jest spoza realizatora.

| Stan | Zdarzenie | Wynik |
|---|---|---|
| `manual` | `setScene` | Program, `manual`, `paused=false`, powód `operator` |
| `auto` | `setScene` + `keepAuto`, scena realizatora | Program, `auto`, nowe ujęcie (`operator`, `minShotMs` od teraz) |
| `auto` | `setScene` + `keepAuto`, scena spoza realizatora | Program, `auto`, `paused=true`, powód `operator`; sygnały i oceny dalej liczone |
| `auto` | `setScene` bez `keepAuto` | `manual` (stare Studio) |
| `auto`+`paused` | `setScene` + `keepAuto`, scena realizatora | `paused=false`, nowe ujęcie |
| `auto`+`paused` (scena spoza realizatora) | `setMode auto` | `paused=false`, ocena od razu (bez `minShotMs`; próg `switchMargin` obowiązuje, gdy na Programie jest scena realizatora) |
| `auto`+`paused` | `setMode manual` | `manual`, `paused=false` |
| `auto`+`paused` | edycja albo ponowne wczytanie tego samego projektu | wstrzymanie trwa |
| `auto`+`paused` | inny projekt | `paused=false` |
| `auto` | `director.pause` | `paused=true`, Program i `at` bez zmian, powód `operator`; sygnały i oceny dalej liczone |
| `auto`+`paused` | `director.pause` | `ack`, nic się nie zmienia (rodzaj wstrzymania też) |
| `manual` | `director.pause` | `invalid_state` |
| wstrzymany przez `director.pause` | `setMode auto` | `paused=false`, ta sama scena i `at`, zwykły powód; próg `switchMargin` i `minShotMs` od ostatniej zmiany Programu |
| wstrzymany przez `director.pause` | `setScene` + `keepAuto` | jak wyżej dla wyboru sceny; dalej wznowienie bez blokady, gdy scena spoza realizatora |
| dowolny | panika realizatora | `failed`, `manual`, `paused=false` |

Logi: `the operator picked a scene in auto` (pola `scene`, `paused`), `the operator paused the director`, `the director resumes`, `the director decided`. Powód `operator` zostaje do pierwszego przełączenia automatu albo do wznowienia.

## Zasłonięcie obiektywu (część G)
Analiza `occlusion` sprawdza, czy obiektyw kamery studia nie jest zasłonięty. Tylko w trybie `auto`.

```
SourceManager -> wątek director-frames (4/s, luma 64 px) -> Handle::push_frame (try_send)
  -> wątek director -> OcclusionAnalyzer -> sygnał occluded -> OcclusionRule (kara)
```

- Wątek `director-frames` (`crates/moonbase-bridge/src/director_frames.rs`) trzyma subskrypcję każdej kamery scen, które realizator ocenia (najwyżej 6, w kolejności `studio.cameras`), tylko gdy tryb to `auto`, realizator nie padł i analiza `occlusion` jest włączona (inaczej lista kamer jest pusta i kamery się zamykają). Czyta najnowszą klatkę z pamięci (`LiveSource.frames`) i liczy szary obraz 64 px (`VideoFrame::luma_grid`). Nie dotyka renderera ani wątku kamery i nie zajmuje miejsc z `--max-previews`. Kolejność w pętli: `watches_cameras()`, potem `program.borrow().clone()`, potem `step` (inaczej blokada realizatora i zapis do `watch` mogłyby czekać na siebie).
- Na obrazie: `mean`, `deviation` (odchylenie standardowe), `edges` (średnia różnica sąsiadów). Zasłonięta, gdy `mean < 20` albo (`edges < 2` i `deviation < 16`). Podtrzymanie: 1 s zasłoniętych klatek włącza, 2 s czystych wyłącza, przerwa w klatkach dłuższa niż 1 s zeruje odliczanie. Te liczby to szacunek, nie pomiar (na WSL nie ma kamer). Log `debug` `occlusion frame` co 2 s na kamerę podaje wartości do strojenia w części I.
- Sygnał: `occluded` (1 albo 0), `ttlMs` 1500, `source` `occlusion`.
- Kara: `ocena = ocena_bazowa * (1 - waga/5 * (1 - v))`, `v` = 0 gdy scena pokazuje zasłoniętą kamerę, inaczej 1. Przy ocenach z testu E (Anna mówi): zbliżenie Anny 0.972, ogólne 0.611. Waga 5 daje zbliżeniu 0, więc wygrywa ogólne; waga 3 daje 0.389 (przełącza); waga 1 daje 0.778 (zostaje). Kara jest na liście wkładów tylko gdy obniża ocenę, z wartością ujemną. Sceny bez zasłoniętej kamery mają oceny jak w części E.
- Powód decyzji `camera_occluded` z `cameraId`: gdy opuszczana scena ma zasłoniętą kamerę, a docelowa nie ma żadnej.
- Decyzje: tylko `auto` (w `manual` kamery spoza Programu nie są otwierane, sygnały wygasają); nazwa reguły `occlusion` (nie `camera_health`); kara mnożąca, domyślnie włączona z wagą 5; kamera bez klatek nie karze (osobny sygnał później).
- Znane ograniczenie: gdy w `auto` zmieni się tryb kamery (rozdzielczość, fps) w dokumencie, a kamerę trzyma też renderer, oba zostają na starej sesji do wyjścia z `auto` (`SourceManager::camera_key` dołącza do otwartej sesji). Tak samo działa dziś otwarty podgląd źródła. Naprawa poza częścią G.

## Pakiet twarzy (część H)
Bridge pobiera na polecenie Studia (`director.modules.install { id: "face" }`, kontrakt 1.16, cecha `director_modules`) pakiet z biblioteką ONNX Runtime 1.31.0 (Microsoft, MIT) i modelem UltraFace RFB-320 (MIT). Cecha działa też bez realizatora (Linux); sama analiza twarzy działa tylko tam, gdzie jest realizator (Windows). Platformy pakietu: Windows x64 i Linux x64. Gdzie indziej Bridge nie ogłasza `director_modules`.

| Plik | Adres | SHA-256 | Rozmiar | Licencja |
|---|---|---|---|---|
| archiwum Windows | `github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-win-x64-1.31.0.zip` | `3958d8a4...82195` | 82 887 349 B | MIT |
| archiwum Linux | `.../onnxruntime-linux-x64-1.31.0.tgz` | `cc5c72ba...03a57` | 11 408 003 B | MIT |
| model | `raw.githubusercontent.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB/dffdddda.../models/onnx/version-RFB-320.onnx` | `34cd7e60...f88017` | 1 270 727 B | MIT |
| licencja modelu | ten sam commit, `LICENSE` | `21f0df2b...b44c` | 1 063 B | MIT |

Pełne sumy i sumy wyciąganych plików (`onnxruntime.dll` 17 253 176 B, `libonnxruntime.so.1.31.0` 29 345 384 B, dwa pliki licencji) są w `crates/bridge-modules/src/catalog.rs`. Sumy archiwów zgadzają się z polem `digest` API wydań GitHuba. Sumy modelu i jego licencji policzył wykonawca części H z pobranych plików (21 grudnia 2026); model i licencja leżą pod stałym commitem, a ich skróty bloków git (`a5e23096986e29ffbd2e113288050b1a91d76551`, `794483de9578a726c7f0df601373aa20236d0459`) zgadzają się z API zawartości GitHuba. Z archiwum Windows Bridge bierze tylko `onnxruntime.dll` oraz licencję i uwagi stron trzecich (nie `onnxruntime_providers_shared.dll`), z Linuksa te same pliki: `libonnxruntime.so.1.31.0` (`.so` i `.so.1` to dowiązania), licencję i uwagi stron trzecich.

- Bezpieczeństwo: tylko HTTPS (także przekierowania), tylko adresy z katalogu w kodzie, pierwszy host `github.com` albo `raw.githubusercontent.com`. Każdy plik ma przypięty rozmiar i SHA-256; dłuższa treść jest odrzucana od razu. Limity: łączenie 15 s, odpowiedź 30 s, całość 20 min, 5 przekierowań. Certyfikaty z magazynu systemu (`rustls-platform-verifier`), TLS `rustls` z `ring`.
- Miejsce: `%LOCALAPPDATA%\Moonbase\Bridge\modules\face\1.0.0\` (Linux `~/.local/share/moonbase/bridge/modules/face/1.0.0/`), opcja `--modules-dir` / `MOONBASE_BRIDGE_MODULES_DIR`.
- Zapis atomowy: pobieranie do `modules/tmp/face-<czas>/`, po sprawdzeniu wszystkich sum `manifest.json`, potem jeden `rename` na miejsce. `tmp/` jest czyszczony przy starcie, inne wersje usuwane, a bieżąca sprawdzana ponownie po rozmiarze i SHA-256 każdego pliku (dokładnie ten zbiór plików; nadmiarowy albo zmieniony plik usuwa pakiet).
- Stan: `director.modules.state` (`missing`, `downloading` z `progress`, `ready`, `failed` z kodem). Postęp najwyżej 2 razy na sekundę. Bez wznawiania: błąd sieci to pobieranie od zera.
- Brak polecenia `remove`: na Windows nie da się usunąć załadowanej biblioteki. Ręcznie: zatrzymaj Bridge i usuń `%LOCALAPPDATA%\Moonbase\Bridge\modules\face`.
- Windows: biblioteka ONNX Runtime wymaga Microsoft Visual C++ Redistributable 2019 lub nowszego. Bridge sam go nie doinstalowuje; Studio ma pokazać podpowiedź przy błędzie wczytania (`load_failed`).
- Budowanie: `ring` (TLS pobierania) kompiluje C, więc `just build-win` w WSL potrzebuje `clang` (opis w README; sprawdzone z clang 18.1.3 z pakietów Ubuntu: build przechodzi, osobny `clang-cl` nie jest potrzebny). Wyłącznie na x86_64: `ureq`, `rustls` i `ring` nie wchodzą na arm64. `deny.toml` sprawdza te same cztery cele co `about.toml`.
- Sprawdzone w WSL: prawdziwe pobranie obu pakietów (84 MB Windows, 12,7 MB Linux; 1,6 s w sieci domowej) i zgodność wszystkich przypiętych sum: `cargo nextest run -p bridge-modules --run-ignored only`. Nie sprawdzone: pobieranie przez Bridge na Windows, certyfikaty Windows, proxy.

## Analiza twarzy (część H2)
Przepływ: `director-frames` (2 na sekundę na kamerę, RGBA 320 px) -> `director-faces` (ONNX Runtime, UltraFace RFB-320, jeden wątek CPU) -> `Handle::push_faces` -> `FaceAnalyzer` -> sygnał `face_visible` -> `FaceRule`.

- Które kamery: z ocenianych scen (najwyżej 6) tylko ujęcia `close` i `medium` z co najmniej jedną osobą w `target.personIds`. Ujęcie ogólne pomijamy: twarze są tam małe, a fałszywe „brak twarzy” zabierałyby automatowi bezpieczną scenę.
- Model: wejście `[1, 3, 240, 320]` (obraz 320×180 rozciągnięty do 4:3, RGB, `(v - 127) / 128`), wyjścia `scores [1, 4420, 2]` i `boxes [1, 4420, 4]` (narożniki 0..1). Próg 0,7, NMS 0,3, najwyżej 200 kandydatów.
- Podtrzymanie na kamerę: start „twarz widoczna”; brak twarzy po 2 s samych pustych odczytów, powrót po 0,5 s odczytów z twarzą; przerwa w odczytach dłuższa niż 1,5 s zeruje odliczanie. `confidence` sygnału to najlepszy wynik twarzy, gdy `value` 1, a `1 - wynik`, gdy 0. Liczbę twarzy pokazuje tylko log `debug` (`face reading`).
- Reguła `face` jest karą mnożącą jak `occlusion`, domyślnie włączona, waga 3: `v = 0`, gdy któraś kamera sceny (zbliżenie lub plan średni z osobą) ma żywy `face_visible < 0,5`, inaczej 1 (także bez pakietu). Na scenie testowej z E/G (Anna mówi) zbliżenie Anny ma 0,972, ujęcie ogólne 0,611; bez twarzy przy wadze 3 zbliżenie ma 0,389 i automat przełącza, przy wadze 2 ma 0,583 i zostaje, przy 5 ma 0.
- Powód decyzji `face_missing` z `cameraId`; pierwszeństwo ma `camera_occluded` (zasłonięta kamera też „nie widzi twarzy”).
- Awaria: każde wywołanie `ort` jest w `catch_unwind`. Trzy błędy `run` z rzędu albo panika wyłączają analizę (stan pakietu `failed`, `model_failed`, `wanted = false`, sygnały wygasają po 1,5 s); realizator działa dalej na dźwięku i zasłonięciu. Po błędzie ładowania (`load_failed`) albo trzech błędach „Pobierz ponownie” ładuje pakiet na nowo. Po panice wątek odpowiada `model_failed` na każdy pakiet i trzeba uruchomić Bridge ponownie. `catch_unwind` nie łapie przerwania procesu przez bibliotekę natywną (błąd segmentacji), przepełnienia stosu ani `abort`.
- Ładowanie: `ort::util::probe` sprawdza, że biblioteka to ONNX Runtime 1.31, potem `init_from` i `commit_from_file`. `ort` trzyma załadowaną bibliotekę do końca procesu. Gdy pakiet znika (zaczyna się pobieranie), wątek zwalnia sesję i środowisko, ale nie bibliotekę. Na Windows plik `onnxruntime.dll` zostaje wtedy zablokowany, więc ponowne pobranie po udanym załadowaniu może skończyć się błędem `disk`, a wtedy trzeba uruchomić Bridge ponownie.
- Analiza działa tylko przy realizatorze i tylko z kamerami, które Bridge ma (bez nich model się nie ładuje). Czas jednego `detect` na Linuksie x64 (przykład `cargo run -p bridge-faces --example detect -- <folder pakietu> <obraz>`, 320×180, jeden wątek, profil `dev`): około 9 ms.
- Sprawdzone w WSL: prawdziwy model z pobranego pakietu Linux na zdjęciu z domeny publicznej (Wikimedia Commons, `File:Neil_Armstrong_pose.jpg`, NASA): `cargo nextest run -p bridge-faces --run-ignored only` z `MOONBASE_FACE_DIR` i `MOONBASE_FACE_IMAGE`. Nie sprawdzone: nic na Windows, nic z prawdziwą kamerą.

## Reguły i progi
Wartości liczbowe (sekcja „Realizator na dźwięku”) to punkt startu; strojenie opisuje [stage-11-director-trial.md](./stage-11-director-trial.md).

## Dlaczego tak, co odrzucono
- **Kara mnoży ocenę, nie wchodzi do średniej.** Zasłonięcie liczone jak zwykła reguła z wagą nie wystarczało: w scenie testowej przy najwyższej wadze 5 przewaga ujęcia ogólnego wynosiła 0,125, poniżej progu 0,15. Twarde wykluczenie sceny też odpadło.
- **Bez modelu mowy (VAD).** Mowa to poziom ponad progiem, więc kaszel, stuk i hałas też się liczą. Pomaga bramka szumów w kanale.
- **Bez najdłuższego czasu ujęcia.** Przy długiej wypowiedzi automat zostaje na jednym ujęciu. Nie analizuje też wzroku, gestów ani jakości obrazu.
- **UltraFace zamiast YuNet.** Plik YuNet leży w Git LFS, a model ma 12 wyjść do rozkodowania. UltraFace ma dwa i stały adres pod commitem.
- **ONNX Runtime działa w procesie Bridge.** Gdyby biblioteka kończyła cały program (tego `catch_unwind` nie złapie), następny krok to osobny proces.
- **Licznik „Do zmiany” w Studio** może się rozjechać z Bridge po wznowieniu ze sceny spoza realizatora, bo Bridge ocenia wtedy od razu. Naprawa wymagałaby pola z czasem następnej zmiany w `director.state`. Nie ma go.

## Próba ręczna (Windows)
Nie wykonana przy pisaniu części E. Bridge kompiluje się na Windows (`just build-win`), ale nie był tam uruchomiony. W logu: `the director switches Program` przy przełączeniu automatu, a przy kliku operatora sam wpis `program scene`. Do liczenia przełączeń według powodu służy linia `the director decided` (pola `scene`, `reason`, `person`, `camera`), zapisywana po każdym udanym przełączeniu automatu; zmianę trybu zapisuje linia `director mode` (pole `mode`), a odmowę sesji `the director could not switch Program`. Do zrobienia: `just run-win`, dokument v5 z dwiema scenami kamer i dwoma mikrofonami, `director.setMode {auto}`, mówienie do jednego mikrofonu (Program na zbliżenie, `director.state` około 5 razy na sekundę), kliknięcie sceny w Studiu (tryb `manual`).

Próba G (Windows, trzy kamery USB, dwa mikrofony, tryb Automat): karta „Sygnały” pokazuje trzy kamery „Obraz OK” w ciągu ok. 1 s (diody kamer spoza Programu się zapalają, to zamierzone); zasłonięcie dłonią na 5 s: po ok. 1 s „Zasłonięta”, Program schodzi z powodem „zasłonięty obiektyw”, scena ma ocenę bliską 0; po odsłonięciu ok. 2 s do „Obraz OK”. Fałszywe alarmy: szybki ruch dłoni, światło włączone i wyłączone na chwilę. Kapturek, palec przy soczewce, kartka, gładka ściana: zanotować. Tryb ręczny: wiersze kamer znikają po ok. 1,5 s, diody gasną po ok. 10 s. Zmiana trybu kamery w `auto`, potem zejście z `auto` (patrz ograniczenie wyżej). 5 minut w `auto` i 5 w ręcznym: CPU `moonbase-bridge.exe`, `renderFps`, `renderLateFrames`, linie `director frames` (`max_ms`) i `occlusion frame` (`mean`, `deviation`, `edges`) dla ujęcia zwykłego i zasłoniętego każdej kamery.

Próba H (Windows, kamery USB, tryb Automat, pakiet pobrany): w Opcjach › Realizator pakiet „Wykrywanie twarzy” po pobraniu pokazuje „Zainstalowany”, a wiersz „Twarz w kadrze” jest aktywny. Karta „Sygnały”: kamery zbliżenia „Twarz widoczna”. Odwrócenie się plecami albo zasłonięcie twarzy na 3 s: po ok. 2 s „Brak twarzy”, Program schodzi z powodem „brak twarzy”, ocena sceny spada o 60% (waga 3); po powrocie ok. 0,5 s do „Twarz widoczna”. Fałszywe alarmy: okulary, maska, profil, słabe światło, twarz na plakacie. Zasłonięty obiektyw ma dać powód „zasłonięty obiektyw”, a nie „brak twarzy”; ujęcie ogólne nie ma napisu twarzy; Anna wychodzi z kadru, a mikrofon dalej łapie głos (scena Anny traci ocenę). W logu przy starcie: nazwy wejść i wyjść modelu (`the face model is loaded`). 30 minut w `auto` z transmisją bez błędów. Brak Visual C++ Redistributable: stan `failed` z `load_failed` i podpowiedzią. 5 minut w `auto`: CPU `moonbase-bridge.exe`, `renderFps`, `renderLateFrames`, linie `director faces` (`pictures`, `max_ms`; powyżej 50 ms architekt przełączy źródło obrazu na luminancję) i `face reading` (`faces`, `best_score`).

Próba J (Windows, tryb Automat, Anna mówi, Program na zbliżeniu Anny): (1) scena Marka na Program: Program idzie na Marka, plakietka dalej „Automat”, po `minShotMs` automat wraca na Annę. (2) Scena spoza realizatora (tablica): „Automat wstrzymany”, „Wróć do automatu”, oceny się zmieniają, Program stoi przez 30 s mówienia. (3) „Wróć do automatu”: Program od razu na najlepszą scenę. (4) Wstrzymanie, potem „Ręczne przejęcie”, potem „Automat”. (5) Wstrzymanie, potem inny projekt: wstrzymanie znika; edycja tego samego: zostaje. (6) Studio 1.17 z Bridge 1.16: wybór sceny przełącza na ręczne, jak dotąd. W logu: `the operator picked a scene in auto`, `the director resumes`, `the director decided`.

## Pomiary
Do uzupełnienia po próbie. Scenariusze i tabele: [stage-11-director-trial.md](./stage-11-director-trial.md) (obciążenie przy trzech kamerach: S11).

## Próba K6 (Windows)
Nie wykonana. Bridge z gałęzi `feature/stage11-k6` i Studio z tej samej gałęzi, dwa mikrofony, tryb Automat:

1. Anna mówi, Program na zbliżeniu Anny. „Wstrzymaj automat”: stan „Automat wstrzymany”, zielone „Wróć do automatu”, Program zostaje na Annie.
2. Marek mówi przez 10 s: Program się nie zmienia, rakiety dalej się ruszają, w „Powód” zdanie „Automat wstrzymany. Ujęcie zostaje…”.
3. „Wróć do automatu”: przy dalej mówiącym Marku Program przechodzi na Marka od razu (blokada dawno minęła).
4. Zaraz po zmianie sceny przez automat: „Wstrzymaj automat” i po sekundzie „Wróć do automatu”. Licznik „Do zmiany” pokazuje resztę tej samej blokady i zmiana następuje, gdy dojdzie do zera (±0,3 s).
5. „Ręczne przejęcie”: przycisk „Wstrzymaj automat” znika. Powrót na „Automat”: wraca.
6. Wstrzymanie, potem klik w satelitę („Przerwa”), potem „Wróć do automatu”: automat wybiera scenę od razu (zachowanie 1.17).
7. Studio z `feature/stage11-k6` i wydany Bridge 0.3.0 (kontrakt 1.17): przycisk nieaktywny ze zdaniem „Ten Bridge nie wstrzymuje automatu…”.
8. W logu Bridge: `the operator paused the director`, potem `the director resumes`.

## Skróty globalne (część K8b)
Klawisze, które działają z dowolnego programu, także przy zamkniętym Studiu. Tylko Windows, domyślnie wyłączone. Decyzja: [ADR-018](./decisions.md).

- **Plik:** `%LOCALAPPDATA%\Moonbase\Bridge\hotkeys.json` (gdzie indziej `~/.local/share/moonbase/bridge/hotkeys.json`), inny przez `--hotkeys-file`. Zapis: plik `.part` i zmiana nazwy. Brak pliku albo plik nie do użycia (zły JSON, lista łamiąca reguły): lista domyślna, wyłączona; drugi przypadek zostawia `warn` w logu.
- **Lista domyślna:** `Ctrl+Alt+1…9` dla scen realizatora (`scene.1…9`), `Ctrl+Alt+Shift+1…9` dla pozostałych (`orbit.1…9`).
- **Reguły:** najwyżej jeden wpis na akcję; te same klawisze tylko raz; `ctrl`, `alt` albo `win` są wymagane (sam `shift` i goły klawisz zabrałyby znaki całemu komputerowi), wyjątek to `F13…F24`.
- **AltGr:** na polskiej klawiaturze prawy Alt to `Ctrl+Alt`, więc prawy Alt z cyfrą wyzwala domyślny skrót sceny. Skrót można zmienić.
- **Wyłączenie:** `--no-hotkeys` (testy i diagnostyka) nie startuje wątku i nie ogłasza cechy. Drugi Bridge na innym porcie czyta ten sam plik: klawisze zajęte przez pierwszy dostaje z `registered: false`.
- **Naciśnięcie:** Bridge liczy numer w załadowanym dokumencie (`bridge_director::SceneKeys`: sceny realizatora, potem pozostałe, obie listy w kolejności dokumentu) i robi to, co `program.setScene` z `keepAuto: true` (tabela części J). Bez projektu albo bez takiej sceny nic się nie dzieje. Przytrzymanie przełącza raz (`MOD_NOREPEAT`). Dokument w Bridge wygrywa z niezapisanymi w nim zmianami w Studiu.
- **Wątki:** `hotkeys` (`bridge-platform`) rejestruje klawisze i odbiera `WM_HOTKEY`; wysyła tylko indeks klawisza. `hotkey-press` (`moonbase-bridge`) czeka na sesję i realizator. Przy wyjściu Bridge wyrejestrowuje klawisze, zanim uruchomi się następny.
- **Log:** `global hotkeys registered` (pola `hotkeys`, `refused`), `a global hotkey switches Program` (pole `scene`), `a global hotkey could not switch Program`.

## Próba K8b (Windows)
Nie wykonana. Bridge i Studio z gałęzi `feature/stage11-k8`; projekt ze studiem:

1. Opcje → Skróty → „Skróty globalne”: wyłączone, 18 wierszy z domyślnymi klawiszami.
2. Włączenie: żaden wiersz nie jest „Zajęty przez inny program” (jeśli jest, zanotować program).
3. Automat, inne okno (Notatnik): `Ctrl+Alt+2` daje drugą scenę realizatora, stan „Automat”.
4. `Ctrl+Alt+Shift+1`: pierwsza scena spoza realizatora, „Automat wstrzymany”.
5. W Notatniku `1 2 3` i `! @ #` wpisują się normalnie.
6. Prawy Alt+2: zanotować, czy przełącza (spodziewane: tak).
7. Skrót sceny 1 zmieniony na `Ctrl+Alt+F1`: nowy działa bez restartu, stary nie.
8. Skrót trzymany przez inny program: wiersz pokazuje „Zajęty przez inny program”.
9. Zamknięta karta Studia: `Ctrl+Alt+2` nadal przełącza (`just logs-win`).
10. Restart Bridge: po załadowaniu projektu skróty działają od razu; plik `hotkeys.json` istnieje.
11. Wyłączenie: `Ctrl+Alt+2` nic nie robi, a kombinacja wraca do innych programów.
12. Test rejestracji: `just test-win` nie uruchamia go; `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER=env cargo xwin test --target x86_64-pc-windows-msvc -p bridge-platform --lib -- --ignored registers_a_real_hotkey`.

## Podgląd następnej sceny (część K7)
Monitor „Następna” w Studiu pokazuje całą scenę, którą Bridge rysuje drugi raz w pętli Programu (`bridge-render/src/scene_preview.rs`).

- **Rysowanie:** po klatce Programu, osobnym `submit`, do drugiego celu w rozmiarze Programu, potem zmniejszenie do 640 px. Najwyżej 10 razy na sekundę.
- **Pierwszeństwo Programu:** przebieg jest pomijany, gdy Program się spóźnił (i 500 ms po tym), gdy do następnej klatki zostało mniej niż `max(2 ms, min(2 × ostatni przebieg, pół okresu))` albo poprzedni odczyt nie wrócił. Panika w przebiegu wyłącza podgląd na 5 s, po trzech do restartu Bridge, bez przebudowy urządzenia GPU.
- **Źródła:** wspólne z Programem. Tylko dla podglądu są otwarte przy czytelniku i 2 s po nim; ich klatki są wgrywane tylko w taktach, w których rusza przebieg. Scena podglądana nie trafia do miksera.
- **Filmy:** film, którego Program nie pokazuje, ma w podglądzie drugi, zawsze niemy dekoder (`VideoKey::preview`). Zaczyna od miejsca filmu Programu, nie zapisuje miejsca i nie ma go w `media.state`. Stan `media.control` bierze przy otwarciu; późniejsze polecenie nie dociera do otwartej już kopii.
- **Wybór sceny:** każde połączenie ma własne życzenie (`preview.setScene`), które znika z rozłączeniem. Strumień jest jeden, więc rysowana jest scena wybrana najpóźniej spośród połączeń, które jakąś mają.
- **Wyłączenie:** `--no-scene-preview` (punkt odniesienia w pomiarze i wyłącznik awaryjny).
- **Log (`debug`, co 10 s):** `scene preview` z polami `frames`, `skipped`, `max_ms`.

### Pomiar K7 (Windows)
Nie wykonany. Każdy przebieg 5 minut, Program 1080p60, trzy kamery, transmisja albo nagranie.

| Układ | `renderLateFrames` (przyrost) | `renderFps` | CPU | `skipped` | `max_ms` |
| --- | --- | --- | --- | --- | --- |
| Bez podglądu (`--no-scene-preview`) | | | | | |
| Następna: scena z kamerą | | | | | |
| Następna: scena z filmem 1080p | | | | | |
| Następna: scena ze stroną | | | | | |
| Następna: kamera, `fade` co ok. 20 s | | | | | |

### Próba K7 (Windows)
Nie wykonana. Projekt: realizator z trzema kamerami, scena z filmem 1080p, którego źródło jest na kanale miksera, scena ze stroną i scena z ekranem.

1. Automat: „Następna” pokazuje scenę, którą pulpit podaje jako następną, z nakładkami i układem.
2. Mówi ktoś inny, następna scena się zmienia: obraz w „Następnej” zmienia się w ciągu około 1,5 s.
3. Ręczne wejście na scenę z kamerą, która była w „Następnej”: obraz od razu, bez czarnej klatki.
4. Scena z filmem jako następna: film gra w „Następnej”, a nie słychać go w odsłuchu, na miernikach ani w nagraniu.
5. Wejście tej sceny na Program: film zaczyna tam, gdzie zacząłby bez podglądu.
6. Scena ze stroną: strona nie ładuje się od nowa przy wejściu na Program. Z „odśwież przy aktywacji” przeładowuje się wtedy, gdy staje się następną. Zanotować, czy to przeszkadza.
7. Scena z ekranem: 2 minuty bez migania i bez czarnych lub zielonych klatek na Programie.
8. Wstrzymanie i wznowienie automatu: „Następna” zgadza się z pulpitem.
9. Inna karta przeglądarki na 30 s: `frames` w linii `scene preview` przestaje rosnąć, a po powrocie obraz wraca w około 1 s.
10. Tryb ręczny: dioda kamery z następnej sceny się świeci. To zamierzone.
11. Bridge 0.3.0 z nowym Studiem: „Następna” pokazuje nazwę sceny i informację o nowszym Bridge.
