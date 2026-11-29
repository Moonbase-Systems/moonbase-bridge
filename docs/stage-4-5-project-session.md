# Etapy 4 i 5: model projektu i sesja

Rozpisanie etapów 4 i 5 z [plan.md](./plan.md), robionych razem. Cel: Bridge przyjmuje `ProjectFile` z Studio, parsuje go do typów Rust i prowadzi sesję oraz publikację RTMP według tabel z [contract.md](./contract.md). Studio pokazuje stan, który Bridge zgłasza. Nic jeszcze nie rysuje i nie nadaje. Wyjście zastępuje symulacja, a prawdziwy `ffmpeg` wchodzi w etapie 6.

## Stan

Kroki A–G są zrobione. Zmiany względem planu:

- Przypadki brzegowe parsera (nowe pola, nieznane typy, błędne dokumenty) test buduje w kodzie z fixtur Studio, zamiast trzymać osobne pliki.
- Karta przeładowana w trakcie transmisji wysyła `project.update` na rewizji, którą zgłasza Bridge. `session.load` w `running` jest odrzucane.
- Pole `audioMixer.overlay` nie weszło do modelu. Nikt go jeszcze nie czyta.
- `bridge-server` subskrybuje nowe gniazdo przed odczytem snapshotu. Raport wyjścia w trakcie handshake'u nie ginie.

Do sprawdzenia: kamień milowy w przeglądarce na Windows. Pełny cykl przeszedł przez WebSocket na binarce (Linux) i w testach uruchamianych jako binarki Windows. Test `oversized_message_closes_with_1009` pada na Windows także przed tymi zmianami.

## Stan wyjściowy

- `session.load` i `project.update` są w kontrakcie 1.0. `project` to `ProjectBlob` (mapa JSON). Bridge sprawdza tylko liczbowe `formatVersion`, a `StubApp` odpowiada na każdą komendę `not_supported`. `main.rs` pomija `Publisher`.
- Studio zapisuje `formatVersion: 4` (`CURRENT_PROJECT_FILE_FORMAT_VERSION`). Schemat to `projectFileSchema` w `layers/studio/app/schemas/project-file.schema.ts` i `scene-elements/`. Studio migruje v1–v3 do v4 przed walidacją, więc na drut idzie zawsze v4.
- Studio nie wysyła ani `session.load`, ani `project.update`. `isBridgeSessionUsable` znaczy dziś „handshake udany”. `StudioTopBar.vue` trzyma `BRIDGE_CAN_STREAM = false`.
- README, `architecture.md` i ADR-004 mówią o „ProjectFile v2”.
- Tabele stanów w `contract.md` nie mają kilku przejść, których automat potrzebuje (D9).

## Decyzje

### D1. Drut zostaje nieprzezroczysty

`ProjectBlob` zostaje w `bridge-contract` jako `Map<String, Value>`. `bridge-contract` nie zależy od `bridge-project`. Studio ma własny typ dokumentu w Zod i nie potrzebuje drugiego z Rust. Parsowanie robi `bridge_project::parse(&ProjectBlob)`.

### D2. Zgodność w przód, ścisłość znanych typów

- Nieznane pola: serde je pomija. Nigdzie `deny_unknown_fields`, także tam, gdzie Zod ma `.strict()`.
- Nieznany wariant (nowy `type` elementu, źródła, efektu, przejścia, `kind` tła): wariant `Unknown { kind: String }`. Render go pomija i loguje raz. Dokument przechodzi.
- Znany wariant z błędnym polem: cały dokument jest odrzucony z `invalid_project` i ścieżką w `details.path`. Tak samo w każdym stanie sesji, także w `running`. Studio waliduje Zod przed wysłaniem, więc to błąd w Studio, a fixtury mają go złapać wcześniej.
- Domyślne wartości z Zod (`.default(...)`) mają `#[serde(default)]` z tą samą wartością: `audio: false`, `global: false`, `master.effects: []`, `presets: []`, `underline`, `strikethrough`, `sizing: dynamic`.

Tagowane enumy serde nie mają `#[serde(other)]` z danymi. Każda unia dostaje własny `Deserialize`: wczytaj `Value`, przeczytaj tag, znany tag parsuj ściśle, nieznany zamień na `Unknown`. Jeden pomocnik w `tagged.rs` na wszystkie unie.

