# Etap 12: realizator jako wtyczka

Decyzja: [ADR-025](./decisions.md). Standard: [director-plugins.md](./director-plugins.md). Gałąź `feature/director-plugins` w Bridge i w Studio. Paczka podcastowa: osobne repozytorium `moonbase-director-podcast`.

Ustalenia właściciela z 26 grudnia 2026: Bridge jest gospodarzem i niczego nie ocenia; wtyczka to jeden program z zestawem narzędzi; działa jedna naraz; Bridge niczego nie pobiera; ustawienia wtyczki to pola z manifestu; o tym, co i kiedy wchodzi, decyduje wtyczka; Bridge zostawia trzy bezpieczniki (operator wygrywa, tylko udostępnione sceny, cisza wtyczki wyłącza automat).

## Części

| Część | Gdzie | Co | Stan |
| --- | --- | --- | --- |
| A | Bridge | Standard, ADR, plan | zrobione |
| B1 | Bridge | Kontrakt 1.27: typy, schematy, przykłady; format 6 w `bridge-project`; manifest i jego sprawdzanie | zrobione |
| B2 | Bridge | Gospodarz: folder, proces, protokół, bezpieczniki, `director.state` z `next`; punkt HTTP z klatkami; usunięcie analiz, reguł, `bridge-faces` i pakietu `face` | zrobione |
| B3 | Bridge | Testy z udawaną wtyczką (program testowy), przykładowa wtyczka w Pythonie, dokumenty, uwagi licencyjne | zrobione |
| S1 | Studio | Typy 1.27, format 6 z migracją, stan wtyczek w sklepie | |
| S2 | Studio | Karta „Realizator”: lista wtyczek, wybór, formularz z manifestu; tablica: zapowiedź z odliczaniem i anulowaniem, nazwy narzędzi, sygnałów i powodów z manifestu | |
| P1 | paczka | Protokół, narzędzia: mówca, ujęcie, priorytet, zasłonięcie, twarz; decyzja z zapowiedzią | |
| P2 | paczka | Budowanie paczki dla Windows i Linuksa, dokument `docs/jak-to-dziala.md` | |
| T | wszystko | Próba całości na Linuksie w WSL: Bridge, Studio, paczka | Bridge z paczką na symulacji: zrobione (niżej). Ze Studio: nie |
| X | symulacja | Nagranie podcastu na wolnej licencji jako kamery i mikrofony, folder z projektem i instrukcją | Bridge: `--simulate-studio` i `just simulation-check` zrobione ([simulation.md](./simulation.md)). Nagranie (AMI IS1009a) leży poza repozytorium. Projekt dla Studio: osobno |

## Sprawdzone / nie sprawdzone

Stan części Bridge na 27 grudnia 2026.

Sprawdzone na Linuksie w WSL:

- `just lint` i `just test` przechodzą.
- Testy gospodarza (`crates/bridge-director/tests/host.rs`) uruchamiają prawdziwy proces: powitanie, komunikaty, poziomy, cięcie, każda odmowa, wybór operatora, zapowiedź i jej anulowanie, cisza, wyjście i śmieci na wyjściu, restart, zmiana wtyczki, wtyczka która nie czyta.
- Próba z paczką `moonbase-podcast` 0.1.0 i z przykładem w Pythonie przez gospodarza i prawdziwą sesję: powitanie, stan `running`, oceny i sygnały w `director.state`, cięcia, klatki przez HTTP, czyste zatrzymanie. Poziomy i obraz były sztuczne.
- Kompilacja i clippy dla Windows (`just build-win`, `just lint-win`).

Nie sprawdzone:

- Na Windows (niżej) nie: kliknięcie w Studio, zakończenie z ikony w zasobniku, pakiet i instalator, prawdziwe kamery i mikrofony, praca dłuższa niż 3 minuty.
- Gospodarz z prawdziwymi urządzeniami w uruchomionym programie Bridge: w tym WSL nie ma PipeWire. Z symulacją działa (niżej).
- Klatki z prawdziwych kamer (ścieżka przez renderer i `director_frames.rs` ma testy jednostkowe, bez próby z urządzeniem). Obsługiwane są klatki w pamięci procesora (tak przychodzą kamery USB); klatka, która została na karcie graficznej, dałaby `204`.
- Studio razem z tym Bridge.
- Pakiety wydania i instalatory.

## Próba na symulacji

