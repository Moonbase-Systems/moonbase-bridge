# Etap 10, część 3: dźwięk warstw wideo i animacji

Cel: warstwa wideo albo animacja z plikiem wideo gra swój dźwięk w miksie Program, razem z obrazem, z tą samą pętlą, tą samą pauzą i tym samym przewijaniem. Plan: `plans-stage10/plan-visual-audio-opus.md`. Ten dokument opisuje to, co jest zrobione po stronie Bridge (kroki 0 do 4). Kontrakt 1.11 dodaje cechę `visual_audio`. Studio jest osobno.

## Jak to działa

1. **Jeden `ffmpeg`, jedna rura.** Gdy klucz wideo ma `sound` (jakiś kanał miksera listuje źródło) i plik ma ścieżkę dźwięku, dekoder pisze obraz i dźwięk do jednego `-f avi pipe:1`. Obraz to surowe NV12 albo BGRA, dźwięk to `pcm_f32le` 48 kHz, mono albo stereo. Dzięki jednemu procesowi pętla i przewijanie dotyczą obu ścieżek naraz.
2. **Trzy wątki na przebieg.** `video-read` tnie rurę na obrazy (kolejka 4 klatek) i dźwięk (kolejka do 20 s, najstarsze odpada). Wątek obrazu to dawna pętla dekodera. Wątek `video-sound` oddaje dźwięk paczkami po 10 ms do pierścienia miksera.
3. **Jeden zegar.** Czas paczki to `PlayClock::at(pozycja)`, ten sam zegar, który wyznacza czas klatki. Pierwsza próbka klatki n ma czas klatki n. Pauza, wznowienie i opóźnienie zegara przesuwają obraz i dźwięk razem, a pierścień dostaje `mark_discontinuity`.
4. **Klucz sesji dźwięku to klucz obrazu.** `AudioKey::Video(VideoKey)` jest budowany tą samą funkcją co obraz (`scene_video_key`), więc miks gra dźwięk elementu, który widać na ekranie. Dwa elementy tego samego źródła to jedno wejście, grane jest pierwsze widoczne.
5. **Gdzie dźwięk trafia.** `VideoSounds` to rejestr: sesja audio (`VideoSoundSessions`) zapisuje w nim swój `AudioSink`, a dekoder wideo z niego czyta. Gdy nikt się nie zapisał, obraz gra dalej, a dźwięk jest gubiony. Sink zapisany później dostaje własny pierścień.
6. **Kiedy kanał gra.** Kanał jest włączony, gdy jest `global`, gdy widoczny `audioVisual` należy do kanału, albo gdy widoczny element sceny Program pokazuje źródło wideo z listy kanału. Obraz, GIF i inne sekwencje obrazów nadal nie są dźwiękiem (`NotAudio`).

## Co zostaje po staremu

- Klucz bez `sound`, plik bez ścieżki dźwięku, przebieg z `autoplay: false` i dogrywanie ostatniej klatki po końcu pliku używają dawnego polecenia `-an`, bez zmian. Testy `tests/decode.rs` i `args.rs` sprawdzają argumenty co do znaku.
- Mono zostaje mono (`channel_layouts=mono|stereo`), żeby nie obniżać poziomu o 3 dB przy powiększaniu do stereo.
- Błędy obrazu zgłasza renderer. Miks nie zgłasza błędów ani powrotów źródeł wideo, żeby nie powtarzać ich ani nie kasować.
- Źródła zwykłe dostają miejsca w miksie przed źródłami wideo (`MAX_INPUTS`), więc mikrofon nigdy nie traci miejsca na rzecz warstwy.

## Film bez renderera

Gdy nikt nie ogląda Programu (brak strumienia, nagrania i podglądu), renderer śpi i nic nie subskrybuje filmu. Miks trzyma więc własny udział w tej samej sesji wideo (`SessionKey::Video` z tym samym `VideoKey`), dzięki czemu dekoder działa, a poziomy i monitor grają film.