### D3. Obsługiwane `formatVersion`

`SUPPORTED_FORMAT_VERSIONS = [4]`. Inna liczba to `invalid_project` z `details: { formatVersion, supported: [4] }`. Wyższa wersja znaczy, że Bridge jest starszy od Studio. Studio pokazuje wtedy „Zaktualizuj Bridge…”.

`bridge.hello` dostaje `capabilities.projectFormatVersions: [4]`. Kontrakt i tak idzie na `1.1` (D10), więc pole wchodzi w tym samym podbiciu. Studio wie przed `session.load`, że dokument nie przejdzie.

### D4. Zakres modelu

Typujemy to, czego potrzebują etapy 6–9. Resztę trzymamy jako `serde_json::Value` albo pomijamy.

| Część dokumentu | Model | Kto użyje |
| --- | --- | --- |
| `project.id` | pełny | sesja (D8), logi |
| `settings.outputProfile`, `settings.audio`, `settings.output` | pełny | render (7), encoder (6) |
| `scenes[]`: `id`, `name`, `background`, `elements`, `groups`, `settings.defaultTransitionId` | pełny | render (7), program (D11) |
| `elements[]`: pola wspólne (`transform`, `crop`, `appearance`, `visibility`, `parentGroupId`, `effects`) i `settings` każdego typu | pełny | render (7) |
| element `overlay`: `overlayKind`, `content`, `animations` | `overlayKind` typowany, reszta `Value` | później |
| `sources[]`: wszystkie typy | pełny | render (7), urządzenia (8) |
| `assets[]`: `id`, `type`, `location`, `availability`, `metadata` | pełny | render (7) |
| `audioMixer.master`, `channels[]` | pełny, z efektami audio | miks (9) |
| `audioMixer.overlay`, `presets` | `Value` | później |
| `transitions[]` | pełny | przejścia (10) |
| `scene.animations`, `metadata`, `preferences`, `name` i `type` projektu | pominięte albo `Value` | nikt |

Kolory zostają `String`, parsuje je render w etapie 7. Liczby to `f64`, także `frameRate` (29.97). `fontWeight` to enum `Number(f64) | Named(String)`. `shapeType: "line"` mapujemy na `Triangle`, tak jak Zod.

### D5. Walidacja semantyczna

Bridge nie powtarza wszystkich reguł Zod. Odrzuca tylko to, co robi dokument niejednoznacznym:

- odrzucenie (`invalid_project`): powtórzone `id` sceny, źródła, assetu, elementu w scenie. Projekt bez scen przechodzi, bo Studio tworzy nowy projekt bez scen (wyszło przy pierwszym teście w przeglądarce). Scena programu jest wtedy pusta;
- ostrzeżenie (log, lista `ProjectIssue`): element wskazuje nieistniejące źródło, asset albo kanał, grupa ma nieistniejącego członka. Render traktuje to jak brakujące źródło.

`Project` dostaje indeksy po `id` (`scene()`, `source()`, `asset()`), budowane raz przy parsowaniu.

### D6. Crate `bridge-session`: czysty rdzeń, cienka powłoka

Automat jest czystą strukturą bez I/O, zegara i tokio:

```rust
pub struct Session { /* stan sesji, stan RTMP, wczytany projekt, scena programu */ }

impl Session {
    pub fn handle(&mut self, command: Command, now: Timestamp) -> Result<Vec<Effect>, ErrorPayload>;
    pub fn on_output(&mut self, event: OutputEvent, now: Timestamp) -> Vec<Effect>;
    pub fn snapshot(&self) -> SessionSnapshot;
}

pub enum Effect {
    Publish(ServerFrame),          // session.state, rtmp.state
    ProjectLoaded(Arc<LoadedProject>),
    ProgramScene(SceneId),
    StartOutput, StopOutput, PauseOutput, ResumeOutput,
}

pub enum OutputEvent { Live, Failed(ErrorPayload), Stopped, StopFailed(ErrorPayload), Paused }
```

Powłoka (`SessionDriver` w `bridge-session`, feature `runtime`, albo w `moonbase-bridge`) trzyma `Session` za mutexem, wykonuje efekty, przekazuje zdarzenia wyjścia z powrotem do `on_output` i implementuje `bridge_server::Application`.