27 grudnia 2026, Linux w WSL (16 wątków, bez karty graficznej, Program rysowany przez lavapipe w 1920x1080), prawdziwy Bridge, paczka `moonbase-podcast` 0.1.0, nagranie 3 minuty, 7 kamer i 4 mikrofony, `just simulation-check`.

Sprawdzone:

- Bridge ogłasza `director`, wtyczka się uruchamia, `director.setMode auto` działa, sesja w stanie `ready` z `--simulate-output`.
- Klatki przez `/director/cameras` przychodzą i się zmieniają (mediana wieku 27 ms, najwyżej 51 ms).
- Obraz i dźwięk: kamery między sobą 0 ms (dokładność jednej klatki), poziomy dźwięku 30 ms po obrazie.
- Gdy wyraźnie dominuje jeden mikrofon, Program pokazuje tę osobę przez 94 % czasu przy ustawieniach domyślnych, ale zbliżeniem tylko przez 30 %: ogólne ujęcie na cztery osoby jest na Programie 107 ze 180 s. Z progiem mowy `speaker.thresholdDb` = -30 (zamiast -40): 91 %, w tym zbliżenie 54 %.
- Ani jednego cięcia `face_missing` i `camera_occluded`.

Znalezione i niezmienione:

- Kamer jest 7, a wtyczka dostaje obraz najwyżej z 6 (granica ze standardu). `ogolna-3` bywa na Programie, choć wtyczka jej nie widzi.
- Domyślny próg mowy jest dla tego nagrania za niski: przesłuch w mikrofonach sięga powyżej -40 dB. To przypuszczenie z porównania dwóch przebiegów, nie z kodu paczki.

Nie sprawdzone: Studio razem z tą próbą, Windows, praca dłuższa niż kilka minut (pętla nagrania zawinęła się tylko w testach), transmisja i nagrywanie w tym czasie.

## Dźwięk mikrofonów dla wtyczki

27 grudnia 2026, Linux w WSL, Bridge w wersji release, `--simulate-studio` z paczką `ami-IS1009a-3min`, testowa wtyczka czytająca 4 mikrofony 10 razy na sekundę przez około 68 s w 16 kHz. Zasady są w `director-plugins.md`, rozdział „Microphone sound”.

Sprawdzone:

- Numery próbek są ciągłe: po 680 zapytań na mikrofon, żadnej dziury.
- Zapisany dźwięk zgadza się z plikami paczki: korelacja 0,991–0,995, to samo przesunięcie dla wszystkich czterech mikrofonów i stałe przez całe nagranie.
- Poziom: strumień mono jest o 3,0 dB głośniejszy niż `levels` tego samego kanału (mediana 2,99–3,01 dB w oknach miksera).
- Procesor: proces Bridge około 4,6 % jednego rdzenia z wtyczką czytającą dźwięk i około 2,5 % z taką samą wtyczką bez dźwięku.
- Paczka `moonbase-podcast` 0.2.1 nie prosi o dźwięk: dostaje `audioUrl: null`, a Bridge zużywa tyle co przed zmianą (2,8–2,9 %).
- Nagrywanie programu w tym czasie: 0 ms dołożonej ciszy i 0 ms wyrzuconych próbek.

Nie sprawdzone: Windows w działaniu (kompiluje się), prawdziwe mikrofony i PipeWire, 48 kHz w działającym programie (testy jednostkowe), praca dłuższa niż kilka minut, transkrypcja na tym strumieniu.

## Próba na Windows

27 grudnia 2026, Windows 11 uruchamiany z WSL (Ryzen 7 5700X, Radeon RX 9070 XT, Program rysowany na karcie przez dx12), prawdziwy Bridge zbudowany z WSL, paczka `moonbase-podcast` 0.2.0, to samo nagranie 3 minuty. Drugi Bridge z własnym portem i folderami; zainstalowany nie był uruchomiony.

Sprawdzone:

- `/health` zgłasza kontrakt 1.27; są funkcje `director`, `director_plugins`, `simulated_studio`, urządzenia `sim:*`, wtyczka dochodzi do `running`, wykrywanie twarzy działa, obraz kamer przez HTTP przychodzi (mediana wieku 28 ms, najwyżej 51 ms), dźwięk 30 ms po obrazie.
- `tools/simulation-check.mjs`, dwa przebiegi po 180 s: 17 i 19 cięć, mediana ujęcia 7,7 i 5,4 s, najkrótsze 3,0 s; osoba, której mikrofon dominuje, jest na Programie przez 79 i 81 % czasu (87 i 89 % z opóźnieniem 2 s). Linux z tą samą paczką: 19 cięć, 5,4 s, 82 % (90 %). Różnica między przebiegami na Windows jest więc taka jak między systemami.
- Procesor (100 % to jeden wątek): Bridge 54–65 %, dekodery ffmpeg ok. 60 %, wtyczka 11–14 %.
- Zabity proces wtyczki: po ok. 0,1 s `failed` z kodem `exited` i tryb ręczny; `director.plugins.restart` przywraca. Zmiana wtyczki na brak i z powrotem. Zepsuty manifest jest na liście z błędem.
- `taskkill /F` na Bridge: po 3 s nie ma wtyczki ani ffmpeg, także przy przykładzie w Pythonie (`cmd.exe` i `python.exe` pod `run.cmd`).
- Ctrl+C (wersja debug z konsolą): Bridge, wtyczka i jej procesy kończą się same.
- Folder wtyczek ze spacjami i polskimi literami w nazwach. `director.plugins.openFolder` otworzył Eksplorator na tym folderze.
- Testy `bridge-director` (w tym gospodarz z prawdziwym procesem) i test `simulated_studio` jako programy Windows. Ten drugi przechodzi z dysku Windows, a z `\\wsl.localhost` nie (za wolny odczyt).

Paczka 0.2.1 (ten sam dzień, po jednym przebiegu): na nagraniu z zakłóceniami (`ami-IS1009a-3min-zaklocenia`) `camera_occluded` po ok. 2 s od zasłonięcia dłonią i od czarnego obrazu, `face_missing` po 3–4 s od przycięcia bez twarzy i od ściany, kadr z samym regałem oznaczony bez twarzy i ominięty, stop-klatka bez reakcji. Program schodził na ujęcie ogólne. Na czystym nagraniu żadnego z tych powodów.

Znalezione i poprawione: dane wtyczek trafiały do `%LOCALAPPDATA%` także przy `--modules-dir`; narzędzie próby nie działało na Windows i psuło polskie nazwy przy kopiowaniu.

## Kolejność wydań

Najpierw Bridge z `director_plugins`, potem Studio, które go potrzebuje. Studio 1.25 z nowym Bridge działa, tylko bez realizatora. Nowe Studio ze starym Bridge: karta „Realizator” mówi, że Bridge jest za stary.

## Czeka na decyzję właściciela

Lista rośnie w trakcie prac; każdy wpis ma przyjęte założenie, na którym praca idzie dalej.

| Sprawa | Przyjęte założenie |
| --- | --- |
| Numer kontraktu | 1.27, po scaleniu efektów (1.26) |
| Repozytorium paczki na GitHubie | Tylko lokalne, bez wysyłania |
| Surowy dźwięk dla wtyczek | Opcjonalne wejście w API 1 (`inputs.audio`, 16000 albo 48000 Hz), domyślnie wyłączone; zgoda właściciela z 27 grudnia 2026. Póki taka wtyczka działa, każdy program na tym komputerze może czytać mikrofony z `127.0.0.1` bez hasła, tak jak obraz z kamer |
| Wybrana wtyczka | Zapisana w dokumencie projektu, nie w Bridge |
| Stare projekty (format 5) | Migracja do formatu 6 przenosi ustawienia do `moonbase.podcast` |
| Praca dyplomowa | Opis realizatora w `moonbase-pks` wymaga zmiany po scaleniu; nie ruszone |
| Rozmowa z wtyczką | Linie JSON na standardowym wejściu i wyjściu, bez portu i tokenu |
| Limit kamer z obrazem dla wtyczki | 6, jak dotąd. Paczka symulacji ma 7 kamer, więc jedna nie jest sprawdzana |
| Automat po zmianie realizatora albo projektu | Zostaje włączony, więc nowy realizator może ciąć od razu |
| Fixtury dokumentu w Bridge | Plik formatu 6 jest napisany ręcznie. `pnpm bridge:fixtures` w Studio trzeba uruchomić przed scaleniem |
| Komunikaty błędów wtyczki i manifestu | Po angielsku, także w polskim interfejsie Studio |
| Windows | Start wtyczki, obiekt zadania, `run.cmd` i symulacja sprawdzone 27 grudnia 2026 („Próba na Windows”). Nie sprawdzone: Studio razem z tym Bridge, zasobnik, instalator, prawdziwe urządzenia, VC++ Redistributable na czystym komputerze |
| Domyślne ustawienia paczki podcastowej | Strojone na jednym nagraniu spotkania z mikrofonami nagłownymi (AMI IS1009a) |