- Udział bierze sesja audio filmu (`Attachment` w `video_sound.rs`) w `consumers_changed`, które `AudioManager` woła przy `acquire`, po otwarciu sesji i przy zwolnieniu klucza. Źródłem prawdy jest `audio_key`: klucz `AudioKey::Video` istnieje tylko dla widocznego filmu z kanałem w scenie Program, więc bez takiego filmu nic się nie dekoduje.
- Udział kończy się od razu, gdy miks puści klucz, a nie po czasie `LINGER` sesji audio. Ukryty film nadal się wstrzymuje i milknie, a `restart_on_activate` działa jak dotąd, bo liczba odbiorców spada do 0.
- To jedna sesja: renderer dołącza i odchodzi bez restartu, przerwy i drugiego `ffmpeg`. Dołączenie renderera po śnie to co najwyżej jedno ponowne wyrównanie fazy (poprzedni wskaźnik taktu jest stary, ale leży na swojej siatce).
- `VideoSounds` trzyma słaby wskaźnik na `SourceManager` (sesje trzymają `VideoSounds`, więc silny zrobiłby cykl). `acquire` nie czeka: sesję otwiera wątek menedżera, a blokada audio i blokada menedżera obrazu nigdy nie są brane w odwrotnej kolejności.
- Brak pliku assetu po stronie dekodera jest ponawiany jak dotąd (`a_missing_file_is_looked_for_again`). Odzyskanie po utracie GPU nie dotyka udziału miksu.
- Błędy: gdy dekoder filmu zawiedzie (`asset_missing` przy braku pliku w cache, `decode_failed`), mówi to też na sinku dźwięku (`tell_the_mix`), a miks wysyła `source.error` raz na przyczynę i rewizję, także gdy renderer śpi, i `source.recovered` przy pierwszym pakiecie. Inne błędy dźwięku wideo dalej nie są błędami źródła. Gdy zgłoszą to i renderer, i miks, Studio dostaje jedno zgłoszenie: `OneReport` w `main.rs` odrzuca błąd, który drugi zgłaszający już wysłał (to samo źródło i kod, bez powrotu), i drugi powrót. Studio wysyła brakujący plik dopiero po takim zgłoszeniu.
- Film z `playbackMode: once` gra teraz od `session.load`, choć nikt nie słucha, i zostaje „zakończony” (`REMEMBERED` w `decode/session.rs`) do końca życia Bridge, także po przeładowaniu Studio. Tego tu nie zmieniamy. Restart przez operatora to `media.control` (sekcja niżej). Udział miksu nie spala jednorazowego przebiegu przed czasem: istnieje dopiero z kluczem `AudioKey::Video` (widoczny film z kanałem i digestem), a brak pliku kończy się błędem, który nie zapamiętuje pozycji (test `a_film_without_its_file_tells_the_mix_and_is_not_started_before_the_file_comes`).
- Test na Windows: `just av-check-win video-sound-idle`. Film w pętli, zero odbiorców renderera, poziomy kanału z `audio.levels` przez 30 s (widoczny, ukryty, znów widoczny), potem start strumienia w tym samym przebiegu. Z `--monitor` Bridge startuje bez `--no-monitor` i film słychać na domyślnym wyjściu; domyślnie nic nie gra.

## Sterowanie filmem (`media.control`, kontrakt 1.12)

Operator pauzuje, zatrzymuje, wznawia i restartuje film. Plan: `plans-stage10/plan-media-control-opus.md`, poprawki: `review-film-fable.md` (sekcje B i C). Cecha `media_control` jest ogłaszana z rendererem, który ma menedżer źródeł, otwartym magazynem assetów i `ffmpeg`. Miks nie jest potrzebny, a z `--test-pattern` cecha nie jest ogłaszana.

