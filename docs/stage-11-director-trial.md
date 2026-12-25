# Etap 11: protokół próby realizatora (Windows)

**Próby jeszcze nie było (stan na 25 grudnia 2026).** „Powinno” wynika z kodu i testów na Linuksie, nie z obserwacji. Działanie realizatora opisuje [stage-11-director.md](./stage-11-director.md); tam, do sekcji „Pomiary”, trafiają wyniki. Nowe wartości domyślne to osobna zmiana, w Bridge i w Studio naraz.

## Co przygotować

- Windows 10 lub 11 x64 z WSL, trzy kamery USB (zbliżenie A, zbliżenie B, ogólna), dwa mikrofony, dwie osoby, słuchawki. Gdy kamera się nie otwiera, spróbować innego gniazda USB.
- Microsoft Visual C++ Redistributable x64 i internet (pakiet twarzy, około 84 MB).
- Nowy projekt albo osobny profil przeglądarki. Studio zapisuje format 5, a starsze Studio na tym samym adresie takiego projektu nie otworzy.
- Bridge: `just run-win` (zamyka każdy Bridge na komputerze). Log: `just logs-win`. Studio: `pnpm dev` na porcie 3000. Transmisja: `just rtmp-up` i `rtmp://<WSL_IP>:1935/live` ([rtmp-dev.md](./rtmp-dev.md)).

Projekt:

1. Trzy źródła kamer i dwa kanały mikrofonów w mikserze.
2. Sceny „Osoba A” (kamera A), „Osoba B” (kamera B), „Ogólne” i „Przerwa” (plansza bez kamer).
3. W widoku Studio dwie osoby, trzy kamery (zbliżenie, zbliżenie, ogólne, równy priorytet) i dwa mikrofony przypisane do osób. Sprawdzić „Patrzy na”: od tego zależą oceny.
4. „Osoba A”, „Osoba B” i „Ogólne” dostępne dla realizatora, „Przerwa” nie.
5. Ustawienia realizatora domyślne, pakiet „Wykrywanie twarzy” pobrany.
6. Zapisać z mierników: szum w ciszy, mowę każdej osoby i przesłuch do drugiego mikrofonu. Szum ma być pod progiem mowy (−40 dB), mowa nad nim.

## Scenariusze

Przed każdym: Program na „Ogólne”, tryb Automat (Bridge zawsze zaczyna w trybie ręcznym), nagrywanie Programu włączone.

| Nr | Co robić | Powinno |
| --- | --- | --- |
| S1 | A mówi 15 s, cisza 2–3 s, B mówi 15 s | Program na „Osoba A” w ułamku sekundy (gdy minęły 3 s od ostatniej zmiany). W ciszy „Ogólne”, potem „Osoba B” |
| S2 | Wymiana zdań co 2–4 s przez 60 s | Cięcia nie częściej niż co 3 s, przez „Ogólne”, gdy obie osoby liczą się jako mówiące |
| S3 | A mówi głośno przy mikrofonie B; potem z dala od niego | Przesłuch słabszy o ponad 12 dB: „Osoba A”. Silniejszy: „Ogólne” |
| S4 | Cisza 20 s po rozmowie | „Ogólne” po około 1 s, najpóźniej 3 s od ostatniej zmiany, potem żadnych cięć |
| S5 | A mówi, wyciszyć jej kanał na 10 s | Po 1 s A przestaje być mówcą i Program idzie na „Ogólne”; po włączeniu wraca |
| S6 | Oboje mówią naraz 15 s | „Ogólne”, bez skoków |
| S7 | Zasłonić kamerę A na 5 s: dłoń, kapturek, kartka. Osobno: gładka ściana, szybki ruch dłoni, zgaszone światło | Po około 1 s „Zasłonięta” i zejście ze sceny, po odsłonięciu około 2 s do „Obraz OK”. Krótki ruch bez alarmu |
| S8 | A mówi odwrócona plecami, potem poza kadrem. Osobno: okulary, profil, słabe światło, plakat z twarzą | „Brak twarzy” po około 2 s i zejście na „Ogólne”, powrót po około 0,5 s |
| S9 | W Automacie wybrać scenę „Osoba B”, potem „Przerwa”, potem „Wróć do automatu” i „Wstrzymaj automat” | Scena realizatora zostawia automat, scena spoza niego go wstrzymuje (tabela „Wybór operatora w trybie Automat”) |
| S10 | Usunąć pakiet twarzy przy zatrzymanym Bridge; odłączyć sieć w czasie pobierania; przejść S1–S9 w czasie transmisji | Bez pakietu realizator działa na dźwięku i zasłonięciu. Błąd sieci daje „Pobierz ponownie”. Obraz transmisji bez przerw |
| S11 | Po 5 minut z transmisją: ręcznie, Automat bez twarzy, Automat z twarzami | Zapisać obciążenie (tabela B) |
| S12 | 30 minut swobodnej rozmowy z transmisją i nagraniem | Główny pomiar. W logu brak `the director failed` |

