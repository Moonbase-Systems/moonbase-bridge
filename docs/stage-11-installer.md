# Etap 11: instalator Windows

Decyzja techniczna: ADR-015 w [decisions.md](./decisions.md).

## Decyzje

- Właściciel poprosił o instalator 21 grudnia 2026. Wcześniej trzeba było samemu zrobić folder i wrzucić tam pliki z zipa.
- Wartości domyślne wybrał prowadzący i właściciel może je zmienić:
  - instalacja dla użytkownika, bez uprawnień administratora,
  - skrót na pulpicie: włączony,
  - autostart: wyłączony,
  - po instalacji: uruchom Bridge i otwórz Studio (włączone),
  - bez strony z licencją,
  - zip zostaje obok instalatora,
  - domyślne ikony NSIS (od 0.3.0 ikona Bridge),
  - pierwsza wersja z instalatorem: 0.1.1,
  - wydawca: Moonbase Systems.

## Co robi instalator

- Kopiuje pliki z paczki do `%LOCALAPPDATA%\Programs\Moonbase Bridge`.
- Zapisuje wpis odinstalowania w `HKCU`, skróty w menu Start (Bridge, zatrzymanie Bridge, Studio), a na życzenie skrót na pulpicie i autostart.
- Przy aktualizacji zamyka Bridge z tego samego folderu. Strumień się przerywa, dane zostają.
- Odinstalowanie usuwa program. Dane (logi, zasoby) zostają, chyba że wybierzesz ich usunięcie lub podasz `/PURGE`. Nagrania zostają zawsze.
- Teksty po polsku lub angielsku, zależnie od języka Windows.

## Przełączniki i kody wyjścia

| Przełącznik | Działanie |
| --- | --- |
| `/S` | Cicha instalacja |
| `/DESKTOP=0` lub `1`, `/AUTOSTART=0` lub `1` | Skrót na pulpicie, uruchamianie z Windows |
| `/LAUNCH=1`, `/WAITPID=<pid>` | Dla aktualizacji z zasobnika ([stage-11-tray.md](./stage-11-tray.md)) |
| `/D=<folder>` | Folder; musi być ostatni i bez cudzysłowu |
| `/PURGE` (odinstalowanie) | Usuwa też dane |

Kody wyjścia: 3 – działający Bridge nie dał się zamknąć, 4 – Windows starszy niż 10 albo nie x64, 5 – zły folder przy cichej instalacji. Drugi instalator uruchomiony w tym samym czasie sam się kończy. Źródło: `packaging/windows/installer/installer.nsi`.

## Jak jest budowany i sprawdzany

- `just installer-win <adres Studio>` buduje `setup.exe` i `.sha256` w `target/package` z najnowszego zipa. Potrzebne: `sudo apt-get install -y nsis=3.09-4ubuntu1 7zip`.
- Budowanie sprawdza paczkę, wersję NSIS i skrót stuba. Potem `tools/check-installer.mjs` otwiera gotowy plik i porównuje jego zawartość z zipem bajt po bajcie.
- `just installer-check-win <adres Studio>` buduje wariant testowy i uruchamia go na Windowsie (`tools/installer-check-win.mjs`, porty 9773 i 9873, folder `%LOCALAPPDATA%\Moonbase\Bridge\installer-check`). Nie dotyka Bridge właściciela na porcie 9473.
- `release.yaml`: zadanie `package` na `ubuntu-24.04` buduje instalator, zadanie `smoke` instaluje go, aktualizuje i usuwa z tożsamością wydania (`--identity release --purge`), szkic wydania dostaje `setup.exe` i `.sha256`.
- `ci.yaml`: testy narzędzi na Linuksie budują prawdziwy instalator przy każdym PR.
- Cały lokalny przebieg: `just package-win URL && just installer-win URL && just smoke-win URL && just installer-check-win URL`.
- **Studio zależy od nazw w wydaniu.** Przycisk „Pobierz Bridge” w Studio czyta najnowsze opublikowane wydanie z GitHuba. Tag musi mieć postać `vX.Y.Z`, a instalator musi się nazywać dokładnie `moonbase-bridge-<wersja>-windows-x64-setup.exe`. Przy innej nazwie przycisk prowadzi tylko do strony wydania.

## Wyniki

- Testy narzędzi: 146 z 146.
- Sprawdzenie wariantu testowego na Windowsie: 96 z 96 w 53 s. Instaluje po cichu do folderu testowego, sprawdza pliki, `SHA256SUMS`, klucz odinstalowania, skróty, plik `.url` i wartość `Run`, uruchamia Bridge ze skrótu na porcie 9773, aktualizuje przy działającym Bridge, wyłącza opcje, startuje z linii poleceń z `Run`, odinstalowuje z `/PURGE`, sprawdza że Bridge-wabik w innym folderze i Bridge właściciela przeżyły, a na końcu skanuje plik Defenderem.
- Pierwszy przebieg znalazł dwa błędy, oba poprawione: argumenty skrótów miały spację na początku, a sprawdzenie szukało skrótu zatrzymania pod nazwą wydania.

## Czego nie sprawdzono