- **Polecenie i zdarzenie.** `media.control {sourceId, action: play|pause|stop|restart}` dotyczy źródła animacji z `mediaKind: video` (plik w magazynie i `sha256`). Kody błędów: `not_supported` bez cechy, `invalid_state` bez dokumentu albo w stanie innym niż Ready, Running i Stopping, `invalid_payload` dla innego źródła. Polecenie niczego nie zmienia w dokumencie (rewizja stoi w miejscu). `media.state {films:[{sourceId, state}]}` wymienia tylko filmy, które NIE grają: `paused`, `stopped` albo `ended`. Film, którego nie ma na liście, gra. Zdarzenie idzie po migawce każdego uścisku dłoni, po każdym załadowanym dokumencie (po `session.state`) i przy każdej zmianie. Niezmieniony stan nie jest wysyłany drugi raz.
- **Zatrzymanie trzyma film, nie źródło.** Blokada (`hold`: Paused albo Stopped) leży w `SourceManager` pod kluczem filmu (`VideoKey` z `sound=false`, `film_key`), osobno od liczby odbiorców i od sesji. Przeżywa linger, ponowienie po błędzie i zmianę `sound`. Odbiorcy dołączający i odchodzący (renderer, udział miksu) nie wznawiają wstrzymanego filmu: zegar dekodera chodzi tylko, gdy `!idle && hold.is_none()`. Udział miksu trzyma licznik odbiorców na 1, a blokada i tak trzyma film.
- **Dwa źródła z jednym plikiem.** `VideoKey.source` jest odłożone (decyzja po przeglądzie). Dwa źródła z tym samym plikiem i tymi samymi ustawieniami to jedna sesja i jeden film, więc są sterowane razem, a `media.state` wymienia oba. To zamierzone. `video-sound-twice` się nie zmienia.
- **Wspólna pamięć.** `FilmShared` (atomiki `hold`, `ended`, `from_start`) leży w `LiveSink::film()`. Menedżer zapisuje `hold` i `from_start`, dekoder zapisuje `ended`. Zdarzenie o zmianie wysyła wątek menedżera (zamiatanie co 250 ms), a `film()` tylko budzi wątek, więc wołający z blokadą rdzenia nie może się zakleszczyć.
- **Co znaczy akcja.** Decyduje menedżer. Play zdejmuje blokadę, a dla zakończonego filmu wysyła Restart. Restart działa też dla zakończonego, zapamiętanego filmu, gdy jego sesja jest zamknięta (`from_start` czeka na następne otwarcie). Stop pokazuje klatkę 0 (jedyna opublikowana klatka przebiegu, wyjątek `n == 0` w `wait_due`) i trzyma. Wstrzymany film zostaje wstrzymany, gdy scena wraca. Po ponownym połączeniu kanwa idzie za Bridge.
- **Koniec dźwięku bez trzasku.** Po pauzie, stopie i restarcie pierścień dostaje jedną paczkę wyciszoną liniowo do dokładnie 0 i `TAIL_SILENCE_PACKETS = 2` paczki ciszy (20 ms). Test w `drift.rs` mierzy, że przy dwóch paczkach ciszy kompensator zostawia krok około 0,001, a przy zerze albo jednej około 0,033. Pozycja pierścienia posuwa się tylko o wyciszoną paczkę. Test `a_pause_stops_picture_and_sound_and_both_go_on_together` mierzy początek względem zapisanych klatek, które po pauzie obejmują 20 ms ciszy, więc pomiar dodaje te 20 ms. Granica 2 ms bez zmian.
- **`live` w `audio.levels`.** Każdy kanał ma `live: boolean`: prawda, gdy wejście kanału dostarczyło prawdziwe paczki w ostatnich 200 ms (`LIVE_WINDOW_NS`, czas ostatniego bloku miksu). Wstrzymany, zatrzymany, zakończony, ukryty, brakujący i uszkodzony film nie jest `live`. Cichy fragment i ścieżka samych zer są `live`. Brak pola czyta się jako `false`. Działa z udziałem miksu, także przy zerze odbiorców renderera.

### Pomiar na Windows

`just av-check-win media-control`, `media-control-click` i `media-control-hold` (około 4 minuty razem). Granice w `tools/video-sound.mjs` to wartości początkowe: pauza ma dać nieruchomy obraz i ciszę w ciągu 200 ms, ten sam dekoder po Play, zgodność obrazu i dźwięku po Play i Restart (średnia 16 ms, para 40 ms), największy skok próbki najwyżej 1,1 raza skoku stałego tonu, Restart poniżej 500 ms, Stop i Play poniżej 100 ms (mierzone w `audio.levels`, które przychodzą co około 67 ms, więc to granica gruba). Blokada musi przeżyć zmianę suwaka, wyłączenie i włączenie dźwięku oraz 15 s w innej scenie. Trzask przy wznowieniu: wznowiony dźwięk zaczyna od próbki w fazie tonu, której pauza nie zna, więc krok przy wznowieniu może być duży. Przebieg `media-control-click` to zmierzy, a wynik trzeba obejrzeć.