Jedna osoba przejdzie S4, S5, S7, S9–S11 i część S1. S2, S3 i S6 wymagają dwóch głosów.

Do porównań przed strojeniem i po nim służy zawsze ten sam pięciominutowy skrypt:

| Czas | A | B |
| --- | --- | --- |
| 0:00–0:30 | czyta tekst | milczy |
| 0:30–0:35 | cisza | cisza |
| 0:35–1:05 | milczy | czyta tekst |
| 1:05–2:05 | zdania co 2–4 s | zdania co 2–4 s |
| 2:05–2:20 | mówią naraz | mówią naraz |
| 2:20–2:40 | cisza | cisza |
| 2:40–3:40 | krótkie „tak”, „mhm” | mówi dłużej |
| 3:40–4:40 | mówi dłużej, raz kaszle | krótkie odpowiedzi |
| 4:40–5:00 | cisza | cisza |

## Co zapisuje log Bridge

| Linia | Pola | Poziom |
| --- | --- | --- |
| `the director decided` | `scene`, `reason`, `person`, `camera`; po każdym udanym przełączeniu przez automat | `info` |
| `the director could not switch Program` | odmowa sesji, tylko pierwsza w serii | `warn` |
| `program scene` | `scene`, `reason`; każda zmiana Programu, także przez operatora | `info` |
| `director mode` | `mode`; zmiana między Automatem a trybem ręcznym | `info` |
| `the operator paused the director`, `the director resumes` | | `info` |
| `the director failed; …` | awaria realizatora | `error` |
| `the face model runs`, `a face run failed` | | `info`, `warn` |
| `occlusion frame`, `face reading` | odczyt na kamerę, co 2 s | `debug` |
| `director frames`, `director faces` | `max_ms`, co 10 s | `debug` |

**Zmiany logu zalecane przed próbą są już w kodzie:** powód decyzji (`the director decided`) i zmiana trybu (`director mode`), obie w `crates/bridge-director/src/runner.rs`. Nikt nie widział ich jeszcze w logu z prawdziwej próby.

**Czego nie ma:**

- Log nie zapisuje poziomów dźwięku, chwili, w której ktoś zaczął mówić, ani ocen scen (oceny są tylko w `director.state`, czyli w widoku Studio). Dlatego czas reakcji mierzy się z nagrania.
- Awarii realizatora nie da się wywołać na żądanie. Przełącznik testowy rozważono i odradzono jako większą zmianę. To zachowanie sprawdza test `a_panicking_analyzer_turns_the_director_off` (`runner.rs`).

## Co liczyć

**Przełączenia na minutę** z logu, tylko z czasu w Automacie. Czas w logu jest prawdopodobnie w UTC; sprawdzić to na pierwszej linii.

```bash
LOG=$(ls -t /mnt/c/Users/<nazwa>/AppData/Local/MoonBase/Bridge/logs/bridge.* | head -1)
OD="2026-12-28T10:00:00"; DO="2026-12-28T10:10:00"
okno() { awk -v a="$OD" -v b="$DO" '$1>=a && $1<b'; }
grep "the director decided" "$LOG" | okno | wc -l     # przełączenia automatu
grep "the director decided" "$LOG" | okno | grep -o 'reason=[a-z_]*' | sort | uniq -c
grep "director mode" "$LOG" | okno                    # kiedy był Automat
```

**Czas reakcji** z nagrania Programu: od pierwszej sylaby nowego mówcy do pierwszej klatki nowej sceny. W VLC klawisz `E` przesuwa o klatkę.

**Błędne przełączenie** to cięcie:

1. na scenę bez mówiącego, gdy była scena z nim (wyjątek: „Ogólne” przy ciszy albo dwóch mówiących),
2. wywołane przesłuchem, kaszlem, stukiem albo hałasem,
3. na scenę z zasłoniętym obiektywem albo bez twarzy,
4. tam i z powrotem w niecałe 5 s bez zmiany mówcy.