Wyjście to port:

```rust
pub trait Output: Send + 'static {
    fn start(&mut self, settings: OutputSettings) -> impl Future<Output = ()> + Send;
    fn stop(&mut self) -> impl Future<Output = ()> + Send;
    fn pause(&mut self) -> impl Future<Output = ()> + Send;
    fn resume(&mut self) -> impl Future<Output = ()> + Send;
}
```

Zdarzenia wyjścia płyną kanałem `mpsc<OutputEvent>` do powłoki. Etap 6 dopisuje implementację z `ffmpeg`. W tym etapie są dwie:

- `FakeOutput` w testach. Test steruje zdarzeniami ręcznie.
- `SimulatedOutput` w binarce, za flagą `--simulate-output` (`MOONBASE_BRIDGE_SIMULATE_OUTPUT`). Po `start` zgłasza `Live` po 500 ms, `stop` kończy od razu. Bez flagi `stream.start` odpowiada `not_supported`. Studio może w ten sposób zbudować przyciski transmisji przed etapem 6.

Projekt dla przyszłych konsumentów (render, miks) wychodzi przez `tokio::sync::watch::Sender<Option<Arc<LoadedProject>>>`, gdzie `LoadedProject { revision, project, issues }`. Render w etapie 7 subskrybuje kanał i sam liczy różnicę.

### D7. Błąd dokumentu a błąd sesji

- Dokument nie przechodzi parsowania: synchronicznie `error` / `invalid_project`, sesja i poprzedni projekt zostają. Dotyczy `session.load` i `project.update`.
- Porażka po przyjęciu dokumentu (od etapu 7: brak assetu, urządzenia): `ack`, potem `session.state { error }`.

W etapach 4–5 parsowanie jest synchroniczne, więc `session.load` przechodzi `initializing` bez osobnego zdarzenia: `ack`, potem `session.state { ready }`. Automat ma już stan `initializing` i przejście `initializing → error`, ale w tym etapie nic go nie wyzwala poza testem.

### D8. Jedna karta edytuje

Edycja jednego Bridge z dwóch kart Studio nie jest wspierana. Bridge niczego tu nie wymusza. Kilka gniazd dalej działa (ADR-007), bo przeładowanie karty nakłada stare gniazdo na nowe, a druga karta może oglądać stan.

Studio:

- liczy rewizję monotonicznie od `Date.now() * 1000` przy otwarciu albo utworzeniu projektu. Po przeładowaniu karty licznik od 1 mógłby trafić na rewizję poprzedniego dokumentu i Studio uznałoby, że Bridge ma jego projekt;
- wysyła `session.load` po handshake, gdy `revision` w snapshocie różni się od jego własnej, po otwarciu albo utworzeniu projektu i po `revision_conflict`;
- nie reaguje na `session.state` z obcą rewizją. Inaczej dwie karty przepychałyby się bez końca.

Dwie karty edytujące naraz nadpisują się nawzajem. `contract.md` zapisuje to jako nieobsługiwany scenariusz.

### D9. Uzupełnienie tabel stanów

Tabele w `contract.md` nie mają przejść, bez których automat nie jest pełny. Dopisujemy:

| Maszyna | Z | Przyczyna | Do |
| --- | --- | --- | --- |
| RTMP | `connecting` | `stream.stop` | `idle` (przerwanie łączenia) |
| RTMP | `connecting` | `stream.pause` | `invalid_state` |
| RTMP | `live` | publikacja zerwana | `error` |
| RTMP | `paused` | `stream.pause` | `invalid_state` |
| sesja | `running` | `stream.start` | `invalid_state` |
| sesja | `ready`, `connected`, `error` | `stream.stop` / `pause` / `resume` | `invalid_state` |

`stream.pause` i `stream.resume` są ważne tylko w `running`. `stream.stop` w `running` przestawia RTMP na `idle` z dowolnego stanu poza `idle`. RTMP `idle` w sesji `running` jest możliwe tylko przez chwilę w `stopping`.

`stopping` kończy się, gdy wyjście zgłosi `Stopped` (`→ ready`) albo `StopFailed` (`→ error`). W `stopping` każda komenda poza `devices.list` i `project.update` to `invalid_state`.

Każda zmiana stanu to jedno zdarzenie z nowym `since` dla RTMP. Komenda odrzucona z `invalid_state` nie publikuje nic.