## Zmiana dźwięku i powrót sceny nie zrywają obrazu

Błąd: gdy w warstwie wideo włączono albo wyłączono dźwięk (to inny klucz sesji, ten sam film), albo scena wracała po zamknięciu sesji, Program pokazywał na chwilę tło, a potem film skakał do starego miejsca albo do początku. Dwie przyczyny: nowa sesja startowała bez obrazu, a miejsce filmu zapisywało się dopiero przy zamknięciu sesji.

- **Obraz.** `SourceManager` daje nowej sesji filmu ostatni obraz tego filmu (`LiveSink::seed_frame`): z otwartej sesji tego samego filmu (najwyższy `seq`) albo z jednego z czterech ostatnio zamkniętych filmów. Obraz z zamkniętej sesji dostaje `seq` 0, czyli starszy niż każda klatka dekodera. Stop i Restart zapominają obraz filmu, którego nikt nie pokazuje. `restart_on_activate` jest poza tym.
- **Zamykanie.** Sesja bez odbiorców, której film pokazuje inna sesja (drugi dźwięk), zamyka się od razu przy najbliższym zamiataniu (do 250 ms), nie po 10 s. Gdy obie mają odbiorców, żadna się nie zamyka.
- **Miejsce.** Dekoder zapisuje miejsce po każdej klatce, przy końcu filmu i przy wzięciu restartu, a nie przy zamknięciu. Stara sesja nie nadpisuje już nowszego miejsca, a film zakończony zostaje zakończony po zmianie dźwięku. `restart_on_activate` zapisuje jak dotąd przy zamknięciu.
- **Wstrzymany film.** Pierwsza klatka sesji otwartej z zapisanego miejsca, gdy film jest wstrzymany (`Paused`) i ujście ma już obraz, nie jest publikowana: to ta sama klatka, zaokrąglona do klatek pliku. Stop publikuje zawsze.

**Odstępstwo od planu.** Obraz z zamkniętej sesji ma `seq` 0, bo test `a_closed_video_resumes_where_it_stopped` czeka na pierwszą klatkę przez `next_frame(.., 0)`, a z obrazem o starym `seq` wracałby od razu, przed drugim dekodowaniem. Obraz z otwartej sesji zachowuje `seq`, więc renderer nie wgrywa go drugi raz.

**Start ze środka filmu.** Windows pokazał starszy błąd, ukryty przez złe miejsce filmu. Około połowy miejsc między dwiema klatkami dawało w strumieniu AVI pustą pierwszą klatkę (140 z 288 w `ffmpeg` 6.1, 42 z 88 w 8.1.4). Bridge kończył wtedy dekodowanie, a zapisane miejsce psuło każdą następną próbę. Filtr `fps` ma teraz `start_time=0` i pustych klatek nie ma. Miejsce za ostatnią klatką, po którym `ffmpeg` 8 kończy się błędem, przenosi film na początek. Plik naprawdę zepsuty nadal daje `decode_failed`.

**Wyniki na Windows (17 grudnia 2026, RX 9070 XT, drugi Bridge na porcie 9573).**

| Przypadek | Przed poprawką | Po poprawce |
| --- | --- | --- |
| `media-control-switch`, najkrótszy odstęp błysków (limit 1933 ms) | 834 ms | 2000 ms |
| `media-control-hold`, nieruchomy obraz (limit 36 s) | 23,0 s | 39,2 s, sam i po innych przypadkach |

`media-control`, `-once`, `-click`, `video-sound-hidden` i `-idle` przeszły. `video-sound-scene` raz nie przeszedł (117 ze 118 sprawdzeń w przebiegu): cięcie trafiło 0,1 s po początku błysku, a błysk jest biały tak jak druga scena, więc test zaliczył do niej resztkę błysku z jego dźwiękiem. Dane nagrania to potwierdzają: dźwięk uciął się z obrazem. Dwa kolejne przebiegi są czyste. Testu nie zmieniono, więc może się to powtórzyć.

**Pełny domyślny `av-check` na połączonej wersji (17 grudnia 2026):** 526 z 528 sprawdzeń. Oba pozostałe są wyjaśnione i nie wynikają z tej poprawki:

