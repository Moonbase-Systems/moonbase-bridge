# Etap 11: automatyczny realizator

Plan całości: `plans-stage11/plan-stage11-fable.md` (poza repozytorium). Decyzja: [ADR-014](./decisions.md).

## Dokument (format 5)
Bridge czyta `project.studio`, `scene.settings.director.enabled` i `project.settings.director`. Szczegóły pól: `crates/bridge-project/src/studio.rs`. Brak pól to dokument bez studia: realizator nie ma czego wybierać.

## Kogo pokazuje scena
Suma `target.personIds` kamer studia, których `sourceId` rysuje widoczny element sceny, w kolejności `studio.people`. Wspólna fixtura: `crates/bridge-project/tests/fixtures/studio/studio-room.json`.

## Kontrakt 1.14
Flaga `director` (tylko z `audio_mix`), polecenie `director.setMode { mode: auto | manual }` i zdarzenie `director.state { mode, failed, decision, signals, scores }`. Pełny opis: `docs/contract.md` (po `media_control`). Typy: `crates/bridge-contract/src/director.rs`, przykłady: `tests/examples/director-*.json`.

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

## Reguły i progi
Wartości liczbowe (sekcja „Realizator na dźwięku”) to punkt startu; strojenie w części I.

## Próba ręczna (Windows)
Nie wykonana przy pisaniu części E. Bridge kompiluje się na Windows (`just build-win`), ale nie był tam uruchomiony. W logu: `the director switches Program` przy przełączeniu automatu, a przy kliku operatora sam wpis `program scene`. Do zrobienia: `just run-win`, dokument v5 z dwiema scenami kamer i dwoma mikrofonami, `director.setMode {auto}`, mówienie do jednego mikrofonu (Program na zbliżenie, `director.state` około 5 razy na sekundę), kliknięcie sceny w Studiu (tryb `manual`).

## Pomiary
(część G: obciążenie przy trzech kamerach)