### D10. Kontrakt 1.1

Dwa pola opcjonalne, czyli minor:

- `session.state.programSceneId?`: scena na programie. Studio pokazuje to, co zgłasza Bridge, także po `program.setScene`.
- `capabilities.projectFormatVersions` (D3).

`CONTRACT_VERSION` 1.1, `just schema`, `pnpm bridge:types` w Studio, nowe przykłady.

### D11. Scena programu

- Po `session.load` program to scena, która była na programie, jeśli nadal istnieje w dokumencie. W przeciwnym razie pierwsza scena.
- `program.setScene` z nieistniejącym `sceneId`: `invalid_payload` z `details.sceneId`.
- `project.update` usuwa scenę z programu: program przechodzi na pierwszą scenę, `session.state` z nowym `programSceneId`, log `warn`.
- `program.setScene` jest ważne w `ready` i `running` (contract.md).

## Kroki

Każdy krok da się zmergować osobno, z zielonym CI.

### A. Dokumenty i kontrakt 1.1 (Bridge)

- [ ] README, `architecture.md`, ADR-004: „ProjectFile v2” → „ProjectFile (dziś `formatVersion` 4)”. ADR-004 dopisuje D2 i D5.
- [ ] `contract.md`: reguły rewizji (tabela w kroku D), D7, D8, D9, D11. ADR-006: zdanie „until stage 4 …” zastępują D2 i D3. Opis `details` przy `invalid_project`.
- [ ] `architecture.md`: `bridge-project` i `bridge-session` przechodzą z „planowanych” do tabeli crate'ów. Port `Output` na schemacie.
- [ ] Kontrakt 1.1 (D10): pola, `just schema`, przykłady `session-state.json`, `bridge-hello.json`, nowe `error-invalid-project.json`.
- [ ] Studio: `pnpm bridge:types`, typy TS z nowymi polami.

### B. Fixtury z Studio (Studio + Bridge)

Fixtury powstają przed modelem. Model piszemy pod prawdziwe dokumenty, a nie pod przepisany schemat.

Studio:

- [ ] `scripts/bridge-fixtures.ts`, `pnpm bridge:fixtures` (jak `bridge:types`, `node --experimental-strip-types`). Buduje projekty przez fabryki i komendy domeny i zapisuje `JSON.stringify(toProjectFile(project), null, 2)` do `../moonbase-bridge/crates/bridge-project/tests/fixtures/studio/`. Stałe `id` i daty.
- [ ] Test w Studio: każda fixtura przechodzi `parseProjectFile`.

| Plik | Zawartość |
| --- | --- |
| `empty.json` | nowy projekt, jedna pusta scena |
| `elements-all.json` | po jednym elemencie każdego typu, w tym `overlay` i `audioVisual` |
| `sources-all.json` | po jednym źródle każdego typu, kamera z `deviceId` i bez |
| `backgrounds.json` | trzy sceny: `none`, `color`, `image` |
| `transform-crop.json` | obrót, kotwice, `flip`, crop, krycie, każda wartość `fitMode` |
| `groups.json` | grupa z transformem i kryciem |
| `effects.json` | każdy `type` efektu elementu |
| `audio-mixer.json` | master, kanały z EQ, kompresorem, limiterem, bramką, overlay bus |
| `transitions.json` | każdy `type` przejścia |
| `fractional-fps.json` | `outputProfile` 1920×1080 @ 29.97 |

Bridge:

- [ ] `just project-fixtures` woła `pnpm --dir ../moonbase-studio-web bridge:fixtures`. Fixtury są w repozytorium, CI Bridge nie potrzebuje Node.
- [x] Przypadki brzegowe (nowe pola, nieznane typy, błędny znany typ, powtórzone `id`, projekt bez scen, `formatVersion` 3 i 5) test buduje w kodzie z fixtur Studio, zamiast trzymać osobne pliki. Idą wtedy za formatem, gdy Studio przegeneruje fixtury.

`z.toJSONSchema` z Zod 4 pomijamy. Fixtury z prawdziwego kodu Studio sprawdzają więcej, a schemat z `superRefine` i `.transform` nie oddaje wszystkich reguł.

### C. `bridge-project`: typy, parsowanie, testy