- `media-control`, „silent while held”: pauza trafiła w błysk. Wymuszona pauza w błysku daje ten sam wynik (15,1 s i dwa piknięcia), a nagranie pokazuje jedno piknięcie przecięte pauzą: 0,08 s, ponad 11 s ciszy i reszta po Play. Film działa dobrze, myli się ocena. Testu nie zmieniono.
- `video-sound-idle`, „a decoder runs with no renderer consumer”: dwa dekodery, gdy przypadek idzie po `video-sound-fps`. Wersja sprzed poprawki (238a764) daje to samo. Uśpiony renderer trzyma subskrypcje poprzedniej sceny do następnej klatki. Do poprawy osobno.

**Oba wyjaśnione przypadki są poprawione (zmiany w kodzie, nie w limitach):**

- `video-sound-idle` po `video-sound-fps`: uśpiony renderer Program puszcza teraz źródła, których bieżąca scena już nie pokazuje (`LiveTextures::retain_wanted`, `Compositor::prune_live`). Woła to `Loop::wait_for_demand` przy zasypianiu i co 250 ms, gdy zmienił się dokument lub scena. Nigdy nic nie otwiera, a źródła nadal pokazane zostają. Odzyskiwanie po utracie urządzenia (`held`, `abandon`, `recovery`) bez zmian. Testy GPU w `bridge-render/tests/program.rs`: trzy nowe, uruchomione lokalnie.
- `media-control`, „silent while held”: `judgeHeld` dostaje dźwięk (`{ sound }`) i dwa piknięcia w przerwie liczy za jedno przecięte pauzą, gdy spełnione są wszystkie cztery warunki: pierwsze jest o okres po początku przerwy, jest krótsze niż całe, razem dają całe z dokładnością nowego limitu `cutBeepMs` (20 ms), a drugie leży tam, gdzie postawi je wznowiony film. Bez dźwięku wynik jak dawniej.
- `video-sound-scene`, cięcie w środku błysku: dokument `cut` ma szarą drugą scenę (`#c8c8c8`, luma około 188 wobec 235 błysku). `changeInRun` znajduje pierwszą próbkę poniżej 212 po początku pasa, najwyżej 0,2 s i dwie klatki dalej, a `judgeSilence` liczy okno od tego momentu (`changedAt`). Limity bez zmian. `video-sound-hidden` ma ten sam ukryty problem (tło `Video` jest białe), jeszcze nietknięty.

- `video-sound-scene`, przenikanie i powrót filmu w błysku (dopisane 20 grudnia po przebiegach na Windows): w 7 z 12 przebiegów przenikanie zaczynało się w trakcie błysku, bo polecenie zmiany sceny trafia w rytm filmu. Przejście trzyma wtedy błysk jako obraz wychodzący, a biały błysk przechodzący w białą scenę wygląda jak jeden pas, więc okno ciszy zaczynało się od początku błysku. Dźwięk urywał się przy starcie przejścia (0,011 do 0,151 s po początku błysku), czyli dobrze. Porażka była wtedy, gdy przejście zaczęło się później niż 100 ms po błysku (4 z 12). Teraz oba dokumenty mają szarą drugą scenę, pasy liczą się od 102 (połowa od czerni 16 do szarości 188, jak 126 dla bieli), a `fadeStartInRun` bierze klatkę przed tą, w której zatrzymany błysk ciemnieje o ponad 2, i dodaje połowę przenikania, jak przy przenikaniu z czerni. Przy cięciu nieudany przebieg miał okno o 166 ms (długość błysku) dłuższe niż wszystkie 17 pozostałych (7900 ms): film wrócił z błyskiem i jego piknięcie liczyło się do szarej sceny. `returnInRun` kończy okno na początku jasnego końca pasa, gdy trwa najwyżej 0,2 s i dwie klatki. Dźwięk zaczęty przed powrotem filmu nadal jest błędem.

**Na Windows 20 grudnia 2026** (gałąź `fix/idle-renderer`, osobny Bridge):