- Strony interaktywne w obu językach i strona końcowa.
- SmartScreen na pobranym pliku.
- Kody wyjścia 3, 4 i 5.
- Windows 10 i ARM64.
- Tożsamość wydania w automacie: zadanie `smoke` w `release.yaml` jeszcze nie ruszyło, bo workflow pada wcześniej.
- Czy zgoda na kamerę pyta ponownie dla nowej ścieżki.

## Decyzje właściciela, które zostały

- Ostateczna ikona (obecna jest zastępcza, kształty z favicony Studio).
- Wysłanie pliku do VirusTotal.
- Podpis kodu.

## Uwaga dla komputera deweloperskiego

Usunięcie danych przy odinstalowaniu (`/PURGE` albo zaznaczona opcja) kasuje cały `%LOCALAPPDATA%\Moonbase\Bridge`, także foldery `dev`, `av-check` i `package-check`. Na komputerze deweloperskim odinstalowuj bez usuwania danych.

## Wydanie 0.1.1 (21 grudnia 2026)

- Właściciel sprawdził instalator ręcznie: „Wszystko działa”.
- Wersja 0.1.1, `main` = c3bc982 (PR #13, jeden commit z drzewem `dev` fc7d2be). CI na PR: wszystkie zadania zielone, także budowa prawdziwego instalatora w testach narzędzi.
- Paczki zbudowane z tego drzewa dla `https://app.moonbasestudio.pl`:
  - zip 73 896 958 B: `check-package` ok, `just smoke-win` ok (wersja 0.1.1, kontrakt 1.14, `stop-bridge.cmd /y` zatrzymuje tylko Bridge ze swojego folderu);
  - instalator 52 332 605 B: `check-installer` ok, `just installer-check-win` 96 z 96.
- Lokalnie: `just lint` czysty, `just test` 1230 z 1230.

## Wydanie 0.2.0 (21 grudnia 2026)

- Właściciel sprawdził scaloną wersję na Windowsie ręcznie przed scaleniem do `main` i ją zatwierdził.
- Wersja 0.2.0, kontrakt 1.17. `main` = 0d17880 (PR #14, „feat: the automatic director, release 0.2.0”, scalony przez rebase), drzewo takie samo jak `dev` 1b21e1c. Wydanie `v0.2.0` opublikowane z celem 0d17880 i oznaczone jako najnowsze: https://github.com/Moonbase-Systems/moonbase-bridge/releases/tag/v0.2.0
- Paczki zbudowane lokalnie w WSL z commitu 7687016 (gałąź `release/0.2.0`, drzewo `main`) dla `https://app.moonbasestudio.pl`. `FFMPEG_WIN_URL` wskazywał lokalną zarchiwizowaną kopię przypiętego zipa BtbN, bo przypięty adres zwraca 404; przypięta suma SHA-256 się zgodziła.
  - zip 75 203 633 B, SHA-256 `7b92997cccbbcd7af7291cf01da5f8d6c7fa69aebf77b9ded203e223ce4c8f75`;
  - instalator 53 274 855 B, SHA-256 `ad63cc2d539879da4257ed4618308e9f916a7294b48742c15ac18e932d453b33`;
  - po publikacji cztery pliki (dwie paczki i dwa `.sha256`) pobrano ponownie z wydania, `sha256sum -c` przeszło.
- Według zgłoszenia budującego (nie sprawdzone osobno): `check-package` ok, `check-installer --zip` ok, `just smoke-win` ok (wersja 0.2.0, kontrakt 1.17, Bridge-wabik przeżył `stop-bridge.cmd`), `just installer-check-win` 96 z 96.
- Lokalnie na scalonym drzewie przed wydaniem: `just lint` czysty, `just test` 1430 przeszło, 18 pominiętych, `cargo deny --all-features --locked check` ok, `just build-win` ok, `cargo check` ARM64 (linux) i `cargo xwin check` (windows) ok.
- CI: PR #14 za pierwszym razem padł na „Test (windows)” przez dwa przekroczenia czasu testów WebView2 w `browser_guard_tests` (`a_download_is_cancelled`, `a_frame_may_only_go_to_web_and_inline_addresses`); po jednym ponowieniu przeszło. CI na `main` po scaleniu: wszystko zielone, także budowy windows-x64, windows-arm64, linux-x64 i linux-arm64.
- Przebieg `Release` na tagu `v0.2.0` padł, jak przy 0.1.0 i 0.1.1, w zadaniu Preflight, w kroku „Studio origin is set and exact”: `STUDIO_ORIGIN` jest puste (zmienna repozytorium nie jest ustawiona), `package-win: no origin given`. Pliki wydania pochodzą więc z budowy lokalnej, nie z tego przebiegu.
- Studio: PR #33 scalony do `main` (b291302) po wydaniu Bridge, zadanie wdrożenia zielone.

### Czego nie sprawdzono (0.2.0)

- Opublikowany instalator na czystym Windowsie.
- Produkcyjne Studio z Bridge 0.2.0.
- Brak Visual C++ Redistributable.
- Pobranie pakietu twarzy z zainstalowanej paczki.