- [ ] Crate `crates/bridge-project`. Zależności: `bridge-contract` (wspólne id, `ProjectBlob`, `ErrorPayload`), `serde`, `serde_json`, `thiserror`, nowa `serde_path_to_error` (MIT/Apache). Dev: `pretty_assertions`.
- [ ] Nowe id w `bridge-project`: `ProjectId`, `ElementId`, `AssetId`, `GroupId`, `ChannelId`, `TransitionId`, `EffectId`. `SceneId` i `SourceId` z `bridge-contract`.
- [ ] Moduły:

```
crates/bridge-project/src
├── lib.rs               # parse(), ParseError, Parsed, LoadedProject, SUPPORTED_FORMAT_VERSIONS
├── file.rs              # ProjectFile { format_version, project }
├── project.rs           # Project + indeksy po id
├── settings.rs          # OutputProfile, AudioSettings, OutputSettings
├── scene.rs             # Scene, SceneBackground, SceneGroup
├── element.rs           # SceneElement { common, kind }, Transform2D, Crop, Appearance
├── element_settings.rs  # Camera, Screen, Image, Video, Text, Shape
├── effect.rs            # ElementEffect + Unknown
├── source.rs            # Source { id, name, kind }
├── asset.rs             # Asset, AssetLocation
├── audio.rs             # AudioMixer, MasterBus, AudioChannel, AudioEffect
├── transition.rs        # Transition
├── tagged.rs            # Deserialize unii z wariantem Unknown
└── validate.rs          # duplikaty → błąd, wiszące odwołania → ProjectIssue
```

- [ ] `SceneElement`: pola wspólne przez `#[serde(flatten)]` na `ElementCommon`. Jeśli `flatten` z własnym `Deserialize` gubi ścieżki błędów, wariant parsujemy z `Value` w `tagged.rs`, a pola wspólne osobnym `from_value`.
- [ ] Bez `Serialize` (ADR-004). `Debug`, `Clone`, `PartialEq`.
- [ ] `parse(&ProjectBlob) -> Result<Parsed, ParseError>`, `Parsed { project, issues }`. Kolejność: `formatVersion` → struktura przez `serde_path_to_error` → duplikaty → wiszące odwołania → indeksy. `&serde_json::Value` implementuje `Deserializer`, więc nie klonujemy dokumentu.
- [ ] `ParseError` (`UnsupportedFormat`, `Structure { path }`, `DuplicateId { kind, id }`) i `From<ParseError> for ErrorPayload` z `invalid_project` i `details`.

Testy:

- [ ] Każda fixtura z `studio/` przechodzi bez `ProjectIssue`. Kilka asercji na treść (liczba scen, typ elementu na indeksie, `frameRate == 29.97`).
- [ ] Indeks w `scene.elements` zostaje indeksem w modelu.
- [ ] Test własności: dołożenie `"zzFuture": {"x": 1}` do każdego obiektu fixtury nie zmienia wyniku.
- [ ] `future-variants.json` daje `Unknown { kind }` na właściwych pozycjach i nie przesuwa sąsiadów.
- [ ] Każdy `bad-*.json` daje właściwy `ParseError` i ścieżkę.
- [ ] Wiszące odwołanie to `ProjectIssue`, nie błąd.
- [ ] Dokument 50 scen × 50 elementów: czas parsowania w logu testu, bez progu w CI.

### D. `bridge-session`: automat

- [ ] Crate `crates/bridge-session`, zależy od `bridge-contract` i `bridge-project`. Rdzeń bez tokio (D6).
- [ ] Stany i przejścia z `contract.md` plus D9. Rewizje:

| Komenda | Warunek | Odpowiedź | Skutek |
| --- | --- | --- | --- |
| `session.load` | sesja `running` / `stopping` | `invalid_state` | brak |
| `session.load` | parsowanie nie przeszło | `invalid_project` + `details` | brak, poprzedni projekt zostaje |
| `session.load` | dokument przeszedł | `ack` | `session.state { ready, revision, programSceneId }` |
| `project.update` | sesja nie `ready` / `running` / `stopping` | `invalid_state` | brak |
| `project.update` | `baseRevision ≠` wczytana | `revision_conflict` | brak, Studio wysyła `session.load` |
| `project.update` | `revision ≤ baseRevision` | `invalid_payload` | brak |
| `project.update` | parsowanie nie przeszło | `invalid_project` | brak, rewizja zostaje |
| `project.update` | dokument przeszedł | `ack` | `session.state` z nową rewizją, stan bez zmian |