- `video-sound-fps video-sound-idle`: 42 z 42. Po `video-sound-fps` działa jeden dekoder.
- `video-sound-idle video-sound-hidden video-sound-scene media-control media-control-hold`: 92 z 93, porażka to przenikanie w błysku opisane wyżej (przed jego poprawką). `media-control` i `media-control-hold`: „silent while held” przechodzi.
- `cargo test -p bridge-render` na Windows z prawdziwą kartą: wszystkie przechodzą, w tym trzy nowe testy uśpionego renderera.
- `video-sound-scene` 12 razy z nową oceną: 12 z 12. Siedem przenikań trafiło w błysk; ocena przesunęła start o 0,28 do 0,38 s, a okna ciszy (7299 do 7350 ms) mają tę samą długość co przy przenikaniach z czerni.

Nie sprawdzono na Windows: cięcia w błysk i powrotu filmu z błyskiem przy cięciu. Żadne z 24 cięć nie trafiło w błysk, więc `changeInRun` i `returnInRun` sprawdzają tylko testy w `tools/video-sound.test.mjs`. `video-sound-hidden` ma ten sam ukryty problem z białym tłem i nie jest zmieniony. Pełnego domyślnego przebiegu na tej gałęzi nie powtórzono.

**Czego nie sprawdzono.**
- Pamięci: 1080p NV12 to około 3 MB na zachowany obraz, 4K BGRA około 33 MB, najwyżej cztery filmy (do około 133 MB). Kopia przy zamknięciu sesji dzieje się poza blokadą menedżera, ale nie mierzono jej czasu.
- Powrotu do pierwszego dźwięku w ciągu 250 ms: stara sesja może jeszcze istnieć i film cofnie się o tyle.
- Pierwsza pętla po starcie z zapisanego miejsca używa dawnej drogi bez `-stream_loop`, więc przy końcu pliku obraz może na chwilę stanąć (jak przy powrocie sceny przed tą zmianą).
- Wyścigu zatrzymania w chwili zamknięcia sesji (zapis domyślnego miejsca przy oczekującym restarcie) nie da się wywołać w teście bez zegara: kod jest, testu nie ma.

## Pozycja filmu w `audio.levels` (`positionMs`, kontrakt 1.12)

Kanał z dokładnie jednym filmem niesie `positionMs`: miejsce w filmie dźwięku, który właśnie wychodzi z odsłuchu. Studio prowadzi po nim swoją wyciszoną kopię filmu na płótnie.

**Jak powstaje.**
- Wątek `video-sound` przy każdej paczce dźwięku (10 ms) zapisuje kotwicę w `FilmClock` sinka: kiedy (zegar mediów) zaczął się bieg, od którego miejsca w pliku (`seek`), jaki jest okres pętli i od kiedy trwa ten ciągły odcinek dźwięku. Kotwica nie rusza się sama: pozycję liczy dopiero zadanie `audio.levels` dla czasu „teraz minus opóźnienie”. Muteks jest tylko między dekoderem a zadaniem poziomów; wątek `audio-mix` go nie dotyka.
- Opóźnienie od paczki do ucha: rezerwa wejścia i resampler (30,7 ms), efekty kanału (własny łańcuch kanału, bo odsłuch jest przed opóźnieniem programu i przed masterem), rezerwa odsłuchu i resampler (20,7 ms), bufor urządzenia (`padding_ms`, zmierzony przy każdym napełnieniu) i silnik systemu (10 ms, założony stały). Gdy odsłuch nie gra, przyjmowane jest 50 ms.
- Pozycja = `seek + (t − start biegu)`, a przy pętli reszta z dzielenia przez okres.
- **Okres pętli jest mierzony**, bo długość, którą plik podaje, myli się o milisekundy do dziesiątych części sekundy (przy pętli 2 s błąd 19 ms to 35 s na godzinę). W tle, raz na plik (skrót), startuje `ffmpeg`: trzy pętle (`-stream_loop 2`), dźwięk dekodowany, obraz kopiowany, plus drugi odczyt pliku, który mówi, ile paczek ma jedna pętla. Okres to odległość końca drugiej pętli od końca trzeciej. Pierwszej pętli nie bierze się pod uwagę: Opus w WebM ma w niej ucięty pierwszy pakiet i druga pętla jest o 0,5 ms dalej. Pomiar zaczyna się po 300 ms dźwięku (nie zabiera procesora startowi), na Windows z niskim priorytetem, kończy się z sesją albo z Bridge'em (`child_guard`) i po 60 s się poddaje. Film bez dźwięku i film grany raz (bez pętli) nie są mierzone.
- Ten sam okres służy do pozycji wznowienia (`Player::offset`).

