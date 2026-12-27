# Etap 11: ikona w zasobniku i aktualizacja

Decyzja techniczna: ADR-017 w [decisions.md](./decisions.md). ADR-001 dalej obowiązuje: Bridge nie ma okna operatora, a ikona w zasobniku to ikona powiadomień z menu, nie okno.

## Cel

- Właściciel chciał zobaczyć, że Bridge działa, móc go zamknąć bez Menedżera zadań i zaktualizować jednym kliknięciem.
- Dodatkowa prośba (21 grudnia 2026): gdy Studio się zawiesi, odświeży albo wolno ładuje, da się przerwać transmisję lub nagrywanie z ikony, w każdej chwili.
- Ustalenia prowadzącego: sprawdzanie aktualizacji domyślnie włączone (2 minuty po starcie, potem co dobę), bez potwierdzenia przy bezczynnym Bridge, odmowa podczas transmisji i nagrywania. Ikona jest zastępcza (kształty z favicony Studio), właściciel może ją zmienić.

## Co zbudowano

- Crate `crates/bridge-tray`: część niezależna od systemu (menu, teksty, wersje, model wydania, sumy kontrolne, lista dozwolonych adresów, pobieranie, harmonogram, argumenty instalatora, rozpoznanie kopii, `Controller`) i część Windows w `win/` (wątek ikony na `Shell_NotifyIconW`, menu, klient HTTP na WinRT `HttpClient`, rejestr, start instalatora). Bez nowych crate'ów zewnętrznych.
- `crates/moonbase-bridge/src/desktop.rs` łączy to z Bridge: co jest na żywo (reguła `benchmark::busy`), ile połączeń ze Studio (co sekundę), zatrzymanie transmisji i nagrania tą samą drogą co Studio (`stream.stop`, `recording.stop`), wyjście kontrolera (zakończ, uruchom ponownie, aktualizuj) jako zamknięcie serwera. Na Linuksie nic się nie uruchamia.
- Ikony: `tools/icon-win.mjs` rysuje je w kilku rozmiarach (normalna, aktualizacja z pomarańczową kropką, na żywo z czerwoną, błąd w szarości). `build.rs` wkłada ikonę i dane wersji (`VERSIONINFO`) do `moonbase-bridge.exe`. `setup.exe` i `uninstall.exe` mają tę samą ikonę.
- Dwa wybory w `win/tray.rs`: ikona nie ma stałego GUID, bo Windows wiąże go ze ścieżką programu, a zip i instalacja mogą być na jednym komputerze. Ukryte okno jest zwykłym oknem najwyższego poziomu, nie `HWND_MESSAGE`, bo inaczej nie dostałoby `TaskbarCreated` po restarcie Eksploratora i ikona by nie wróciła.
- Drugi start na tym samym porcie znajduje działający Bridge po ukrytym oknie, pokazuje tam dymek „Moonbase Bridge już działa” i kończy się z kodem 0. Gdy start się nie uda (na przykład port zajęty), zostaje ikona błędu z „Uruchom ponownie” i „Zakończ” zamiast cichego zniknięcia.
- Awaria w oknie ikony (panika) kończy tylko wątek ikony. Bridge dalej służy transmisji.

## Menu

Polska lub angielska wersja zależy od języka interfejsu Windows. Kolejność od góry:

| Polski | English | Uwagi |
|---|---|---|
| Moonbase Bridge 0.1.1 (wersja z zipa) | Moonbase Bridge 0.1.1 (zip version) | nagłówek, wyłączony; dopisek tylko dla zipa |
| Działa na porcie 9473 · Studio połączone / niepołączone | Running on port 9473 · Studio connected / not connected | stan, wyłączony |
| Na żywo: transmisja / nagrywanie / transmisja i nagrywanie | Live: streaming / recording / streaming and recording | zamiast poprzedniego, gdy coś trwa |
| Uruchamianie… / Zamykanie… / Nie działa: port 9473 jest zajęty | Starting… / Shutting down… / Not running: port 9473 is in use | inne stany |
| Zatrzymaj transmisję | Stop stream | tylko podczas transmisji, bez potwierdzenia, pogrubiona |
| Zatrzymaj nagrywanie | Stop recording | tylko podczas nagrywania, bez potwierdzenia; pogrubiona, gdy nie ma transmisji |
| Otwórz Moonbase Studio | Open Moonbase Studio | pierwszy adres z `--origin` |
| Sprawdź aktualizacje | Check for updates | zależnie od stanu poniżej |
| Zakończ / Uruchom ponownie | Quit / Restart | podczas transmisji lub nagrywania pytają o potwierdzenie (domyślnie Nie) |

Pozycje stop są pod linią stanu, przed „Otwórz Moonbase Studio”, i są w każdym stanie aktualizacji. Pierwsza z nich jest pogrubiona. Dalej, po separatorze, pozycje aktualizacji, potem „Otwórz folder z logami” / Open logs folder, „Uruchamiaj razem z Windows” / Start with Windows (zaznaczane pole, tylko dla zainstalowanej kopii), separator, „Uruchom ponownie” i „Zakończ”.

Pozycje aktualizacji zależą od stanu:

- bezczynny: „Sprawdź aktualizacje”; w trakcie: „Sprawdzanie aktualizacji…” (wyłączone);
- po sprawdzeniu: „Masz najnowszą wersję” albo „Nie udało się sprawdzić aktualizacji” (wyłączone) i znowu „Sprawdź aktualizacje”;
- jest nowa wersja w kopii z instalatora: „Zainstaluj aktualizację 0.1.2” (pogrubiona) i „Co nowego w 0.1.2”; w zipie lub kopii deweloperskiej: „Pobierz wersję 0.1.2 ze strony” (otwiera stronę wydania);
- pobieranie: „Pobieranie 0.1.2… 45%” (wyłączone); po pobraniu „Zainstaluj pobraną aktualizację 0.1.2”; potem „Instalowanie 0.1.2…”.

English: Check for updates / Checking for updates… / You have the latest version / Could not check for updates / Install update 0.1.2 / What's new in 0.1.2 / Get version 0.1.2 from the website / Downloading 0.1.2… 45% / Install downloaded update 0.1.2 / Installing 0.1.2….

Ikona zmienia kolor: szara przy błędzie, czerwona na żywo, z pomarańczową kropką przy aktualizacji, inaczej zwykła. Podpowiedź ma dwie linie (wersja i stan).

Okna i dymki:

- Zakończenie lub ponowne uruchomienie na żywo: „Trwa transmisja lub nagranie. Zamknięcie Bridge przerwie je od razu. Zakończyć mimo to?” (Tak/Nie, domyślnie Nie).
- Instalacja na żywo jest odrzucona oknem z samym OK: „Zatrzymaj je w Moonbase Studio, a potem zainstaluj aktualizację.”
- Dymki: znaleziono aktualizację (raz na wersję w jednym uruchomieniu i nigdy na żywo), aktualny lub błąd sprawdzenia (tylko po ręcznym sprawdzeniu), błąd pobrania, uszkodzony plik, pobrane i czeka na koniec transmisji, instalator się nie uruchomił, Bridge już działa, start się nie udał.

## Zatrzymanie transmisji i nagrywania z ikony

- Kliknięcie idzie przez kanał poleceń do kontrolera, a ten przez port `Control` do `desktop.rs`, który wysyła `stream.stop` albo `recording.stop` do tej samej sesji co Studio. Studio widzi zwykłe zdarzenia stanu.
- Wątek ikony nie czeka na Studio ani na silnik przeglądarki, więc działa też, gdy strona się przeładowuje. Odpowiedź jest ignorowana: błąd (na przykład „już zatrzymane”) trafia do dziennika na poziomie info, bez okna.

## Jak działa aktualizacja, krok po kroku

