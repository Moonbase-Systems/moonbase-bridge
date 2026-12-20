# Etap 11: automatyczny realizator

Plan całości: `plans-stage11/plan-stage11-fable.md` (poza repozytorium). Decyzja: [ADR-014](./decisions.md).

## Dokument (format 5)
Bridge czyta `project.studio`, `scene.settings.director.enabled` i `project.settings.director`. Szczegóły pól: `crates/bridge-project/src/studio.rs`. Brak pól to dokument bez studia: realizator nie ma czego wybierać.

## Kogo pokazuje scena
Suma `target.personIds` kamer studia, których `sourceId` rysuje widoczny element sceny, w kolejności `studio.people`. Wspólna fixtura: `crates/bridge-project/tests/fixtures/studio/studio-room.json`.

## Kontrakt 1.14
Flaga `director` (tylko z `audio_mix`), polecenie `director.setMode { mode: auto | manual }` i zdarzenie `director.state { mode, failed, decision, signals, scores }`. Pełny opis: `docs/contract.md` (po `media_control`). Typy: `crates/bridge-contract/src/director.rs`, przykłady: `tests/examples/director-*.json`.


## Kontrakt 1.15
Cecha `director_modules`, polecenie `director.modules.install { id }` i zdarzenie `director.modules.state { modules }` (część H). Opis: `docs/contract.md`, a pobierany pakiet: sekcja „Pakiet twarzy (część H)” niżej.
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
   program.setScene -> Handle::operator_scene(|| session.set_program_scene) -> tryb manual