- [ ] `stream.start` bierze ustawienia wyjścia z wczytanego dokumentu (`OutputSettings` z `settings.outputProfile` i `settings.output`). Adres i klucz RTMP dochodzą w etapie 6 (FR-02). Do tego czasu `OutputSettings` ma tylko rozdzielczość i klatkaż.
- [ ] Program (D11): `ProgramScene` w efektach, `programSceneId` w `session.state`.
- [ ] Testy tabelaryczne: każda para (stan sesji × stan RTMP × komenda) ma oczekiwany wynik. Generowane pętlą, żeby żadna kombinacja nie została pominięta. Osobno: zdarzenia wyjścia w każdym stanie, także spóźnione (`Live` po `stream.stop` nie zmienia `idle`).
- [ ] Niezmienniki po każdym kroku: RTMP poza `idle` tylko w `running` / `stopping`, `revision` jest wtedy i tylko wtedy, gdy projekt jest wczytany, `programSceneId` wskazuje istniejącą scenę.

### E. Powłoka i binarka (Bridge)

- [ ] `SessionDriver`: `Mutex<Session>`, `Publisher`, `watch` z `LoadedProject`, kanał `OutputEvent`, zadanie tokio, które czyta zdarzenia wyjścia. Implementuje `Application`: `snapshot()` z `Session::snapshot`, `handle()` przez `Session::handle` i wykonanie efektów.
- [ ] Zdarzenie wyjścia przychodzi poza komendą. Powłoka bierze ten sam zamek co transport przy komendzie i snapshocie, żeby nowa karta nie zgubiła zmiany stanu. Do sprawdzenia, czy `bridge-server` wystawia ten zamek, czy powłoka trzyma własny i snapshot czyta pod nim.
- [ ] `SimulatedOutput` i flaga `--simulate-output` (D6). Bez flagi port `NoOutput`, który odrzuca start `not_supported`: `Session` dostaje `output_available: bool`.
- [ ] `main.rs`: `StubApp` znika, `Server::bind` dostaje `SessionDriver` z `Publisher`.
- [ ] Logi: `info` przy każdej zmianie stanu (z, do, przyczyna), przy `session.load` liczba scen, źródeł i `ProjectIssue`, każdy `ProjectIssue` jako `warn`.
- [ ] Test integracyjny w `moonbase-bridge/tests/` przez WebSocket:
  - handshake → `session.load` → `ack` + `session.state ready` z rewizją i `programSceneId`;
  - `project.update` → nowa rewizja, ze starym `baseRevision` → `revision_conflict`, zły dokument → `invalid_project` z `details.path`;
  - `stream.start` z `SimulatedOutput` → `running` + `connecting` → `live`, `pause` → `paused`, `resume` → `connecting` → `live`, `stop` → `stopping` → `ready` + `idle`;
  - druga karta dostaje zdarzenia i snapshot z tym samym stanem;
  - zerwanie gniazda w `running` nie zmienia stanu, nowe gniazdo widzi `running` w snapshocie.
- [ ] `just test-win` przechodzi.

### F. Studio: wysyłka dokumentu

Warstwy jak w etapie 3: logika w `application/`, efekty w adapterze.

- [ ] `application/bridge-project-sync.ts`: czysta funkcja `decide(state, input) → { action, nextState }`. Wejście: stan połączenia, snapshot, zmiana dokumentu, odpowiedź na komendę. Akcje: `none`, `send_load`, `send_update`. Pełna tabela testów.
- [ ] Rewizja według D8, w stanie synchronizacji, nie w `ProjectFile`.
- [ ] Wyzwalacz: zmiana trwałej części projektu (to, co trafia do `toProjectFile`). `activeSceneId`, zaznaczenie i historia nie wysyłają nic. Undo i redo wysyłają wynikowy dokument. W czasie gestu nic nie idzie, serwis wystawia `isGestureActive()`.
- [ ] Jedna komenda w locie. Zmiany w czasie oczekiwania zastępują się nawzajem, po `ack` idzie najnowsza z `baseRevision` = ostatnia potwierdzona.
- [ ] `revision_conflict` → `session.load`. `invalid_project` → bez ponawiania do następnej zmiany, komunikat w tooltipie „Bridge”, log z `details`. Format spoza `projectFormatVersions` → „Zaktualizuj Bridge…” bez wysyłki.
- [ ] Dokument powyżej 16 MiB nie idzie, komunikat i log.
- [ ] Adapter w composable obok `useBridgeConnection`, watcher na `studio-session.store` i `bridge-connection.store`.