1. Pierwsze sprawdzenie 2 minuty po starcie, potem co 24 godziny według zegara ściennego (tyknięcie co 10 minut, więc uśpienie komputera nie psuje terminu). Po błędzie ponowienie po godzinie, z podwajaniem do najwyżej 24 godzin. Ręczne sprawdzenie działa zawsze; kliknięcia w trakcie sprawdzania są ignorowane.
2. `GET https://api.github.com/repos/Moonbase-Systems/moonbase-bridge/releases/latest` z nagłówkami `User-Agent: Moonbase-Bridge/{wersja}`, `Accept` i `X-GitHub-Api-Version`. Bez tokenu, ciasteczek i pamięci podręcznej. Limit GitHub (403 lub 429 z `x-ratelimit-remaining: 0`) odkłada następną próbę co najmniej o godzinę.
3. Porównanie wersji własnym kodem (semver): oferowana jest tylko nowsza. Tag, którego nie da się odczytać, jest pomijany, a pre-release nie jest oferowany.
4. Z wydania wybierany jest plik `moonbase-bridge-{wersja}-windows-{x64|arm64}-setup.exe` w stanie `uploaded` oraz `.sha256` z tego samego wydania. Plik sum to jedna linia `<64 znaki hex>  <nazwa>` (najwyżej 1 KiB, nazwa musi się zgadzać); jeśli zasób ma pole `digest`, musi się zgadzać z nim też. Zip i `-dev` są pomijane.
5. Dymek „Dostępna aktualizacja” (raz na wersję, nigdy na żywo). Nic nie jest pobierane do czasu kliknięcia.
6. Po kliknięciu „Zainstaluj aktualizację”: na żywo okno odmowy; inaczej pobieranie do `%LOCALAPPDATA%\Moonbase\Bridge\updates\{nazwa}.part`, z sumą liczoną w trakcie. Adresy: https, domyślny port, bez danych użytkownika, host z listy (`api.github.com`, `github.com`, `release-assets.githubusercontent.com`, `objects.githubusercontent.com`), ścieżka z `/Moonbase-Systems/moonbase-bridge/releases/`; przekierowania ręcznie, najwyżej 5, każdy adres sprawdzany. Limity: JSON 1 MiB, instalator do 256 MiB i dokładnie rozmiar z zasobu, API 20 s, brak danych przez 60 s przerywa pobieranie.
7. Gdy suma się zgadza, `.part` zmienia nazwę na `-setup.exe`; gdy nie, plik jest usuwany i pojawia się dymek o uszkodzonym pliku. Przy starcie Bridge kasuje stare `*-setup.exe` i `*.part` z tego folderu.
8. Tuż przed startem instalatora suma jest sprawdzana jeszcze raz, a stan „na żywo” czytany ponownie. Jeśli w międzyczasie ruszyła transmisja, plik zostaje jako „pobrany”, a dymek mówi, że instalacja będzie po transmisji.
9. Instalator startuje odłączony (`CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB`, a przy odmowie dostępu bez breakaway) z argumentami `/S /LAUNCH=1 /WAITPID={pid} /D={folder}`. Jeśli skończy się w ciągu 2 sekund, uznajemy, że go zablokowano: dymek o błędzie, Bridge działa dalej.
10. Inaczej Bridge kończy się łagodnie (zamyka `ffmpeg` i pliki jak przy zwykłym zamknięciu). Instalator czeka na ten PID (do 30 s), dokończa zamykanie, podmienia pliki i uruchamia nowy Bridge.
11. Gdy instalacja się nie uda, `.onInstFailed` uruchamia z powrotem stary Bridge z tego samego folderu.
12. W miejscu aktualizuje się tylko zainstalowana kopia: podklucz `MoonBaseBridge` w `HKCU\...\Uninstall`, którego `InstallLocation` jest folderem uruchomionego pliku. Zip, kopia deweloperska i kopia testowa dostają „Pobierz wersję … ze strony”.