**Pominięte przełączenie:** ktoś mówi dłużej niż `minShotMs + speakerHoldMs + 2 s`, a Program go nie pokazuje.

**Obciążenie:** CPU `moonbase-bridge.exe` w Menedżerze zadań. W Studio odczyt z `runtime.stats` (tylko w czasie transmisji lub nagrania, razem z `ffmpeg`), `renderFps` i `renderLateFrames`. Czas obrazu twarzy powyżej 50 ms (`director faces max_ms`) to znak, że analizę trzeba odchudzić.

**Dane do progów obrazu:** `mean`, `deviation` i `edges` z linii `occlusion frame` oraz `faces` i `best_score` z `face reading`, dla obrazu zwykłego i zasłoniętego każdej kamery.

## Tabele wyników

A. Przebiegi:

| Nr | Data i godziny | Zmienione ustawienia | Minuty w Automacie | Przełączenia | Na minutę | Błędne | Pominięte | Reakcja: mediana / max [s] | Uwagi |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | | domyślne | | | | | | | |

B. Obciążenie (S11):

| Stan | CPU śr. / max [%] | `renderFps` | `renderLateFrames` | `director frames max_ms` | `director faces max_ms` |
| --- | --- | --- | --- | --- | --- |
| Ręczne | | | | – | – |
| Automat bez twarzy | | | | | – |
| Automat z twarzami | | | | | |

C. Scenariusze:

| Nr | Zgodnie z „Powinno”? | Czasy [s] | Co było inaczej |
| --- | --- | --- | --- |
| S1 | | | |

D. Obraz kamer (S7, S8):

| Kamera | Obraz | `mean` | `deviation` | `edges` | `faces` | `best_score` |
| --- | --- | --- | --- | --- | --- | --- |
| A | zwykły | | | | | |
| A | dłoń | | | | | |

## Strojenie: objaw i co zmienić

Jedno ustawienie naraz, potem znowu ten sam skrypt. Ustawienia realizatora są w Studio i można je zmieniać w czasie próby: Bridge nie zeruje wtedy czasu ujęcia ani mówców. Nazwy i wartości domyślne: [stage-11-director.md](./stage-11-director.md).

| Objaw | Co zmienić |
| --- | --- |
| Za dużo cięć | Dłuższy minimalny czas ujęcia (4–5 s), potem wyższy próg poprawy (0,2–0,25) |
| Za późno na nowego mówcę | Krótszy minimalny czas ujęcia i krótsze podtrzymanie mówcy |
| Przy zmianie mówcy Program wpada na „Ogólne” | Krótsze podtrzymanie (0,5 s) albo mniejsza waga typu ujęcia |
| „Tak” i „mhm” dają cięcie | Wyższy próg poprawy, dłuższy minimalny czas ujęcia. Najkrótszej wypowiedzi nie ma w kodzie |
| Pauza w zdaniu daje „Ogólne” | Dłuższe podtrzymanie mówcy |
| Milcząca osoba „mówi” | Wyższy próg mowy, dalej mikrofony, bramka szumów. Różnica 12 dB to stała `CROSSTALK_DB` (`speaker.rs`) |
| Cichy mówca nie jest wykrywany | Niższy próg mowy albo wyższy tłumik: odczyt jest za tłumikiem |
| Kaszel, stuk albo hałas daje cięcie | Wyższy próg mowy, bramka szumów, wyższy próg poprawy |
| Zła kamera dla mówcy | Sprawdzić „Patrzy na” i przypisanie mikrofonów, nie progi |
| Remis między scenami | Priorytet kamer. Bez różnicy wygrywa scena wcześniejsza w dokumencie |
| Zasłonięcie: brak alarmu albo fałszywy | Mniejsza waga (3) albo wyłączyć. Progi to stałe w `occlusion.rs`: `DARK_MEAN` 20, `FLAT_EDGES` 2, `FLAT_DEVIATION` 16, `ON_MS` 1000, `OFF_MS` 2000; nowe wartości wziąć z tabeli D |
| „Brak twarzy” przy widocznej twarzy | Mniejsza waga (2 nie przełącza w scenie testowej) albo wyłączyć. Stałe: próg 0,7 w `bridge-faces/src/lib.rs`, `NONE_MS` 2000 i `SEEN_MS` 500 w `face.rs` |
| Nie przełącza wcale | Tryb, wstrzymanie, sceny dostępne dla realizatora, wagi równe 0, stan sesji `ready` albo `running` |
