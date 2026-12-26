# Etap 12: realizator jako wtyczka

Decyzja: [ADR-025](./decisions.md). Standard: [director-plugins.md](./director-plugins.md). Gałąź `feature/director-plugins` w Bridge i w Studio. Paczka podcastowa: osobne repozytorium `moonbase-director-podcast`.

Ustalenia właściciela z 26 grudnia 2026: Bridge jest gospodarzem i niczego nie ocenia; wtyczka to jeden program z zestawem narzędzi; działa jedna naraz; Bridge niczego nie pobiera; ustawienia wtyczki to pola z manifestu; o tym, co i kiedy wchodzi, decyduje wtyczka; Bridge zostawia trzy bezpieczniki (operator wygrywa, tylko udostępnione sceny, cisza wtyczki wyłącza automat).

## Części

| Część | Gdzie | Co | Stan |
| --- | --- | --- | --- |
| A | Bridge | Standard, ADR, plan | zrobione |
| B1 | Bridge | Kontrakt 1.26: typy, schematy, przykłady; format 6 w `bridge-project`; manifest i jego sprawdzanie | |
| B2 | Bridge | Gospodarz: folder, proces, protokół, bezpieczniki, `director.state` z `next`; punkt HTTP z klatkami; usunięcie analiz, reguł, `bridge-faces` i pakietu `face` | |
| B3 | Bridge | Testy z udawaną wtyczką (program testowy), dokumenty, uwagi licencyjne | |
| S1 | Studio | Typy 1.26, format 6 z migracją, stan wtyczek w sklepie | |
| S2 | Studio | Karta „Realizator”: lista wtyczek, wybór, formularz z manifestu; tablica: zapowiedź z odliczaniem i anulowaniem, nazwy narzędzi, sygnałów i powodów z manifestu | |
| P1 | paczka | Protokół, narzędzia: mówca, ujęcie, priorytet, zasłonięcie, twarz; decyzja z zapowiedzią | |
| P2 | paczka | Budowanie paczki dla Windows i Linuksa, dokument `docs/jak-to-dziala.md` | |
| T | wszystko | Próba całości na Linuksie w WSL: Bridge, Studio, paczka | |
| X | symulacja | Nagranie podcastu na wolnej licencji jako kamery i mikrofony, folder z projektem i instrukcją | |

## Kolejność wydań

Najpierw Bridge z `director_plugins`, potem Studio, które go potrzebuje. Studio 1.25 z nowym Bridge działa, tylko bez realizatora. Nowe Studio ze starym Bridge: karta „Realizator” mówi, że Bridge jest za stary.

## Czeka na decyzję właściciela

Lista rośnie w trakcie prac; każdy wpis ma przyjęte założenie, na którym praca idzie dalej.

| Sprawa | Przyjęte założenie |
| --- | --- |
| Numer kontraktu | 1.26. Gałąź `bridge-efekty` też ma 1.26; kto scali się drugi, przesuwa numer |
| Repozytorium paczki na GitHubie | Tylko lokalne, bez wysyłania |
| Surowy dźwięk dla wtyczek | Poza API 1; wtyczka dostaje poziomy |
| Wybrana wtyczka | Zapisana w dokumencie projektu, nie w Bridge |
| Stare projekty (format 5) | Migracja do formatu 6 przenosi ustawienia do `moonbase.podcast` |
| Praca dyplomowa | Opis realizatora w `moonbase-pks` wymaga zmiany po scaleniu; nie ruszone |