## Zmiany w instalatorze

- `/LAUNCH=1`: po cichej instalacji instalator uruchamia Bridge (`.onInstSuccess`); po nieudanej uruchamia stary (`.onInstFailed`). Interaktywny przebieg zostaje ze stroną końcową.
- `/WAITPID=<pid>`: tylko liczba dodatnia. Przed zatrzymywaniem Bridge instalator czeka na proces (`OpenProcess` z `SYNCHRONIZE`, `WaitForSingleObject` do 30 s), potem działa dotychczasowe zatrzymanie.
- Nowa wartość klucza odinstalowania `BridgeRunCommand` = `"<folder>\moonbase-bridge.exe"` z argumentami skrótu. Z niej menu bierze polecenie dla „Uruchamiaj razem z Windows”, żeby zapisywało dokładnie to, co instalator.
- Odinstalowanie zawsze usuwa `%LOCALAPPDATA%\Moonbase\Bridge\updates`.
- Teksty strony końcowej wspominają ikonę w zasobniku i „Zakończ”.

## Opcje

- `--no-tray` (`MOONBASE_BRIDGE_NO_TRAY`): bez ikony, menu i sprawdzania aktualizacji. Dla testów i `av-check`.
- `--no-update-check` (`MOONBASE_BRIDGE_NO_UPDATE_CHECK`): bez automatycznych sprawdzeń; ręczne zostaje.
- `--tray-hidden` (`MOONBASE_BRIDGE_TRAY_HIDDEN`, ukryta): ikona dodana jako ukryta i bez dymków (testy `smoke-win`); pobrane pliki idą wtedy do folderu logów, nie do folderu właściciela.
- Na Linuksie wszystkie trzy są przyjmowane i nic nie robią.

## Testy i wyniki

- Linux, `just test`: 1388 zaliczonych, 12 pominiętych.
- `bridge-tray` na Windowsie: 171 zaliczonych, 1 ignorowany (widoczna ikona, `just tray-win`) oraz 1 test całego łańcucha aktualizacji (sprawdzenie i pobranie przez prawdziwy `WinFetch` z lokalnym serwerem).
- `moonbase-bridge` na Windowsie: 91 testów jednostkowych i 3 testy zasobów, wśród nich test w `desktop.rs`, który zatrzymuje symulowaną transmisję z ikony i sprawdza, że stan wraca do bezczynnego.
- `smoke-win`: 17 z 17 (w tym drugi start na tym samym porcie kończy się kodem 0, a pierwszy dalej odpowiada i ma w dzienniku wiersz „already running”).
- `installer-check-win`: przebieg domyślny przeszedł wcześniej na 0.1.1; `--failure-path` 143 z 143, kod wyjścia 3, a `.onInstFailed` przywraca stary Bridge.
- Testy narzędzi: 152 z 152.

## Czego nie sprawdzono

- Widoczna ikona, menu, okna pytań, dymki (testy używają ukrytej ikony).
- Prawdziwy HTTPS do GitHub i praca przez proxy.
- Prawdziwe ponowne uruchomienie po „Uruchom ponownie”.
- Prawdziwa aktualizacja między dwiema opublikowanymi wersjami.
- Stan „Studio połączone” z prawdziwym WebSocketem.

## Bezpieczeństwo

- Aktualizacja nie jest podpisana. Plik `.sha256` i pole `digest` pochodzą z tego samego wydania, więc wykrywają uszkodzenie, nie podmianę.
- TLS chroni drogę, ale przejęcie konta GitHub pozwoliłoby wydać kod, który zainstalują wszyscy klikający „Zainstaluj aktualizację”.
- Plik pobrany przez Bridge nie ma znaku Mark-of-the-Web, więc SmartScreen go nie sprawdza.
- Authenticode wymaga płatnego certyfikatu, a ten jest poza zakresem (decyzja właściciela z 26 grudnia 2026). Możliwy na później zostaje podpis ed25519 (minisign) z kluczem publicznym w Bridge.

