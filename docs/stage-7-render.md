# Etap 7: Program Output

Rozpisanie etapu 7 z [plan.md](./plan.md). Cel: Bridge rysuje scenę programu na GPU (`wgpu`) w ramce `settings.outputProfile` i podaje surowe klatki na stdin `ffmpeg` zamiast planszy testowej. Rozmieszczenie zgadza się z podglądem Pixi w Studio. `program.setScene` zmienia kompozycję bez zrywania RTMP. Studio widzi klatkę programu z Bridge. Kamer, ekranu i miksu jeszcze nie ma (etapy 8 i 9).

## Stan wyjściowy

- `bridge-encoder`: `Input` ma tylko `TestPattern` (`args.rs`). `FfmpegConfig::new` wpisuje go na sztywno. Proces startuje z `stdin` jako `piped()`, a zatrzymanie pisze `q\n` (`process.rs`, `graceful_stop`).
- `bridge-session`: `SessionApp::project()` daje `watch<Option<Arc<LoadedProject>>>`. Scena programu jest w `Session::program_scene()`, ale na zewnątrz wychodzi tylko jako zdarzenie `ProgramChanged` w logu. Nie ma `watch` ze sceną programu.
- `bridge-project`: pełny model elementów, źródeł, assetów, tła i grup. Kolory to `String`, liczby `f64`. Fixtury Studio: `elements-all`, `transform-crop`, `groups`, `backgrounds`, `effects`, `fractional-fps`, `sources-all`, `output-rtmp`.
- Kontrakt 1.3: `capabilities.features` istnieje (przykład w opisie: `program_preview`), zdarzenie `source.error` istnieje, nikt go nie wysyła.
- Assety `storageKey` są tylko w IndexedDB przeglądarki (`infrastructure/assets/asset-byte-store.ts`). Bridge ich nie odczyta. `remoteUrl` jest w schemacie, Studio go dziś nie tworzy.
- Studio, `infrastructure/pixi/`: `composition-geometry.ts` (kotwica, crop, fit, wyrównanie tekstu, gradient), `composition-scene-sync.ts` (kolejność korzeni i grup), `pixi-composition-engine.ts` (reszta). Pixi rysuje shape, text, image, video, camera, screen, animation, overlay. Z efektów działa blur i maska alfa.
- Kamień milowy etapu 6 sprawdzony w przeglądarce na Windows 8 grudnia 2026. Etap 6 jest na `dev`. Ta gałąź to `feature/program-output`.

## Stan

Etap 7 jest zamknięty. Kroki 0 oraz A–H, J i M są zrobione. Krok K nie jest potrzebny: pomiar w F dał `speed` około 1. Sprawdzone:

- `just e2e-rtmp` na lavapipe: 1920×1080 przy 30 kl./s, środek klatki ze sceny kolorowej `backgrounds.json` (`#1e293b`) w tolerancji 16 po przejściu przez `yuv420p`.
- Kamień milowy na Windows sprawdzony 8 grudnia 2026, punkty 1–9: RX 9070 XT na D3D12, `h264_amf`, MediaMTX w WSL, VLC na Windows.
- Punkt 8: test e2e w wersji release na Windows, 30 minut 1080p30 ze sceną `elements-all`: `speed` 1,0, 30 kl./s renderu i kodera, 0 spóźnionych klatek renderu, 0 pominiętych przez pisarza, 0 zgubionych przez `ffmpeg`. Pamięć prywatna procesu stała, 379,9 MB od pierwszej do ostatniej minuty.
- Opóźnienie od edycji do VLC to głównie bufor odtwarzacza (domyślnie 1000 ms). Przy buforze 200 ms zmiana jest widoczna w ciągu sekundy, a monitor „Program” pokazuje ją od razu.

Poprawki po sprawdzeniu na Windows:

- Cache obrazów i tekstu liczył wiek wpisu jako różnicę numerów rewizji. Rewizje ze Studio to czas w mikrosekundach, więc każda edycja zwalniała wszystkie obrazy i przez kilka klatek znikały z programu. Teraz liczona jest liczba zmian rewizji (test `an_edit_keeps_the_picture_on_screen_however_far_the_revision_jumps`).

## Spis z Studio

Stan `moonbase-studio-web` na `dev` z 8 grudnia 2026.

**Fonty.** Pole „Font” (`InspectorCardText.vue`) oferuje `Arial`, `Inter` i `Roboto`, a zapisany spoza listy font dopisuje na początek. Studio nie ładuje ani `Inter`, ani `Roboto` (`googleFonts` w `moonbase-core` ładuje `Space Grotesk`, `Space Mono` i `Lalezar`). Podgląd Pixi rysuje więc `Roboto` fontem systemowym, a Windows bez zainstalowanego Roboto podstawia inny krój. Bridge i podgląd będą się różnić, dopóki Studio nie ładuje tych samych plików. Wniosek: Studio dostaje `Inter` i `Roboto` z tych samych plików co Bridge (`@nuxt/fonts`, lokalnie). To mała zmiana w Studio, do zrobienia w kroku H.

**Domyślne `TextSettings`** (`createDefaultTextElementSettings`): `fontFamily: Roboto`, `fontSize: 48`, `fontWeight: 400`, `fontStyle: normal`, `color: #ffffff`, `textAlign: left`, `verticalAlign: top`, `lineHeight: 1.2`, `letterSpacing: 0`, `wrap: true`, `overflow: clip`, `maxLines: null`, `backgroundColor: null`, `backgroundOpacity: 0`, `padding: 8`, `strokeColor: null`, `strokeWidth: 0`, `shadow: null`, `underline: false`, `strikethrough: false`, `sizing: dynamic`.

**Fit i crop** (`pixi-composition-engine.ts`, `fitContentRect`, `cropFrame`):

- Crop wycina najpierw prostokąt ze źródła. Fit liczy się dla rozmiaru wyciętego fragmentu, nie całego źródła.
- `none`: skala 1, fragment wyśrodkowany w pudełku. `cover`: skala `max`, wyśrodkowany. `contain`: skala `min`, wyśrodkowany. `fill`: rozciągnięty do pudełka.
- Zawartość zawsze jest przycięta do pudełka (maska `clipTo` z `cornerRadius`), więc `cover` i `none` nie wychodzą poza ramkę elementu.

**Kolejność grup** (`buildSceneListRoots`): grupa stoi na miejscu swojego najniższego członka w `scene.elements`. Element z `parentGroupId` wskazującym nieistniejącą grupę nie jest rysowany wcale. Bridge robi to samo i loguje `warn`.

## Decyzje

### D1. Crate `bridge-render`

```
crates/bridge-render/src
├── lib.rs        # Renderer, Frame, RenderError
├── color.rs      # CSS → premultiplied RGBA (czyste)
├── layout.rs     # Project + scena → DrawList (czyste, port composition-geometry.ts)
├── order.rs      # korzenie i grupy (czyste, port composition-scene-sync.ts)
├── gpu/
│   ├── device.rs     # adapter, device, offscreen target
│   ├── quad.wgsl     # tekstura: crop UV, krycie, maska zaokrąglenia (SDF)
│   ├── shape.wgsl    # prostokąt, elipsa, trójkąt, obrys, gradient (SDF)
│   ├── pipeline.rs   # pipeline'y per tryb mieszania
│   └── readback.rs   # pierścień buforów, wyrównanie wierszy do 256 B
├── text.rs       # glyphon
├── textures.rs   # cache tekstur po sha256, ładowanie obrazów (`image`)
└── program.rs    # pętla programu: zegar, klatki, FrameBus (D5)
```

