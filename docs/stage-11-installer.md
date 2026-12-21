# Etap 11: instalator Windows

Plan: `plans-stage10/installer-plan.md` (poza repozytorium). Decyzja techniczna: ADR-015 w [decisions.md](./decisions.md).

## Decyzje

- Właściciel poprosił o instalator 21 grudnia 2026. Wcześniej trzeba było samemu zrobić folder i wrzucić tam pliki z zipa.
- Wartości domyślne wybrał prowadzący i właściciel może je zmienić:
  - instalacja dla użytkownika, bez uprawnień administratora,
  - skrót na pulpicie: włączony,
  - autostart: wyłączony,
  - po instalacji: uruchom Bridge i otwórz Studio (włączone),
  - bez strony z licencją,
  - zip zostaje obok instalatora,
  - domyślne ikony NSIS,
  - pierwsza wersja z instalatorem: 0.1.1,
  - wydawca: Moonbase Systems.

## Co robi instalator

- Kopiuje pliki z paczki do `%LOCALAPPDATA%\Programs\MoonBase Bridge`.
- Zapisuje wpis odinstalowania w `HKCU`, skróty w menu Start (Bridge, zatrzymanie Bridge, Studio), a na życzenie skrót na pulpicie i autostart.
- Przy aktualizacji zamyka Bridge z tego samego folderu. Strumień się przerywa, dane zostają.
- Odinstalowanie usuwa program. Dane (logi, zasoby) zostają, chyba że wybierzesz ich usunięcie lub podasz `/PURGE`. Nagrania zostają zawsze.
- Teksty po polsku lub angielsku, zależnie od języka Windows.

## Jak jest budowany i sprawdzany

- `just installer-win <adres Studio>` buduje `setup.exe` i `.sha256` w `target/package` z najnowszego zipa. Potrzebne: `sudo apt-get install -y nsis=3.09-4ubuntu1 7zip`.
- Budowanie sprawdza paczkę, wersję NSIS i skrót stuba. Potem `tools/check-installer.mjs` otwiera gotowy plik i porównuje jego zawartość z zipem bajt po bajcie.
- `just installer-check-win <adres Studio>` buduje wariant testowy i uruchamia go na Windowsie (`tools/installer-check-win.mjs`, porty 9773 i 9873, folder `%LOCALAPPDATA%\MoonBase\Bridge\installer-check`). Nie dotyka Bridge właściciela na porcie 9473.
- `release.yaml`: zadanie `package` na `ubuntu-24.04` buduje instalator, zadanie `smoke` instaluje go, aktualizuje i usuwa z tożsamością wydania (`--identity release --purge`), szkic wydania dostaje `setup.exe` i `.sha256`.
- `ci.yaml`: testy narzędzi na Linuksie budują prawdziwy instalator przy każdym PR.
- Cały lokalny przebieg: `just package-win URL && just installer-win URL && just smoke-win URL && just installer-check-win URL`.

## Wyniki

- Testy narzędzi: 146 z 146.
- Sprawdzenie wariantu testowego na Windowsie: 96 z 96 w 53 s. Instaluje po cichu do folderu testowego, sprawdza pliki, `SHA256SUMS`, klucz odinstalowania, skróty, plik `.url` i wartość `Run`, uruchamia Bridge ze skrótu na porcie 9773, aktualizuje przy działającym Bridge, wyłącza opcje, startuje z linii poleceń z `Run`, odinstalowuje z `/PURGE`, sprawdza że Bridge-wabik w innym folderze i Bridge właściciela przeżyły, a na końcu skanuje plik Defenderem.
- Pierwszy przebieg znalazł dwa błędy, oba poprawione: argumenty skrótów miały spację na początku, a sprawdzenie szukało skrótu zatrzymania pod nazwą wydania.

## Czego nie sprawdzono

- Strony interaktywne w obu językach i strona końcowa.
- SmartScreen na pobranym pliku.
- Kody wyjścia 3, 4 i 5.
- Windows 10 i ARM64.
- Tożsamość wydania (tylko w CI, przy pierwszym tagu).
- Czy zgoda na kamerę pyta ponownie dla nowej ścieżki.

## Decyzje właściciela, które zostały

- Ikona.
- Wysłanie pliku do VirusTotal.
- Podpis kodu.

## Uwaga dla komputera deweloperskiego

Usunięcie danych przy odinstalowaniu (`/PURGE` albo zaznaczona opcja) kasuje cały `%LOCALAPPDATA%\MoonBase\Bridge`, także foldery `dev`, `av-check` i `package-check`. Na komputerze deweloperskim odinstalowuj bez usuwania danych.
