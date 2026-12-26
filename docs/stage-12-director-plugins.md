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
| T | wszystko | Próba całości na Linuksie w WSL: Bridge, Studio, paczka | |
| X | symulacja | Nagranie podcastu na wolnej licencji jako kamery i mikrofony, folder z projektem i instrukcją | |

## Sprawdzone / nie sprawdzone

Stan części Bridge na 27 grudnia 2026.

Sprawdzone na Linuksie w WSL:

- `just lint` i `just test` przechodzą.
- Testy gospodarza (`crates/bridge-director/tests/host.rs`) uruchamiają prawdziwy proces: powitanie, komunikaty, poziomy, cięcie, każda odmowa, wybór operatora, zapowiedź i jej anulowanie, cisza, wyjście i śmieci na wyjściu, restart, zmiana wtyczki, wtyczka która nie czyta.
- Próba z paczką `moonbase-podcast` 0.1.0 i z przykładem w Pythonie przez gospodarza i prawdziwą sesję: powitanie, stan `running`, oceny i sygnały w `director.state`, cięcia, klatki przez HTTP, czyste zatrzymanie. Poziomy i obraz były sztuczne.
- Kompilacja i clippy dla Windows (`just build-win`, `just lint-win`).

Nie sprawdzone:

- Nic nie zostało uruchomione na Windows: ani start wtyczki, ani obiekt zadania (job object), ani `run.cmd`.
- Gospodarz w uruchomionym programie Bridge: w tym WSL nie ma PipeWire, a bez dźwięku Bridge nie ogłasza realizatora.
- Klatki z prawdziwych kamer (ścieżka przez renderer i `director_frames.rs` ma testy jednostkowe, bez próby z urządzeniem). Obsługiwane są klatki w pamięci procesora (tak przychodzą kamery USB); klatka, która została na karcie graficznej, dałaby `204`.
- Studio razem z tym Bridge.
- Pakiety wydania i instalatory.

## Kolejność wydań

Najpierw Bridge z `director_plugins`, potem Studio, które go potrzebuje. Studio 1.25 z nowym Bridge działa, tylko bez realizatora. Nowe Studio ze starym Bridge: karta „Realizator” mówi, że Bridge jest za stary.

## Czeka na decyzję właściciela

Lista rośnie w trakcie prac; każdy wpis ma przyjęte założenie, na którym praca idzie dalej.

| Sprawa | Przyjęte założenie |
| --- | --- |
| Numer kontraktu | 1.27, po scaleniu efektów (1.26) |
| Repozytorium paczki na GitHubie | Tylko lokalne, bez wysyłania |
| Surowy dźwięk dla wtyczek | Poza API 1; wtyczka dostaje poziomy |
| Wybrana wtyczka | Zapisana w dokumencie projektu, nie w Bridge |
| Stare projekty (format 5) | Migracja do formatu 6 przenosi ustawienia do `moonbase.podcast` |
| Praca dyplomowa | Opis realizatora w `moonbase-pks` wymaga zmiany po scaleniu; nie ruszone |