- Część czysta (`color`, `layout`, `order`) nie zależy od `wgpu` i ma większość testów.
- `wgpu` bez okna i bez powierzchni. Cel renderu to tekstura `Rgba8Unorm` o wymiarach `outputProfile` (zaokrąglone do parzystych, bo `yuv420p` tego wymaga).
- Backendy: `DX12` na Windows, `VULKAN` na Linuksie. Adapter z `power_preference: HighPerformance`, potem `force_fallback_adapter: true` (WARP na Windows, lavapipe na Linuksie). Programowy adapter to `warn` z nazwą w logu. Brak jakiegokolwiek adaptera: render niedostępny (D12).
- WSL i CI nie mają GPU: testy pikselowe idą na lavapipe (`mesa-vulkan-drivers` w CI). `just test-win` idzie na WARP.

### D2. Kolor i mieszanie jak w Pixi

Pixi miesza w przestrzeni sRGB bez linearyzacji, na alfie premultiplikowanej. Robimy to samo, inaczej półprzezroczyste warstwy i gradienty będą jaśniejsze niż w podglądzie:

- tekstura celu `Rgba8Unorm` (nie `Srgb`), tekstury obrazów też `Rgba8Unorm`, bez konwersji gamma;
- shader zwraca kolor premultiplikowany, krycie mnoży wszystkie cztery kanały;
- tryby mieszania (`appearance.blendMode`):

| Tryb | `src` | `dst` |
| --- | --- | --- |
| `normal`, brak, nieznany | `One` | `OneMinusSrcAlpha` |
| `add` | `One` | `One` |
| `multiply` | `Dst` | `OneMinusSrcAlpha` |
| `screen` | `One` | `OneMinusSrc` |

- Kolory CSS parsuje `csscolorparser` (hex, nazwy, `rgb()`, `hsl()`). Błędny kolor to przezroczysty i `warn` raz na element.
- Tło `none` na programie to czarne. Ramka zawsze kryje całość (alfa 1 przed wysłaniem do `ffmpeg`).

### D3. Geometria: port 1:1 z `composition-geometry.ts`

- `transform.x`, `y` to lewy górny róg pudełka. Kotwica (`anchorX * width`, `anchorY * height`) jest punktem obrotu i skali. Obrót w stopniach, zgodnie z ruchem wskazówek zegara (oś Y w dół).
- Odbicie (`flipX`, `flipY`) wokół środka pudełka, po skali i obrocie, tak jak kontener `flip` w Pixi.
- Crop to ułamki rozmiaru źródła, obcięte jak w `cropFrame` (min. 1 px). Fit (`contain`, `cover`, `fill`, `none`) jak `fitContentRect`, środkowane w pudełku. `cover` przycina do pudełka, `none` też.
- `cornerRadius` przycina zawartość do zaokrąglonego pudełka (SDF w shaderze zamiast maski Pixi).
- Grupy jak w Pixi: kolejność korzeni z `buildSceneListRoots` (grupa stoi na miejscu swojego najniższego członka), członkowie grupy w kolejności `group.elementIds` i tylko wtedy, gdy ich `parentGroupId` wskazuje tę grupę (`planSceneSync`). Transform grupy jest rodzicem transformu członka, a krycie się mnoży, bo Pixi v8 nie izoluje warstwy grupy. `architecture.md` mówi dziś o kolejności z indeksu `scene.elements` i dostaje zdanie o grupach.
- `visibility: false` i `audioVisual` nie trafiają do `DrawList`.

`layout(project, scene_id, frame, sizes) -> DrawList` jest czystą funkcją. `sizes` to znane rozmiary źródeł (obraz, wideo). `DrawItem` niesie macierz 3×3 pudełka, prostokąt UV, krycie, tryb mieszania, promień i rodzaj zawartości.

### D4. Testy zgodności z Pixi

Dwa poziomy, oba na fixturach Studio:

1. **Liczbowy (bramka etapu).** `pnpm bridge:fixtures` dostaje drugi wynik: dla każdej fixtury i każdej sceny `*.layout.json` z funkcji Studio (`placementForTransform`, `cropFrame`, `fitContentRect`, `alignTextBlock`, `planSceneSync`) przeliczonych na cztery narożniki każdego elementu w pikselach wyjścia, UV cropu i krycie. Test w `bridge-render` liczy to samo z `layout()` i porównuje z tolerancją 0,01 px. Szybki, deterministyczny, bez GPU i bez przeglądarki.
2. **Pikselowy.** Snapshoty PNG z `bridge-render` na lavapipe dla `transform-crop`, `groups`, `backgrounds` i sceny z kształtami, porównanie z tolerancją (średnia różnica na kanał < 1, maksymalna < 8). Chronią przed regresją renderu, nie dowodzą zgodności z Pixi. Porównanie z prawdziwym zrzutem Pixi robimy ręcznie w kamieniu milowym (zrzut nagrania z Studio obok klatki z Bridge). Automatyczny zrzut Pixi przez Playwright jest poza etapem.

Tekst nie wchodzi do testu liczbowego poza pudełkiem i wyrównaniem bloku: łamanie wierszy i kerning w `cosmic-text` różnią się od przeglądarki.

### D5. Pętla programu i klatki