## Prywatność

Raz na dobę GitHub widzi adres IP i wersję Bridge (`User-Agent`). Nie ma tokenu, ciasteczek ani identyfikatora. Wyłączenie: `--no-update-check`. README w paczce mówi o tym w obu językach.

## Wydanie 0.3.0 (21 grudnia 2026)

- Na prośbę właściciela tray poszedł do `dev`, `main` i do wydania bez jego ręcznego testu. Ręczny test (lista wyżej) zostaje na później.
- Merge `feature/tray` do `dev`: 7d5d494. Konflikty z etapem 11 rozwiązane: reżyser ma ADR-016, tray dostał ADR-017; czekanie na zamknięcie serwera przeniesione do `wait_for_stop`, żeby `run` mieścił się w limicie linii.
- Wersja 0.3.0 (d264cb2, merge do `dev` 15c16ec), kontrakt 1.17 bez zmian. `main` = 05d147f (PR #15, „feat: a tray icon and one-click updates, release 0.3.0”, scalony przez rebase), drzewo takie samo jak `dev` 15c16ec. Wydanie `v0.3.0` z celem 05d147f, oznaczone jako najnowsze: https://github.com/Moonbase-Systems/moonbase-bridge/releases/tag/v0.3.0
- Paczki zbudowane lokalnie w WSL z gałęzi `release/0.3.0` (drzewo `main`) dla `https://app.moonbasestudio.pl`, z zarchiwizowaną kopią przypiętego zipa FFmpeg (`FFMPEG_WIN_URL`):
  - zip 75 430 020 B, SHA-256 `0eed4686cedc5b7b56f5a6c400c33fdcb17069ad70e7856c74318c72531dc775`;
  - instalator 53 463 514 B, SHA-256 `87805eb25a9b6ccb610e074079f76961949553a6b29a5048ddda1246b07339f8`;
  - po publikacji cztery pliki pobrano ponownie z wydania, `sha256sum -c` przeszło; `releases/latest` zwraca `v0.3.0`, a pola `digest` zgadzają się z plikami.
- Sprawdzone lokalnie na scalonym drzewie: `just lint` (clippy, fmt, taplo), `just test` 1590 z 1590 (18 pominiętych), `just deny`, clippy dla Windows, testy Windows `bridge-tray` 171 (1 pominięty, wymaga pulpitu) i wszystkie zestawy `moonbase-bridge`. `just smoke-win`: wersja 0.3.0, kontrakt 1.17, wbudowany adres Studio, wabik przeżył `stop-bridge.cmd`. `just installer-check-win`: 121 PASS, Defender bez zagrożeń.
- `program_preview_sends_two_jpegs_and_releases_the_renderer` (`bridge-server`) dwa razy przekroczył 1 s na odczyt w pełnym zestawie przy load average około 20 (budowy innych sesji), w tym raz w hooku przed pushem. Osobno 10 z 10. Testu nie zmieniono.
- CI PR #15: „Test (windows)” za pierwszym razem padł na `browser_guard_tests::nothing_is_kept_between_runs` („the browser data folder cannot be emptied (0x80070005)”, WebView2 na maszynie GitHub); po jednym ponowieniu przeszło. Reszta zielona.
- Przebieg `Release` na tagu `v0.3.0` pada jak wcześniej w Preflight (`STUDIO_ORIGIN` nie jest ustawione); pliki pochodzą z budowy lokalnej.
- Kto ma 0.2.0 lub starszą, aktualizuje raz ręcznie (te wersje nie mają traya). Od 0.3.0 następne wersje przyjdą przez tray.

### Czego nie sprawdzono (0.3.0)

- Wszystko z listy „Czego nie sprawdzono” wyżej, w tym ikona, menu i dymki oraz prawdziwa aktualizacja z 0.3.0 do następnej opublikowanej wersji.
- Opublikowany instalator na czystym Windowsie.