App::snapshot -> Handle::repeat (po monitor.state)
```

Kolejność blokad: bramka snapshot/polecenie serwera, potem `director.Shared`, potem `session.core`, potem `publisher.hub`. Wątek realizatora nie bierze bramki serwera.

Wyścig z operatorem: wątek przełącza scenę pod blokadą `Shared` i po ponownym sprawdzeniu, że tryb to `auto`. Przyjęte `program.setScene` ustawia `manual` pod tą samą blokadą, więc spóźnione przełączenie automatu nie nadpisze wyboru operatora. Awaria (panika) wyłącza tylko automat: `failed: true`, tryb `manual`, `decision: null`; transmisja, RTMP i nagranie idą dalej.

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
Bridge pobiera na polecenie Studia (`director.modules.install { id: "face" }`, kontrakt 1.15, cecha `director_modules`) pakiet z biblioteką ONNX Runtime 1.31.0 (Microsoft, MIT) i modelem UltraFace RFB-320 (MIT). Cecha działa też bez realizatora (Linux); sama analiza twarzy działa tylko tam, gdzie jest realizator (Windows). Platformy pakietu: Windows x64 i Linux x64. Gdzie indziej Bridge nie ogłasza `director_modules`.

| Plik | Adres | SHA-256 | Rozmiar | Licencja |
|---|---|---|---|---|
| archiwum Windows | `github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-win-x64-1.31.0.zip` | `3958d8a4...82195` | 82 887 349 B | MIT |
| archiwum Linux | `.../onnxruntime-linux-x64-1.31.0.tgz` | `cc5c72ba...03a57` | 11 408 003 B | MIT |
| model | `raw.githubusercontent.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB/dffdddda.../models/onnx/version-RFB-320.onnx` | `34cd7e60...f88017` | 1 270 727 B | MIT |
| licencja modelu | ten sam commit, `LICENSE` | `21f0df2b...b44c` | 1 063 B | MIT |

Pełne sumy i sumy wyciąganych plików (`onnxruntime.dll` 17 253 176 B, `libonnxruntime.so.1.31.0` 29 345 384 B, dwa pliki licencji) są w `crates/bridge-modules/src/catalog.rs`. Sumy archiwów zgadzają się z polem `digest` API wydań GitHuba. Sumy modelu i jego licencji policzył wykonawca części H z pobranych plików (21 grudnia 2026); model i licencja leżą pod stałym commitem, a ich skróty bloków git (`a5e23096986e29ffbd2e113288050b1a91d76551`, `794483de9578a726c7f0df601373aa20236d0459`) zgadzają się z API zawartości GitHuba. Z archiwum Windows Bridge bierze tylko `onnxruntime.dll` oraz licencję i uwagi stron trzecich (nie `onnxruntime_providers_shared.dll`), z Linuksa te same pliki: `libonnxruntime.so.1.31.0` (`.so` i `.so.1` to dowiązania), licencję i uwagi stron trzecich.

- Bezpieczeństwo: tylko HTTPS (także przekierowania), tylko adresy z katalogu w kodzie, pierwszy host `github.com` albo `raw.githubusercontent.com`. Każdy plik ma przypięty rozmiar i SHA-256; dłuższa treść jest odrzucana od razu. Limity: łączenie 15 s, odpowiedź 30 s, całość 20 min, 5 przekierowań. Certyfikaty z magazynu systemu (`rustls-platform-verifier`), TLS `rustls` z `ring`.
- Miejsce: `%LOCALAPPDATA%\MoonBase\Bridge\modules\face\1.0.0\` (Linux `~/.local/share/moonbase/bridge/modules/face/1.0.0/`), opcja `--modules-dir` / `MOONBASE_BRIDGE_MODULES_DIR`.
- Zapis atomowy: pobieranie do `modules/tmp/face-<czas>/`, po sprawdzeniu wszystkich sum `manifest.json`, potem jeden `rename` na miejsce. `tmp/` jest czyszczony przy starcie, inne wersje usuwane, a bieżąca sprawdzana ponownie po rozmiarze i SHA-256 każdego pliku (dokładnie ten zbiór plików; nadmiarowy albo zmieniony plik usuwa pakiet).
- Stan: `director.modules.state` (`missing`, `downloading` z `progress`, `ready`, `failed` z kodem). Postęp najwyżej 2 razy na sekundę. Bez wznawiania: błąd sieci to pobieranie od zera.
- Brak polecenia `remove`: na Windows nie da się usunąć załadowanej biblioteki. Ręcznie: zatrzymaj Bridge i usuń `%LOCALAPPDATA%\MoonBase\Bridge\modules\face`.
- Windows: biblioteka ONNX Runtime wymaga Microsoft Visual C++ Redistributable 2019 lub nowszego. Bridge sam go nie doinstalowuje; Studio ma pokazać podpowiedź przy błędzie wczytania (`load_failed`); samo wczytywanie biblioteki to część H2.
- Budowanie: `ring` (TLS pobierania) kompiluje C, więc `just build-win` w WSL potrzebuje `clang` (opis w README; nie sprawdzone, czy samo `clang` wystarcza ani czy build przechodzi: w części H1 nie było clanga w WSL). Wyłącznie na x86_64: `ureq`, `rustls` i `ring` nie wchodzą na arm64. `deny.toml` sprawdza te same cztery cele co `about.toml`.
- Sprawdzone w WSL: prawdziwe pobranie obu pakietów (84 MB Windows, 12,7 MB Linux; 1,6 s w sieci domowej) i zgodność wszystkich przypiętych sum: `cargo nextest run -p bridge-modules --run-ignored only`. Nie sprawdzone: pobieranie przez Bridge na Windows, certyfikaty Windows, proxy.

## Analiza twarzy (część H2)
W przygotowaniu.

## Reguły i progi
Wartości liczbowe (sekcja „Realizator na dźwięku”) to punkt startu; strojenie w części I.

## Próba ręczna (Windows)
Nie wykonana przy pisaniu części E. Bridge kompiluje się na Windows (`just build-win`), ale nie był tam uruchomiony. W logu: `the director switches Program` przy przełączeniu automatu, a przy kliku operatora sam wpis `program scene`. Do zrobienia: `just run-win`, dokument v5 z dwiema scenami kamer i dwoma mikrofonami, `director.setMode {auto}`, mówienie do jednego mikrofonu (Program na zbliżenie, `director.state` około 5 razy na sekundę), kliknięcie sceny w Studiu (tryb `manual`).


Próba G (Windows, trzy kamery USB, dwa mikrofony, tryb Automat): karta „Sygnały” pokazuje trzy kamery „Obraz OK” w ciągu ok. 1 s (diody kamer spoza Programu się zapalają, to zamierzone); zasłonięcie dłonią na 5 s: po ok. 1 s „Zasłonięta”, Program schodzi z powodem „zasłonięty obiektyw”, scena ma ocenę bliską 0; po odsłonięciu ok. 2 s do „Obraz OK”. Fałszywe alarmy: szybki ruch dłoni, światło włączone i wyłączone na chwilę. Kapturek, palec przy soczewce, kartka, gładka ściana: zanotować. Tryb ręczny: wiersze kamer znikają po ok. 1,5 s, diody gasną po ok. 10 s. Zmiana trybu kamery w `auto`, potem zejście z `auto` (patrz ograniczenie wyżej). 5 minut w `auto` i 5 w ręcznym: CPU `moonbase-bridge.exe`, `renderFps`, `renderLateFrames`, linie `director frames` (`max_ms`) i `occlusion frame` (`mean`, `deviation`, `edges`) dla ujęcia zwykłego i zasłoniętego każdej kamery.

## Pomiary
(część G: obciążenie przy trzech kamerach) do uzupełnienia po próbie właściciela.