- `ProgramRenderer` działa na własnym wątku systemowym (nie w tokio), bo `wgpu` czeka na GPU blokująco.
- Wejście: `watch<ProgramView>` z `SessionApp` (D11): dokument i scena programu razem. Każdy tik czyta oba, przelicza `DrawList` tylko po zmianie rewizji, sceny albo rozmiaru źródła.
- Zegar: tik co `1/rate` z `Rate` (ułamek z `bridge-encoder`, przeniesiony do `bridge-contract` albo do `bridge-render`). Numer klatki liczony od startu (`start + n * period`), więc 29.97 nie dryfuje.
- Wyjście: `FrameBus` = `watch<Option<Arc<Frame>>>`, `Frame { seq, pts, width, height, format, data: Bytes }`. Konsumenci (encoder, podgląd) biorą najnowszą klatkę. Brak kolejek w rendererze. (Od etapu 9, krok K, pisarz dostaje każdą klatkę i dobiera ją do dźwięku.)
- Odczyt: pierścień 3 buforów `MAP_READ`. Klatka `n` jest kopiowana do bufora, a mapowana jest klatka `n-2`. Opóźnienie 2 klatek, bez czekania na GPU w każdym tiku. Wiersze mają wyrównanie 256 B, kopiujemy je do ciągłego `Bytes`.
- Spóźniony tik (GPU za wolne): pomijamy go i liczymy `renderer.late`. Encoder i tak dostaje stały klatkaż (D6).
- Renderer pracuje, gdy jest wczytany projekt i jest konsument: transmisja w `running` albo otwarty podgląd. Inaczej śpi. Nie grzeje GPU w `ready` bez podglądu. Po 2 s snu puszcza źródła, chyba że trwa nagranie albo transmisja, także wstrzymana (tabela w [architecture.md](./architecture.md#session)).

### D6. Encoder: `Input::RawPipe`

```
-f rawvideo -pix_fmt rgba -s {W}x{H} -framerate {R} -i pipe:0
-re -f lavfi -i anullsrc=r={SR}:cl={layout}
```

- Etap 6 zapowiedział `RawPipe`. Ton 1 kHz znika: do etapu 9 audio to cisza (`anullsrc`), bo ton na prawdziwym programie przeszkadza.
- Zadanie pisarza w `FfmpegOutput`: na każdy tik zegara pisze do stdin najnowszą klatkę z `FrameBus`. Gdy renderer nie zdążył, pisze poprzednią jeszcze raz. `ffmpeg` dostaje dokładnie `R` klatek na sekundę i stały klatkaż, a znaczniki czasu liczy z numeru klatki.
- Zegar pisarza jest jedynym zegarem strumienia. Renderer może mieć własny tik, ale o tempie decyduje pisarz.
- Zapis do stdin blokuje się, gdy `ffmpeg` nie nadąża. Pisarz wtedy pomija tiki (nie buforuje) i liczy `encoder.skipped`. `speed` < 1 w `runtime.stats` pokazuje to operatorowi.
- Zatrzymanie: zamknięcie stdin zamiast `q\n` (zapowiedziane w D6 etapu 6). `STOP_GRACE` i `kill()` bez zmian.
- Pauza i wznowienie bez zmian: proces znika i wraca, renderer dalej rysuje, jeśli jest podgląd.
- `--test-pattern` (flaga CLI) zostawia stary `Input::TestPattern` do diagnozy łącza bez GPU.

Pasmo: 1080p30 RGBA to ok. 250 MB/s przez potok. Jeśli na Windows `speed` spada poniżej 1, krok K przenosi konwersję do `yuv420p` (BT.709, zakres ograniczony) na GPU w shaderze obliczeniowym: 1,5 B/px zamiast 4, ok. 93 MB/s, i `ffmpeg` pomija `swscale`. Decyzja po pomiarze w kroku F, nie wcześniej.

### D7. Assety: Studio zostaje właścicielem, Bridge trzyma kopię na dysku

Rozważone drogi:

| Droga | Za | Przeciw |
| --- | --- | --- |
| A. Bridge czyta pliki z dysku, dokument trzyma ścieżkę | brak przesyłania, duże wideo od ręki | Studio jest stroną `https`: wybór pliku w przeglądarce nie daje ścieżki. Bez Bridge Studio nie pokaże obrazu (łamie tryb Standalone, ADR-010 w Studio). Ścieżka z jednej maszyny nie działa na drugiej, a pakiet projektu przestaje być przenośny |
| B. Bridge wybiera i zapisuje pliki (natywne okno wyboru, biblioteka Bridge) | ścieżki ustawiają się same | to samo co A, do tego okno w procesie bez okien (ADR-001) i druga biblioteka obok tej w Studio |
| C. Studio trzyma bajty (`storageKey`), Bridge dostaje kopię sam | tryb Standalone i pakiet projektu bez zmian, dokument się nie zmienia, operator nic nie robi | kopia przez loopback (1 GiB to kilka sekund na tej samej maszynie), cache na dysku Bridge |

Wybór: C. Kopia dzieje się sama, więc dla operatora to jest „Bridge ma pliki”, a dokument zostaje przenośny.

- Studio liczy SHA-256 przy imporcie pliku (`crypto.subtle`, dla dużych plików skrót przyrostowy, zob. otwarte pytania) i zapisuje go w `asset.metadata.sha256` (nowe pole opcjonalne, bez podbicia `formatVersion`). Stare assety dostają skrót przy pierwszym otwarciu projektu.
- `PUT /assets/{sha256}` z ciałem pliku. Bridge liczy skrót w locie i odrzuca niezgodny. Ta sama lista `Origin` co `/ws`, ten sam preflight, limit 1 GiB. Plik leży w `{data_dir}/assets/{sha256}` (`directories`). Ten sam plik w dwóch projektach leży raz.
- `POST /assets/missing` z listą skrótów zwraca te, których Bridge nie ma. Bez komendy WebSocket: duże ciało nie mieści się w ramce 16 MiB i nie może blokować zdarzeń.
- Kiedy Studio wysyła: od razu przy imporcie, gdy Bridge jest połączony, oraz po każdym `session.load` i `project.update` z nowym skrótem (tylko braki). Po ponownym podłączeniu Bridge kopia dociera sama.
- Bridge szuka bajtów po `metadata.sha256`. Brak skrótu albo brak pliku: element jest pusty, a Bridge wysyła `source.error` z `code: "asset_missing"` (raz na asset i rewizję). Gdy plik dojdzie, renderer ładuje teksturę i wysyła istniejące zdarzenie `source.recovered`.
- Sprzątanie cache: pliki nieużywane od 30 dni, przy starcie Bridge. Bez limitu rozmiaru w tym etapie.
- `remoteUrl`: obraz z `remoteUrl` to `source.error` `unsupported` (Studio go dziś nie tworzy). Wideo z `remoteUrl` wchodzi z wideo z pliku w etapie 8.
- Ścieżka na dysku Bridge (droga A) może dojść później jako trzeci rodzaj `location` dla plików, których nie chcemy trzymać w przeglądarce (np. wielogodzinne nagrania). Wtedy wybór pliku robi Studio przez listę katalogów z Bridge, nie okno systemowe.

Źródło `browser` (np. nakładki StreamElements) to osobna sprawa. Bridge nie potrzebuje do niego plików, tylko silnika, który wyrenderuje stronę poza ekranem: CEF w trybie offscreen (droga OBS) albo WebView2 / WebKitGTK. To duża zależność i osobna decyzja, poza etapem 7 (plan.md, punkt 10).

### D8. Elementy w etapie 7

| Element | Etap 7 | Jak |
| --- | --- | --- |
| tło `color`, `image`, `none` | tak | kolor, tekstura z fit `cover`, czarne |
| `shape` | tak | SDF: prostokąt z promieniem, elipsa, trójkąt; wypełnienie, krycie, obrys, gradient liniowy i radialny do 8 przystanków |
| `image` | tak | `image` (PNG, JPEG, WebP, pierwsza klatka GIF), `smoothing` jako filtr `Linear` / `Nearest` |
| `text` | tak, bez obrysu i cienia | `glyphon` (D10) |
| `video` | nie, etap 8 | pusto, bez `source.error` (D9) |
| `camera`, `screen` | nie, etap 8 | pusto, bez `source.error` |
| `animation` | nie, etap 8 (krok G) | wideo jak `video`, GIF / WebP / APNG jako pierwsza klatka, jak Pixi |
| `overlay`, `browser` | nie | pusto, `source.error` `unsupported` raz |
| `audioVisual` | nie rysuje się | jak w Pixi |
| nieznany typ | nie | pusto, `warn` raz (ADR-004) |

Program nie pokazuje plansz zastępczych z podpisami, jak edytor Pixi. Na antenie pusta warstwa jest lepsza niż napis „loading image”.

Efekty (`effects[]`): poza etapem, blur i maska alfa w etapie 8. Pixi ma blur i maskę alfa, więc to jedyna znana różnica z podglądem poza tekstem. Efekt jest pomijany z `warn` raz na element. Od kontraktu `1.26` rysowane są wszystkie efekty z [element-effects.md](./element-effects.md).

### D9. Wideo z pliku: etap 8

Przeniesione do etapu 8 razem z kamerami, bo to ten sam problem: obce źródło klatek z własnym zegarem, najnowsza klatka do renderu, proces lub urządzenie do pilnowania. Szkic na etap 8: jeden proces `ffmpeg` jako dekoder na źródło na scenie programu (`-re`, `-stream_loop -1`, `-ss`, `-to`, `-f rawvideo` do `pipe:1`), ten sam strażnik procesu co w encoderze, `source.error` `decode_failed` przy wyjściu.

Etap 7 przygotowuje tylko miejsce: `DrawItem` ma rodzaj zawartości „klatka zewnętrzna” z rozmiarem, którego jeszcze nic nie wypełnia.

### D10. Tekst

- `glyphon` (na `cosmic-text`), jedna `TextAtlas` na renderer.
- Fonty: Studio oferuje w polu „Font” `Arial`, `Inter` i `Roboto` (spis z kroku A). Bridge dołącza `Inter` (OFL) i `Roboto` (Apache 2.0) w `assets/fonts/` przez `include_bytes!`, z plikami licencji. `Arial` bierze z systemu przez `fontdb`, a bez niego `Arimo` (Apache 2.0, metrycznie zgodny z Arial). Potem fonty systemowe. Nieznana rodzina: `Roboto` i `warn` raz.
- Pudełko, `padding`, `textAlign`, `verticalAlign`, `backgroundColor` z `backgroundOpacity` jak `alignTextBlock` i Pixi. `wrap` łamie na szerokości pudełka, `maxLines` i `overflow: clip | ellipsis` obcinają.
- `underline` i `strikethrough` jako prostokąty pod linią bazową.
- Obrys (`strokeColor`, `strokeWidth`) i cień (`shadow`): etap 8, razem z blurem, z którego korzysta cień. W etapie 7 pomijane z `warn` raz na element. Różnice z Pixi zapisane w tym dokumencie, nie ukryte.
- Tekst rysujemy do tekstury pudełka raz na zmianę ustawień, potem rysujemy ją jak obraz (transform, krycie, mieszanie z D2).

### D11. Scena programu i `program.setScene`

- `SessionApp::program()` daje `watch::Receiver<ProgramView>`, gdzie `ProgramView { project, scene_id }`. Projekt i scena przychodzą w jednym wysłaniu, na końcu tej samej porcji efektów. Dwa osobne kanały pozwoliłyby rendererowi zobaczyć nowy dokument ze sceną starego i narysować pustą klatkę na antenie.
- Zmiana sceny to nowa `DrawList` w następnym tiku. Proces `ffmpeg`, potok i zegar pisarza się nie zmieniają. To jest FR-06.
- Przejścia (fade, slide) to etap 10. Teraz zawsze cięcie, także gdy scena ma `defaultTransitionId`.
- Test: w trakcie `live` na atrapie `ffmpeg` pięć `program.setScene`, ten sam PID, ciągłe numery klatek w atrapie, klatka po zmianie ma kolor nowej sceny.

### D12. Kontrakt 1.4

Wszystko opcjonalne, więc minor:

- `capabilities.renderer`: `{ adapter, backend, software }` albo `null`, gdy nie ma GPU ani adaptera programowego. Studio pokazuje `software: true` jako ostrzeżenie w zakładce „Pomiar”.
- `capabilities.features`: `program_preview` (D13), `asset_upload` (D7).
- `source.error`: znane `code`: `asset_missing`, `decode_failed`, `unsupported` (obok istniejącego `device_lost`). Nowe pole `assetId?`. Powrót źródła to istniejące `source.recovered`.
- `runtime.stats`: `renderFps` (`Measured<f64>`), `renderLateFrames`, `encoderSkippedFrames`. `null` bez renderu.
- `stream.start` bez renderu: `not_supported` z `details.reason = "render_unavailable"`, chyba że Bridge działa z `--test-pattern`.
- `contract.md`: opis `PUT /assets/{sha256}`, `POST /assets/missing`, `GET /program.mjpeg`, zdanie o cięciu przy `program.setScene`.

### D13. Podgląd w Studio: edytor w Pixi, monitor programu z Bridge

Rozważony wariant: przy połączonym Bridge Studio rysuje tylko puste pudełka do przesuwania, a ich wygląd dostarcza Bridge. Podgląd byłby wtedy z definicji równy programowi. Nie bierzemy go:

- **Opóźnienie przy edycji.** Przeciągnięcie to `project.update`, render, kodowanie, przesłanie i dekodowanie. W najlepszym razie 50–150 ms na ruch. Uchwyty jadą przed obrazem i edytor wydaje się „gumowy”. Narzędzia, które to robią (vMix, OBS), mają podgląd w tym samym procesie co render, bez sieci po drodze.
- **Dwa tryby i tak zostają.** Studio musi działać bez Bridge (tryb Standalone, lokalne nagranie), więc Pixi zostaje. Wariant z pudełkami dokłada trzeci tryb rysowania zamiast go usuwać.
- **Pasmo i ostrość.** Ostry podgląd w rozmiarze edytora to 1080p przy pełnym klatkażu przez loopback, czyli drugi koder wideo albo setki MB/s surowych klatek.
- **Edycja nie-programu.** Edytor pokazuje dowolną scenę, a Bridge rysuje program. Podgląd każdej edytowanej sceny to drugi render w Bridge.

Zamiast tego układ jak w sprzęcie realizatorskim: **edytor** (Pixi, natychmiastowy, także bez Bridge) i **monitor programu** (Bridge, to, co faktycznie idzie na antenę). Zgodność obu pilnują testy liczbowe z D4, a monitor pokazuje rozjazdy od razu.

Twój pomysł zostaje na poziomie źródeł, gdzie ma sens: od etapu 8 kamery i ekran otwiera Bridge, a przeglądarka często nie może otworzyć tej samej kamery naraz (Media Foundation). Wtedy edytor Pixi dostaje z Bridge podgląd pojedynczego źródła (klatki kamery jako tekstura w pudełku), a nie całej kompozycji. To samo później dla źródła `browser`.

Transport monitora:

| Droga | Za | Przeciw |
| --- | --- | --- |
| MJPEG po HTTP do `<img>` | kilkadziesiąt linii po obu stronach, dekodowanie w przeglądarce, osobno od kolejki zdarzeń | 5–10 fps przy rozsądnym CPU, większe pasmo niż H.264 |
| H.264 po WebSocket, WebCodecs w Studio | pełny klatkaż, sprzętowe dekodowanie, małe pasmo | drugi koder w Bridge, obsługa klatek kluczowych i zerwań, Safari i starsze przeglądarki |
| WebRTC | standard dla podglądu na żywo | duża zależność (`webrtc-rs`), sygnalizacja, ICE na loopbacku. Przesada lokalnie |

Wybór na etap 7: MJPEG. Monitor programu nie potrzebuje 30 fps, a koszt jest mały. Gdy pełny klatkaż okaże się potrzebny, H.264 + WebCodecs wymienia transport za tym samym panelem.

- `GET /program.mjpeg?fps=5&width=640`, `multipart/x-mixed-replace`. Studio wstawia `<img src>`. Bez dekodowania w JS i bez ruchu w kolejce zdarzeń WebSocket, która zamyka gniazdo po 64 zaległych zdarzeniach (ADR-007).
- Pomniejszenie na GPU (druga mała tekstura z tej samej klatki), JPEG na CPU (`image`, jakość 75). 640×360 przy 5 fps to pomijalny koszt.
- Strumień żyje, dopóki ktoś go czyta. Pierwszy klient budzi renderer (D5), ostatni pozwala mu zasnąć.
- `fps` 1–15, `width` 160–1280, poza zakresem obcięte.
- `Origin`: `<img>` go nie wysyła. Inna strona może więc wyświetlić podgląd, ale nie odczyta pikseli (brak CORS, kanwa skażona). Akceptujemy na maszynie operatora, zapisane w ADR-007. Gdy to przeszkadza: jednorazowy token w adresie z `bridge.hello`.

## Kroki

Każdy krok da się zmergować osobno, z zielonym CI. Szacunki zakładają jedną osobę.

### 0. Domknięcie etapu 6 (0,5 dnia)

- [x] Kamień milowy etapu 6 w przeglądarce na Windows (punkty 1–9 z `stage-6-encoder.md`). Sprawdzony 8 grudnia 2026.
- [x] Commity etapu 6 przez PR do `dev` (cherry-pick na aktualny `origin/dev`, nie merge `feature/project-session`, która dubluje historię etapów 4–5). Etap 7 zaczyna się od czystej gałęzi `feature/program-output`.

### A. Dokumenty, kontrakt 1.4, spis różnic (0,5 dnia)

- [x] `contract.md` i typy według D12, `CONTRACT_VERSION` 1.4, `just schema`, nowy schemat `asset-list.json` (`POST /assets/missing`), przykłady `source-error-asset-missing.json`, `runtime-stats-render.json`, `asset-list.json`, `bridge-hello.json` z `renderer`. Studio: `pnpm bridge:types`.
- [x] ADR-002: `csscolorparser`, `bytes`. Nowe ADR-010 (assety, D7) i ADR-011 (render i podgląd, D1, D2, D5, D6, D13). ADR-007: `/assets` i `/program.mjpeg`.
- [x] `architecture.md`: `bridge-render` z „planowanych” do tabeli, `ProgramRenderer` i `FrameBus` na schemacie sesji, zdanie o grupach (D3).
- [x] Spis z Studio: lista fontów w polu „Font”, wartości domyślne `TextSettings`, zachowanie Pixi dla `fitMode: none` i `cover` przy cropie. Wynik w sekcji „Spis z Studio”.

### B. `bridge-render`: część czysta i zgodność liczbowa (1 dzień)

- [x] `color.rs`: CSS → premultiplied (`csscolorparser`), testy hex 3/4/6/8, nazwy, `rgba()`, `hsl()`, błąd.
- [x] `order.rs`: port `buildSceneListRoots` i korzeni `planSceneSync`, sprawdzany na `groups.json`.
- [x] `geometry.rs` i `layout.rs`: port `composition-geometry.ts` (macierz kontenera Pixi, odbicie, `cropFrame`, `fitContentRect`), `DrawList` z tłem, kryciem, mieszaniem i zawartością obrazu.
- [x] Studio: `pnpm bridge:fixtures` zapisuje wzorce do `crates/bridge-render/tests/fixtures/layout/` (D4.1).
- [x] Test zgodności: każda fixtura, każda scena, tolerancja 0,01 px. **Bramka: layout zgodny z podglądem Pixi na fixturach.**

Zmiany względem planu:

- Wzorzec liczy prawdziwe Pixi, nie kopia jego matematyki. `applyPlacement` i `createTransformNode` przeszły z silnika do `infrastructure/pixi/pixi-placement.ts`. Silnik i generator (`infrastructure/pixi/bridge-layout.ts`) wołają tę samą funkcję, a narożniki są odczytane z kontenerów przez `toGlobal`. Generator leży w `infrastructure/pixi`, bo tylko tam wolno importować Pixi.
- Wzorzec trzyma narożniki pudełka i prostokąta zawartości (cztery punkty w pikselach wyjścia), UV cropu, krycie z grupą, tryb mieszania (własny, potem grupy, potem `normal`) i promień. Ukryte elementy są pominięte. Tło obrazkowe ma prostokąt `cover`.
- Rozmiar obrazu do fitu bierze `MetadataSizes` z `asset.metadata`. Renderer poda rozmiar wczytanej tekstury przez ten sam trait `MediaSizes`.
- `alignTextBlock` nie wchodzi do wzorca: wymaga pomiaru tekstu. Wyrównanie bloku sprawdzi krok H.
- Test łapie błędy: odwrócony kierunek obrotu daje przesunięcie o 167 px na `groups.json`.

### C. `bridge-render`: GPU, kształty i tła (1,5 dnia)

- [x] `gpu.rs`: adapter według D1 (DX12 / Vulkan, `WGPU_BACKEND` nadpisuje, potem adapter zapasowy), log adaptera, `RendererInfo`, `RenderError::NoAdapter`.
- [x] Cel `Rgba8Unorm`, pipeline'y per tryb mieszania (D2), `shape.wgsl` (SDF prostokąta z promieniem, elipsy i trójkąta, obrys na środku konturu, gradient liniowy i radialny do 8 stopów).
- [x] Odczyt z wyrównaniem wierszy, test na 1366×768 (wiersz 5464 B, w buforze 5632 B).
- [x] Tła `color` i `none`, `shape` ze wszystkimi wariantami.
- [x] Testy pikseli na lavapipe w `crates/bridge-render/tests/gpu.rs`. CI instaluje `mesa-vulkan-drivers` i ustawia `BRIDGE_REQUIRE_GPU=1`, żeby brak adaptera był błędem, a nie pominięciem. `just test-win` na WARP.
- [x] Zależności przez `cargo deny`: `wgpu`, `bytemuck`, `csscolorparser`, `pollster`.

Zmiany względem planu:

- Zamiast snapshotów PNG są sondy pojedynczych pikseli z wartościami policzonymi ręcznie (kolor, mieszanie, krycie, grupa, krawędzie kształtów). Nie zależą od wygładzania danego adaptera, nie trzeba trzymać plików binarnych ani crate `image` w tym kroku.
- Odczyt jest na razie synchroniczny, jeden bufor. Pierścień 3 buforów wchodzi w kroku E razem z pętlą, bo dopiero tam jest co nakładać.
- `quad.wgsl` (tekstury) i `image` przechodzą do kroku G, gdzie są pierwsze tekstury.
- Rozmiar klatki to profil wyjścia zaokrąglony do parzystych boków (`frame_size`), bo `yuv420p` tego wymaga.
- Testy GPU przeszły też na Windows (DX12, binarka z `cargo xwin` uruchomiona z WSL). Tam wyszło, że `fwidth` daje na skosach dwa razy miększą krawędź niż na lavapipe; wygładzanie liczy teraz długość gradientu. Fixtura jest wkompilowana (`include_str!`), więc binarka testów działa poza WSL.

### D. Sesja: scena programu na zewnątrz (0,25 dnia)

- [x] `SessionApp::program()` według D11, test przez WebSocket: `session.load`, `program.setScene`, `project.update` usuwający scenę programu.

### E. Pętla programu i `FrameBus` (1 dzień) ✅

- [x] `program.rs`: wątek `program-output`, zegar z `Rate` (`start + frame_time(n)`), budzenie i usypianie według konsumentów (D5).
- [x] `FrameBus` i licznik konsumentów (`FrameSubscription` jako uchwyt RAII, `Condvar` budzi wątek).
- [x] Pierścień 3 buforów odczytu w `Compositor::submit`, `flush` czeka na wszystkie.
- [x] Liczby: `renderFps`, `renderLateFrames` w samplerze `runtime.stats` (na razie `None`, bo `main.rs` wpina renderer w kroku F).
- [x] Testy na lavapipe i DX12: 30 klatek w 1 s (27–33), zmiana sceny najpóźniej 4 klatki później, brak konsumenta = brak klatek, bez projektu nic nie rysuje.

Zmiany względem planu:

- `Rate` przeszedł z `bridge-encoder` do `bridge-project` (`bridge_encoder::Rate` zostaje jako reeksport), bo potrzebują go encoder i renderer, a żaden nie powinien zależeć od drugiego tylko dla zegara. Doszły `frame_time` i `frame_at`.
- `DrawList` jest liczony w każdym tiku zamiast po zmianie rewizji. To mikrosekundy, a pożyczanie z dokumentu między tikami komplikowało kod. Wrócimy do tego, jeśli profil pokaże koszt.
- `Frame` ma `seq` (numer tiku), bez `pts`: o czasie decyduje zegar pisarza (D6).
- Gdy ostatni konsument odchodzi, renderer czyści szynę (`None`), żeby nowy konsument nie dostał starej klatki. Po przebudzeniu zegar startuje od nowa, więc sen nie liczy się jako spóźnione klatki.
- `bridge-render` zależy od `bridge-session` (typ `ProgramView`). Sesja nie zależy od renderera.

### F. Encoder: surowe klatki na stdin (1 dzień) ✅

- [x] `Input::RawPipe` w `args.rs` według D6, snapshot argumentów obok istniejących. `anullsrc` zamiast `sine`.
- [x] Pisarz w `process.rs`: zegar, powtórzenie ostatniej klatki (czarna przed pierwszą), pomijanie przy pełnym potoku, `encoderSkippedFrames` w `Telemetry`. Zatrzymanie przez zamknięcie stdin.
- [x] Atrapa `fake-ffmpeg`: przy `-i pipe:0` czyta `W*H*4` bajtów na klatkę, raportuje je jako `frame=`, kończy się na EOF. Scenariusz `slowread` do testu pomijania.
- [x] Wpięcie w `main.rs`: GPU otwierane przy starcie, `capabilities.renderer`, renderer na `ProgramView` sesji, `FfmpegOutput` dostaje `FrameBus`. `--test-pattern` (i `MOONBASE_BRIDGE_TEST_PATTERN`) zostawia planszę. Bez GPU `stream.start` odpowiada `not_supported` z `render_unavailable`.
- [x] Test integracyjny przez WebSocket (`bridge-encoder/tests/session.rs`): `session.load` → `stream.start` → `live` → `program.setScene` ×5 → `stop`. Atrapa liczy co najmniej 80 % klatek zegara, PID się nie zmienia.
- [x] Pomiar 1080p30 (`publishes_program_output_at_1080p30`, `--release`, 8–30 s):

| Maszyna | Render | Encoder | `speed` | fps | Pominięte przez pisarza | Spóźnione w renderze |
| --- | --- | --- | --- | --- | --- | --- |
| WSL | llvmpipe (Vulkan) | libx264 | 1,00 | 30,1 | 0 | 2 |
| Windows | RX 9070 XT (DX12) | libx264 | 1,01 | 30,2 | 0 | 0 |
| Windows | RX 9070 XT (DX12) | h264_amf, 30 s | 0,993 | 29,8 | 0 | 0 |

  `speed` to średnia od startu, więc AMF z dłuższym startem dochodzi do 1 wolniej (0,976 po 8 s, 0,993 po 30 s). Pisarz nie pominął żadnej klatki. **Krok K nie jest potrzebny.**
- [x] **Mini kamień milowy:** kształty i kolory z projektu w VLC z MediaMTX, zmiana sceny w Studio widoczna w VLC bez przerwy. Sprawdzone na Windows 8 grudnia 2026 (RX 9070 XT, DX12).

Zmiany względem planu:

- `RawPipe` nie ma pola `format`. Dojdzie razem z krokiem K, jeśli kiedyś będzie potrzebny.
- Pisarz nie liczy pominięć przed `live`: `ffmpeg` otwiera wtedy encoder i połączenie, a zablokowany potok to czekanie, nie brak wydajności. Zegar przesuwa się zamiast pomijać, więc po starcie nie ma od razu kilkudziesięciu „pominiętych” klatek.
- Strumień ma rozmiar profilu zaokrąglony do parzystych boków, tak jak klatki. Gdy profil zmieni się w trakcie (`project.update`), strumień zachowuje rozmiar ze startu, a pisarz powtarza ostatnią pasującą klatkę i raz loguje ostrzeżenie.
- `Output::unavailable_reason` w sesji daje `details.reason` dla `not_supported`.
- Test e2e na Windows: `MOONBASE_E2E_PROBE=0` pomija `ffprobe`, bo obok jest tylko `ffmpeg.exe`.

### G. Assety: wysyłka z Studio i obrazy (1,5 dnia)

- [x] Bridge: `PUT /assets/{sha256}`, `POST /assets/missing` w `bridge-server` (strumieniowy zapis na dysk, skrót w locie, limit, `Origin`). Cache według D7. Testy: zły skrót, przekroczony limit, obce `Origin`, ten sam plik w dwóch projektach.
- [x] `bridge-project`: `AssetMetadata.sha256: Option<String>`.
- [x] Studio: `metadata.sha256` w schemacie Zod (opcjonalne), liczenie przy imporcie i przy otwarciu projektu bez skrótu, fixtury z `sha256`.
- [x] `textures.rs`: dekodowanie w wątku roboczym (nie w tiku), cache po `sha256`, zwalnianie tekstur nieużywanych przez 2 rewizje.
- [x] Tło `image`, element `image` z fit, cropem, promieniem i `smoothing`.
- [x] `source.error` `asset_missing` i `source.recovered` (D7).
- [x] Studio: port `BridgeAssetUploader` w `ports/`, adapter `fetch` w `infrastructure/bridge/`. Przy imporcie (gdy Bridge jest połączony), po `session.load` i po `project.update` z nowym skrótem: `POST /assets/missing`, wysyłka braków po kolei. Stan wysyłki w `bridge-connection.store` (ile zostało), wskaźnik w zakładce „Pomiar”. Testy funkcji porównania w `application/`.
- [x] Testy pikseli z obrazami (`tests/pictures.rs`) zamiast snapshotów PNG, tak jak w kroku C.

Zmiany względem planu (część Bridge):

- `AssetStore` leży w `bridge-server`. Renderer dostaje tylko katalog i licznik przybyć (`AssetDir`), więc `bridge-render` nie zależy od serwera.
- Katalog: `%LOCALAPPDATA%\\Moonbase\\Bridge\\assets` na Windows, `~/.local/share/moonbase/bridge/assets` na Linuksie, flaga `--asset-dir` / `MOONBASE_BRIDGE_ASSET_DIR`. Bez katalogu nie ma cechy `asset_upload`.
- Wysyłka idzie do `tmp/` i dopiero po zgodnym skrócie jest przenoszona na miejsce, więc renderer nie zobaczy połowy pliku. Sprzątanie przy starcie usuwa też porzucone wysyłki.
- Formaty: PNG, JPEG, WebP, GIF (pierwsza klatka), BMP. SVG i AVIF to `decode_failed`. Obraz większy niż limit GPU jest zmniejszany przy dekodowaniu.
- Tło obrazkowe nie ma `sourceId`, więc jego brak tylko trafia do logu. Studio i tak wysyła wszystkie skróty z dokumentu.
- `unsupported` raz na źródło dla `browser` i `animation`. `overlay` nie ma źródła, więc bez zdarzenia.
- Zdarzenia źródeł idą tylko wtedy, gdy renderer rysuje (transmisja albo podgląd). Studio nie czeka na nie z wysyłką.

Zmiany względem planu (część Studio):

- Wysyłka nie jest przypięta do odpowiedzi na `session.load` / `project.update`. `useBridgeAssetUpload` patrzy na zbiór skrótów w dokumencie i na otwarte zgłoszenia `asset_missing`: zmiana któregokolwiek, a także nowe połączenie, uruchamia jedno przejście (`POST /assets/missing`, potem `PUT` po kolei). Plik może więc dojść przed dokumentem albo po nim, Bridge i tak rysuje go po przybyciu.
- Stan połączenia trzyma otwarte `source.error` według `sourceId` (`source.recovered` je zdejmuje). To jest też miejsce na późniejsze pokazywanie błędów źródeł.
- Skrót liczy się przy imporcie obrazu i dźwięku. Projekt otwarty z katalogu albo kopia robocza bez skrótów dostaje je przy otwarciu. Kopia robocza zmieniona w ten sposób nie oferuje zapisanej rewizji Bridge, bo to już inny dokument.
- Fixtury mają zastępczy `sha256` (kody znaków nazwy w hex), bo pliki w nich nie istnieją.
- Wskaźnik w „Pomiarze”: wiersz „Pliki dla Bridge” (zostało / nie wysłano / wszystkie na miejscu). Nieudane przejście nie jest powtarzane samo, następne wywołuje kolejna zmiana albo ponowne połączenie.

### H. Tekst (1–1,5 dnia)

- [x] `text.rs` według D10, fonty z kroku A w `assets/fonts/` z plikami licencji, `cargo deny` na `glyphon`.
- [x] Testy: pudełko i wyrównanie zgodne z `*.layout.json`, łamanie i `maxLines` na przypadkach tabelarycznych, snapshot PNG z kilkoma wariantami.
- [x] Studio: `Inter` i `Roboto` ładowane z tych samych plików co w Bridge (`@nuxt/fonts`, lokalnie), żeby podgląd nie zależał od fontów systemu (spis z kroku A).
- [x] Spis różnic z Pixi (obrys i cień do etapu 8, kerning) w tym dokumencie.

Zmiany względem planu:

- Sondy pikseli zamiast snapshotów PNG, tak jak w krokach C i G: krawędź glifu na DX12 nie jest taka jak na lavapipe. Sprawdzane jest miejsce atramentu, tło, wyrównanie do prawej i dołu, podkreślenie oraz krycie grupy.
- `alignTextBlock` jest w Bridge i zgadza się z wektorem Studio (prawy dół, pudełko 300×100, blok 100×40, padding 8 → 192, 52). Pudełka tekstu w `*.layout.json` bez zmian: wyrównanie bloku nie wchodzi do fixtury, bo szerokość linii liczy cosmic-text.
- Tło, podkreślenie i przekreślenie to prostokąty rysowane naszym mieszaniem wokół glifów, nie własne glify glyphonu. Atlas nie mieści tła całego kadru, a przekreślenie ma leżeć na glifach.
- Aktualne pliki Google Fonts dla Inter, Roboto i Arimo są na OFL, nie na Apache 2.0. Font zmienny przekracza limit 500 KB z hooka, więc w repozytorium są cztery instancje statyczne (400, 700, kursywa, kursywa pogrubiona). Rodzina w tablicy nazw zostaje `Inter`, `Roboto` i `Arimo`. Inna waga dostaje najbliższy z tych krojów.
- `letterSpacing` w Studio jest w pikselach, a cosmic-text liczy je w em. Bridge dzieli przez `fontSize`.
- `@nuxt/fonts` 0.13 bierze te pliki po nazwie (`inter.ttf`, `inter-bold.ttf`, `inter-italic.ttf`, `inter-bold-italic.ttf` i tak samo Roboto).

Różnice z podglądem Pixi, świadome:

- Obrys i cień tekstu dochodzą w etapie 8, razem z blurem. W etapie 7 są pomijane, z jednym `warn` na element.
- Łamanie wierszy i kerning pochodzą z cosmic-text i nie zgadzają się z przeglądarką co do piksela. Test liczbowy pilnuje pudełka i `alignTextBlock`, nie kształtu glifów.
- Podkreślenie i przekreślenie używają ascentu linii z cosmic-text, więc mogą siedzieć o piksel obok kreski Pixi.
- Efekty elementu (`effects[]`) nadal nie są rysowane.

### J. Monitor programu w Studio (1 dzień)

- [x] Bridge: `GET /program.mjpeg` według D13, pomniejszenie na GPU, JPEG w zadaniu `spawn_blocking`. Test: dwie klatki z granicą `multipart`, budzenie renderera.
- [x] Studio: monitor „Program” obok edytora, mały i zawsze widoczny jak monitor PGM w mikserze (miejsce do ustalenia w UI: prawy panel albo pasek nad kanwą). Ramka w kolorze „na antenie” przy `live`. `<img>` tylko przy `features` z `program_preview` i sesji `ready` / `running`. Bez Bridge monitora nie ma. Pauza strumienia, gdy panel jest schowany albo karta w tle (`visibilitychange`).
- [x] Studio: `capabilities.renderer.software` jako ostrzeżenie.

Zmiany względem planu:

- Monitor stoi w pasku nad kanwą edytora, wyrównany do prawej, szerokość 320 px. Ramka jest czerwona, gdy RTMP jest w `live`.
- GPU zmniejsza do najszerszego otwartego klienta. Węższy klient jest jeszcze raz zmniejszany przy kodowaniu JPEG (jakość 75), bo to już mała klatka.
- Odczyt podglądu jest o jedną klatkę za programem i nie czeka na GPU w tiku, tak jak odczyt pełnej klatki.

### K. Konwersja `yuv420p` na GPU (0,5–1 dnia, tylko gdy F pokazał `speed` < 1) — niepotrzebna, pomiar w F

- [ ] Shader obliczeniowy RGBA → Y, U, V (BT.709, zakres ograniczony), odczyt trzech płaszczyzn.
- [ ] `RawPipe { format: Yuv420p }`, `-pix_fmt yuv420p` na wejściu, `-colorspace bt709 -color_range tv` na wyjściu.
- [ ] Test: plansza kolorów, `ffprobe` i porównanie wartości Y z referencją ± 2.

Litery I i L są wolne: wideo z pliku oraz blur z cieniem i obrysem tekstu przeszły do etapu 8.

### M. Kamień milowy i domknięcie (0,5–1 dnia)

- [x] `just e2e-rtmp` z `RawPipe`: `ffprobe` widzi rozdzielczość i klatkaż `outputProfile`, kolor piksela w środku klatki z projektu `backgrounds.json` ± tolerancja (`ffmpeg -frames:v 1` z RTMP). Na lavapipe, 8 grudnia 2026: 1920×1080, `30/1`, środek `#1e293b` w tolerancji 16.
- [x] Sprawdzenie na Windows według listy niżej (8 grudnia 2026, punkty 1–9).
- [x] `plan.md`: punkty etapu 7 odhaczone, sekcja „Stan” w tym dokumencie.

## Kamień milowy

Bridge na Windows (`just run-win`) z `ffmpeg.exe`, MediaMTX w WSL, Studio w przeglądarce na hoście, VLC na Windows.

1. Log Bridge: adapter GPU (D3D12, nazwa karty, `software: false`). Studio nie pokazuje ostrzeżenia.
2. Projekt z tłem obrazkowym, kształtami (gradient, zaokrąglenie, obrót, odbicie), obrazem z cropem i `cover`, tekstem w dwóch wyrównaniach, grupą z kryciem. Obrazy dochodzą do Bridge same, licznik wysyłki spada do zera. Obraz dodany w trakcie sesji trafia do Bridge przy imporcie.
3. Monitor „Program” obok edytora: ta sama kompozycja. Zrzut nagrania z Studio i klatka z `ffmpeg -frames:v 1` z RTMP nałożone na siebie: przesunięcie najwyżej 1 px, poza tekstem.
4. Stream → `live`. VLC pokazuje program, nie planszę. `runtime.stats`: `renderFps` i `fps` bliskie docelowemu, `speed` ≈ 1,0x.
5. „Na program” na innej scenie pięć razy w ciągu minuty: VLC zmienia obraz bez przerwy, `ffmpeg.exe` ma ten sam PID.
6. Edycja w trakcie `live` (przesunięcie elementu, zmiana koloru): VLC pokazuje zmianę w ciągu sekundy.
7. Usunięcie pliku obrazu z cache Bridge i ponowne `session.load`: `source.error` `asset_missing`, reszta sceny rysuje się, Studio wysyła plik jeszcze raz i obraz wraca.
8. 30 minut `live` 1080p30: brak narastającego opóźnienia (zegar na ekranie w VLC vs zegar systemowy), pamięć Bridge płaska.
9. Projekt z wideo, kamerą i tekstem z obrysem: te elementy są puste albo bez obrysu, Bridge loguje `warn` raz, transmisja działa.

## Poza etapem

- Kamery i ekran (etap 8). Ich elementy są puste na programie.
- Wideo z pliku, blur, maska alfa, obrys i cień tekstu (etap 8).
- Podgląd pojedynczych źródeł z Bridge w edytorze Pixi (etap 8, D13).
- Miks programu i dźwięk z plików wideo (etap 9). Do tego czasu `anullsrc`.
- Przejścia między scenami (etap 10). Teraz zawsze cięcie.
- Źródło `browser` renderowane w Bridge (CEF / WebView2, plan.md punkt 10).
- Pozostałe efekty (chroma key, korekcja koloru, cień i obrys elementu).
- `animation` (etap 8, krok G), `overlay`.
- Assety jako ścieżka na dysku Bridge (D7, droga A).
- Adaptacja scen przy zmianie `outputProfile` (Studio jej też nie ma).
- Automatyczny zrzut Pixi do testów pikselowych (Playwright).
- Limit rozmiaru cache assetów.

## Otwarte pytania

- **Skrót dużych plików w przeglądarce.** `crypto.subtle.digest` nie liczy strumieniowo. Dla wideo powyżej ~200 MB potrzebny jest skrót przyrostowy w JS (np. `hash-wasm`) albo w workerze. Do sprawdzenia w kroku G na pliku 1 GB.
- **Pasmo potoku na Windows.** Czy RGBA 1080p30 mieści się bez spadku `speed`. Pomiar w F decyduje o K.
- **Adapter programowy.** WARP przy 1080p30 z kilkoma obrazami i tekstem może nie zdążyć. Wtedy `software: true` jest ostrzeżeniem, a nie blokadą. Do ustalenia, czy stream w ogóle dopuścić.
- **Podgląd bez `Origin`.** D13 przyjmuje, że inna strona może wyświetlić podgląd. Jeśli to za dużo, token w adresie.

## Zadania w Linearze

| Zadanie | Repo | Kroki | Zależy od |
| --- | --- | --- | --- |
| Domknięcie etapu 6 | Bridge, Studio | 0 | — |
| Kontrakt 1.4 i dokumenty etapu 7 | Bridge, Studio (typy) | A | 0 |
| Layout i zgodność z Pixi na fixturach | Bridge, Studio (fixtury) | B | A |
| `bridge-render`: GPU, kształty, tła | Bridge | C | B |
| Scena programu w `watch` | Bridge | D | — |
| Pętla programu i `FrameBus` | Bridge | E | C, D |
| Surowe klatki do `ffmpeg` (FR-06) | Bridge | F | E |
| Wysyłka assetów i obrazy | Bridge, Studio | G | C |
| Tekst bez obrysu i cienia | Bridge | H | C |
| Monitor programu w Studio | Bridge, Studio | J | E |
| Konwersja `yuv420p` | Bridge | K | F (pomiar) |
| Kamień milowy i e2e | Bridge, Studio | M | F, G, H, J |

B idzie równolegle z D. G, H i J idą równolegle po C i E. Łącznie ok. 9 dni pracy jednej osoby bez K. Harmonogramu nie przycinamy z góry: przegląd postępu w poniedziałek 7 grudnia 2026, wtedy decyzja, co dalej z terminem.