### G. Studio: stan sesji i transmisji

- [ ] `bridge-connection.store` trzyma `session.state` i `rtmp.state` ze snapshotu i zdarzeń. Bez wyliczania stanu z kliknięć.
- [ ] `isBridgeSessionUsable` → sesja `ready` albo `running` (zapowiedziane w etapie 3).
- [ ] `application/stream-controls.ts`: czysta funkcja `(session, rtmp, pending) → { start, stop, pause, resume }` z `enabled` i etykietą. `pending` to komenda wysłana bez odpowiedzi: przycisk czeka, ale stan dalej pochodzi z Bridge.
- [ ] `StudioTopBar.vue`: `BRIDGE_CAN_STREAM` zastępuje `capabilities` albo pierwsza odpowiedź `not_supported` na `stream.start`. Przycisk działa z `--simulate-output`. Wskaźnik RTMP: `idle`, `connecting`, `live`, `paused`, `error` z kodem w tooltipie.
- [ ] Scena programu: znacznik „Program” przy scenie z `programSceneId` na liście scen i akcja „Na program” (`program.setScene`). Znacznik zmienia się dopiero po `session.state`.

Do rozważenia przy G: czy `--simulate-output` powinien być widoczny w `capabilities.features` (`simulated_output`), żeby Studio pokazało, że transmisja jest na niby. Rekomendacja: tak, to jedno słowo w istniejącej liście.

## Kamień milowy

Bridge na Windows z `--simulate-output`, Studio w przeglądarce na hoście.

1. Otwarcie projektu: w logu Bridge `session.load` z liczbą scen. Sekcje „Po Bridge” pojawiają się dopiero przy `ready`.
2. Każda zatwierdzona zmiana: `project.update` z nową rewizją.
3. „Na program” przestawia znacznik po zdarzeniu z Bridge.
4. Stream → `connecting` → `live`, pauza, wznowienie, stop. Przyciski i wskaźnik idą za stanem Bridge.
5. Przeładowanie karty w `live`: Bridge nadal `running` / `live`, Studio po handshake pokazuje ten sam stan bez ponownego `session.load`.
6. Zły dokument (wymuszony w devtools): `invalid_project` ze ścieżką, Bridge żyje dalej, transmisja trwa.

## Poza etapem

- Różnice między rewizjami i łatki JSON Patch.
- Edycja z dwóch kart (D8).
- Prawdziwe wyjście `ffmpeg`, adres i klucz RTMP (etap 6).
- Kolory, czcionki, rozmieszczenie (etap 7).

## Otwarte pytania na później

- **Assety z `storageKey`.** Klucz wskazuje magazyn przeglądarki, którego Bridge nie odczyta. Render potrzebuje bajtów obrazu i wideo: wysyłka przez HTTP do Bridge, katalog projektu na dysku albo tylko `remoteUrl`. Decyzja przed etapem 7. Model tylko przenosi `location`.
- **Grupy.** Czy `transform` i `appearance` grupy składają się z transformem elementu w podglądzie Pixi. Do sprawdzenia w `infrastructure/pixi/` przed etapem 7.

## Zadania w Linearze

| Zadanie | Repo | Kroki |
| --- | --- | --- |
| Dokumenty i kontrakt 1.1 | Bridge, Studio (typy) | A |
| Generator fixtur projektu | Studio | B |
| `bridge-project`: model i parsowanie | Bridge | B (ręczne), C |
| `bridge-session`: automat sesji i RTMP | Bridge | D |
| Powłoka sesji, symulowane wyjście | Bridge | E |
| Synchronizacja dokumentu z Bridge | Studio | F |
| Stan sesji, przyciski transmisji, scena programu | Studio | G |

C i D da się robić równolegle, gdy D zacznie od projektu w postaci `ProjectBlob`. F czeka na E, G czeka na A i E.