**Kiedy nie ma pozycji (`positionMs` nie jest wysyłane).**
- Druga i dalsze pętle, gdy okres jeszcze nie jest zmierzony albo pomiar się nie udał: lepiej nic niż błąd rosnący z każdą pętlą. Pierwsza pętla okresu nie potrzebuje, więc ma pozycję od razu (do 200 ms przed końcem, który podaje plik). Bez tego obraz po wybraniu pliku dochodził do dźwięku dopiero po ok. 5 s.
- Prędkość inna niż 1, przycięcie (`startMs`, `endMs`): płótno ich nie obsługuje.
- Pauza, stop, restart, koniec, błąd dekodera, zamknięcie sesji: kotwica jest czyszczona. Po restarcie i po skoku dźwięku (starved wątek, przesunięcie zegara) nowy odcinek zaczyna się dopiero od swojego pierwszego dźwięku, więc stara pozycja nie jest przypisana nowemu.
- Wejście filmu nie jest `live`, albo w kanale są dwa filmy.
- Czas, dla którego liczona jest pozycja, wypada po najnowszej zapisanej paczce (wątek zagłodzony).

**Limity.**
- Opóźnienie Bluetooth (zwykle 100 do 250 ms) nie jest znane Bridge'owi: cel dotyczy wyjść przewodowych.
- 10 ms silnika systemu to założenie, a bufor urządzenia jest wartością z ostatniego napełnienia.
- Na `WebM` z Opusem dźwięk w pętlach od drugiej leży o ok. 23 ms za linią czasu obrazu (zmierzone `ffmpeg` 6.1 w teście dekodowania). `positionMs` mówi, gdzie na linii czasu pliku jest dźwięk, nie gdzie jest sama treść. Nie sprawdzono, czy to samo dotyczy `ffmpeg` 8.1.4.
- Okres zmierzony zgadza się do 1 ms dla MP4 z AAC i WebM z Opusem, dźwięk krótszy i dłuższy od obrazu (porównanie z odstępem kliknięć w prawdziwym dekodowaniu, test `the_period_is_what_the_decode_of_the_loop_plays`).

**Czego nie sprawdzono.**
- Automatycznego pomiaru od końca do końca z prawdziwym dźwiękiem z głośnika. Zrobiono dwa osobne sprawdzenia 16 grudnia 2026 na Windows: obraz na płótnie wobec `positionMs` (mediana 7 ms, 99. percentyl 29 ms) i `positionMs` wobec dźwięku w pliku (954–1033 ms dla sygnału w 1000 ms, bez dryfu przez 2 min). Właściciel potwierdził zgodność na oko i ucho.
- Słuchawek Bluetooth: ich opóźnienia Bridge nie zna.
- `ffmpeg` 8.1.4: lokalnie jest 6.1.1. Ręcznie sprawdzono też 8.0.1 z Windows na dwóch plikach (okres zgodny z odstępem kliknięć do 0,5 ms); test jednostkowy z prawdziwym `ffmpeg` używa tego, co jest na `PATH`.
- Okresu dla filmów dłuższych niż kilka minut ani pomiaru w czasie (godziny pętli) na prawdziwym dźwięku.
- Prawdziwego odsłuchu (urządzenie, bufor, silnik): bez pętli zwrotnej tego nie da się sprawdzić.

## Limity

- Dźwięk wideo nigdy nie wstrzymuje obrazu: brakujący dźwięk to cisza, spóźniony jest odrzucany. Spóźniona klatka jest odrzucana, dopóki dźwięk jest na czas (najwyżej 8 pod rząd), potem zegar się opóźnia, jak bez dźwięku.
- Kolejka dźwięku trzyma najwyżej 20 s. Pętla krótkiej ścieżki dźwięku przy dłuższym obrazie (i odwrotnie) jest równa dopiero na `ffmpeg` 8 albo nowszym. Na 6.1.1 druga pętla ma ucięty dźwięk (pomiar w kroku 0).
- `video.settings.volume`, `muted` i `AnimationSource.volume` nie są czytane: głośność i wyciszenie to ustawienia kanału.
- Przy pełnych 32 wejściach wideo, które się nie mieszczą, jest ciche, a Bridge loguje to raz.

## Pomiar kroku 0 (ffmpeg 8.1.4, Windows, 60 pętli, 30 kl/s)

Różnica między początkiem klatki z błyskiem a początkiem sygnału, w ms.

| Plik | Pary | Min / maks | Średnia |
| --- | --- | --- | --- |
| MP4, ścieżki równe | 61 | -13,3 / +13,4 | 0,1 |
| MP4, dźwięk krótszy | 61 | -16,6 / +16,2 | -0,3 |
| MP4, dźwięk dłuższy | 54 | -15,9 / +16,1 | 0,7 |
| WebM VP9 i Opus | 61 | 0 / +32,0 | 16,2 |

Wszystkie pary mieszczą się w 40 ms i nic nie rośnie od pierwszej pętli do ostatniej. Przy dłuższym dźwięku okres pętli to dłuższa ścieżka. Progi wejścia sygnału zmieniają średnią dla AAC, bo AAC narasta powoli: przy progu 0,1 średnia to +17 ms, przy 0,03 około 0.

## Pomiar na Windows (16 grudnia 2026, `6c0b5b3`, RX 9070 XT, AMF, MediaMTX)

`just av-check-win`, osobny Bridge z `--no-monitor`: wszystkie przypadki `video-sound*` poza `video-sound-long`, 151 ze 151 punktów.

| Przypadek | Średnia dźwięk minus obraz | Najgorsza para |
| --- | --- | --- |
| `video-sound`, 30 kl/s | -2,0 ms | 15,2 ms |
| `video-sound-fps`, 60 kl/s, aktualizacja projektu w środku | -1,4 ms | 8,2 ms |
| `video-sound-scene`, cięcie i zanikanie | od -3,5 do 1,0 ms | 15,2 ms |
| `video-sound-idle`, stream po pracy bez odbiorców | -0,5 ms | 14,2 ms |

- Film bez streamu, nagrywania i podglądu: sygnał w miernikach do -7,9 dB, po ukryciu -60 dB, po pokazaniu znów -7,9 dB, cały czas jeden dekoder.
- Przed `c52f217` przebieg dał 101 ze 105: pary do 41,2 ms, średnia -20 ms po zanikaniu i odstępy błysków 1967 do 2067 ms. Film trzymał się starego zegara renderera, a Windows budził wątek do 15 ms za późno.

## Czego nie sprawdzono

- Słuchania odsłuchu (`--monitor`). Dwugodzinny `video-sound-long` jest sprawdzony (niżej).
- Plików układu od właściciela (dwa prawdziwe projekty) jeszcze nie ma.
- Testu `flash_and_beep_stay_together_when_the_sound_is_shorter_than_the_picture` nie uruchomiono na `ffmpeg` 8: lokalnie jest 6.1.1 i test się pomija z komunikatem. Na Windows z przypiętym `ffmpeg.exe` powinien się wykonać.
- Bridge ogłasza `visual_audio` tylko z miksem, rendererem, otwartym magazynem assetów i `ffmpeg` (testy w `main.rs`), a na Linuksie miks się nie ogłasza, więc cechy nie widać poza Windows.

## Dwie godziny na Windows (19 grudnia 2026)

`just av-check-win video-sound-long --minutes 120 --allow-running`, wersja z `dev` (7f03dcd), osobny Bridge: **38 z 38.** Film z dźwiękiem w pętli na transmisji przez 120 minut.

- Na początku, w środku i na końcu po 29 błysków z piknięciem. Średnia dźwięk minus obraz −1,3, −0,7 i −1,8 ms, najgorsza para 15,2 ms (limit 40 ms). Średnie początek do środka 0,6 ms, początek do końca −0,5 ms.
- Pamięć prywatna Bridge 576,9 do 577,2 MB, uchwyty 469 do 471. `filledMs`, `droppedMs` i pominięte klatki: 0. Transmisja bez błędu RTMP.
- Rdzenie: Bridge 0,07, `ffmpeg` 0,04. Prędkość kodera od 0,871 do 1, dryf zegara od −2,7 do 0,4 ppm.

Log: `plans-stage10/win-logs/long-video.log` poza repozytorium.
