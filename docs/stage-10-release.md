# Etap 10 (f): pakiet wydania dla Windows

Przygotowanie pakietu `moonbase-bridge-<wersja>-windows-x64.zip`. Zapis z 16–21 grudnia 2026, sprzed pierwszego wydania. **Od tego czasu:** wydania 0.1.0 do 0.3.0 są na GitHubie, doszedł instalator ([stage-11-installer.md](./stage-11-installer.md)) i ikona w zasobniku ([stage-11-tray.md](./stage-11-tray.md)). Jak robić wydanie: [releasing.md](./releasing.md).

## Stan wyjściowy

- **Wersja z `autobuild-2026-12-03-12-48` zniknęła, jak przewidziano** (adres zwraca 404, pakiety buduje się z zachowanej kopii przez `FFMPEG_WIN_URL`). Opis z 16 grudnia: BtbN trzyma 14 ostatnich dziennych buildów i ostatni build każdego miesiąca. Ten tag jest dziś czternasty. Następny build (około 12:45 UTC 17 grudnia) usuwa jego wydanie, a `just fetch-ffmpeg-win` przestaje działać w świeżym checkoucie i w CI. Zip trzeba pobrać wcześniej i trzymać poza repozytoriami.
- **Exe z buildu debug nie ruszy na czystym Windowsie.** Importuje `VCRUNTIME140.dll`, która jest częścią Visual C++ Redistributable, a nie Windowsa. Pakiet linkuje CRT statycznie (`+crt-static`).
- **Czcionki.** Inter, Roboto i Arimo mają licencję OFL 1.1 (tabele nazw wszystkich 12 plików). Żadna nie deklaruje Reserved Font Name. Dawne zdanie w `docs/stage-7-render.md` jest już poprawione w tym samym pliku.
- **Repozytorium jest publiczne i nie miało licencji** (od 21 grudnia 2026 ma `MIT OR Apache-2.0`, decyzja 6 niżej). Artefakty workflowu publicznego repozytorium może pobrać każdy użytkownik GitHuba. Po scaleniu do `main` zadanie `build` wydawałoby kompresor i czcionki bez informacji o licencjach, więc dostają teraz `THIRD-PARTY-NOTICES.txt`.

## Decyzje

- **Pakiet:** jeden folder o nazwie zipa.

| Plik | Skąd |
| --- | --- |
| `moonbase-bridge.exe` | build release, statyczne CRT, adres Studio wkompilowany |
| `ffmpeg.exe` | przypięty, sprawdzony SHA-256 |
| `stop-bridge.cmd` | zamyka Bridge |
| `README.txt` | po polsku, potem po angielsku |
| `THIRD-PARTY-NOTICES.txt` | `.txt`, bo Windows otwiera go podwójnym kliknięciem |
| `licenses/FFmpeg-LICENSE.txt` | GPLv3 z tego samego zipa FFmpeg |
| `licenses/Rust-COPYRIGHT-library.html` | z toolchainu Rust, pokrywa bibliotekę standardową |
| `SHA256SUMS` | każdy inny plik w folderze |

  Obok zipa leży `<nazwa>.zip.sha256`. Suma kontrolna pokazuje uszkodzenie, nie autorstwo. Autorstwo daje tylko podpis.
- **Podwójne kliknięcie:** nic się nie pojawia. Bridge startuje w tle i przed otwarciem portu sprawdza kodeki, więc plakietka w Studio może zapalić się po kilku sekundach. Sukces widać na plakietce Bridge w Studio i pod `http://127.0.0.1:9473/health`. Drugie kliknięcie powinno zakończyć się samo, bo port jest zajęty (do sprawdzenia w kroku 9). Niepodpisane pliki mogą trafić na SmartScreen. Smart App Control, gdzie jest włączony, blokuje nieznane niepodpisane programy bez wyjątku dla jednego z nich.
- **Zamykanie** (stan przed 0.3.0; dziś jest „Zakończ” w menu ikony, a `stop-bridge.cmd` zamyka tylko Bridge ze swojego folderu): README mówił, że nie ma okna ani ikony w zasobniku, i wskazywał `stop-bridge.cmd`. Skrypt pyta, a potem wykonuje `taskkill /F`. `/F` jest potrzebne, bo proces bez okna nie dostaje komunikatu zamknięcia. Trwająca transmisja urwie się od razu. Job Object kończy też `ffmpeg`. Odrzucone: okno konsoli (sprzeczne z ADR-001, zaznaczenie tekstu może zablokować zapis logów) i ikona w zasobniku (poza zakresem).
- **Adres Studio w produkcji:** zmienna czasu budowy `MOONBASE_BRIDGE_DEFAULT_ORIGINS` zastępuje domyślne adresy deweloperskie w exe. `--origin` i `MOONBASE_BRIDGE_ORIGIN` nadal wygrywają. `just package-win https://…` buduje pakiet właściwy. `just package-win` bez adresu buduje pakiet `-dev`, który działa tylko z `localhost:3000`. Bridge porównuje adresy bajt po bajcie, więc końcowy ukośnik zablokowałby Studio. Narzędzie odrzuca wszystko, co nie jest dokładnie `new URL(o).origin`.
- **Aktualność informacji o licencjach:** `just lint` porównuje ręczną część z jej źródłami oraz listę crate'ów z `cargo tree` i `Cargo.lock`. CI generuje cały plik przez cargo-about i porównuje.
- **Narzędzia:** Node bez pakietów npm, jak `tools/av-check.mjs`. Wynik trafia do `target/package/`.

## Kroki

1. Ten dokument i `typos.toml`.
2. Adres Studio z czasu budowy (`cli.rs`).
3. `THIRD-PARTY-NOTICES.txt`, `about.toml`, `tools/notices.mjs`.
4. Zadanie `notices` w CI.
5. `tools/package-win.mjs` i `tools/check-package.mjs` z testami.
6. `just package-win` i `just assemble-win`.
7. `tools/smoke-win.mjs` i `just smoke-win`.
8. `release.yaml` (szkic wydania po tagu `v*`), notices w `ci.yaml`, README.
9. Sprawdzenie na Windowsie: automatyczna część zrobiona, reszta niżej.
10. Link do pobrania w Studio (osobne zadanie).

## Wynik na Linuksie

Kroki 1 do 8 zrobione na Linuksie (cross-build przez cargo-xwin). Nic nie uruchomiono na Windowsie.

- `just package-win https://studio.example` i `just package-win` przechodzą sprawdzenie `tools/check-package.mjs`. Zip jest powtarzalny: dwa złożenia z tego samego exe dają ten sam SHA-256.
- Exe z `+crt-static` importuje tylko biblioteki systemowe (kernel32, d3d11, mfplat i podobne), bez `vcruntime*`, `msvcp*` i `api-ms-win-crt-*`. Podsystem 2, x64.
- **Celowa porażka.** Ten sam build bez `+crt-static`, potem `just assemble-win`: sprawdzenie kończy się kodem 1 z komunikatami `moonbase-bridge.exe imports vcruntime140.dll` i `imports api-ms-win-crt-*.dll (heap, locale, math, runtime, stdio, string)`. Po przywróceniu flagi pakiet przechodzi.
- **Odstępstwo od planu.** Generator cargo-about nie znajduje plików licencji pisanych małymi literami (`license-mit` w 12 crate'ach `windows*`) ani niestandardnego pliku `libm`. Zamiast dopisywać je do ręcznej listy, `about.toml` ma dla nich wpisy `clarify` z sumą kontrolną pliku: zmieniony plik zatrzymuje generowanie. Ręcznie zostają tylko `harfrust`, `profiling` i `spirv`.

## Wynik na Windows (17 grudnia 2026)

`just package-win` i `just smoke-win` na Windows 11, pakiet `-dev` z rozpakowanego zipa, port 9673: wszystkie sprawdzenia przeszły.

- Bridge z pakietu odpowiada z wersją `0.1.0` i znajduje `ffmpeg.exe` z własnego folderu.
- Wbudowany adres Studio jest wpuszczany, obcy nie.
- Druga instancja na tym samym porcie sama się kończy, a pierwsza działa dalej.
- **Zmiana:** gdy Bridge nie może wystartować, powód trafia do logu („bridge cannot run and exits”). Wcześniej szedł tylko na stderr, którego wersja release nie pokazuje.

## Czego nie sprawdzono

- Na Windowsie: podwójne kliknięcie, `stop-bridge.cmd`, SmartScreen dla plików ze zipa, czysty komputer bez narzędzi programisty, Bridge na runnerze GitHuba bez GPU.
- Czy każdy z 91 wpisów `scripts.d` BtbN przypina swoje źródło. Przeczytano tylko x264.
- Tego, jak przeglądarki pytają dziś o dostęp do sieci lokalnej.
- Punkty GPL pochodzą z licencji, FSF FAQ i ffmpeg.org. To nie jest porada prawna.
- Workflow `release.yaml` ruszył na czterech tagach (0.1.0 do 0.3.0) i za każdym razem padł w Preflight, bo zmienna `STUDIO_ORIGIN` nie jest ustawiona. Dalszych zadań nikt nie sprawdził.

## Nagłówki produkcyjne Studio (19 grudnia 2026)

Poprawione w Studio na `dev` 16 grudnia (`config/security.ts`). Sprawdzone 19 grudnia na buildzie produkcyjnym zbudowanym jak w Dockerfile (warstwa `moonbase-core` z GitHuba), uruchomionym lokalnie na porcie 3100:

- `Permissions-Policy`: `camera=(self), display-capture=(self), fullscreen=(self), microphone=(self)`.
- `Content-Security-Policy`: `img-src 'self' data: blob: https: http://127.0.0.1:9473`, bez `connect-src`, więc `fetch` i WebSocket do Bridge nie są ograniczone.
- **`upgrade-insecure-requests` nie dotyka Bridge.** W Chromium 160 (headless) `fetch` do `/health`, obraz `/program.mjpeg` i WebSocket `/ws` na `127.0.0.1:9473` zostały na `http`/`ws`. Obraz z innego hosta (`http://example.test`) poszedł na `https`, więc dyrektywa działała.

Nie sprawdzono: Firefoksa i Safari, prawdziwej strony HTTPS (strona testowa była na `http`, a przeglądarka może traktować adres lokalny inaczej ze strony HTTPS) i pytania przeglądarki o dostęp do sieci lokalnej, połączenia z Bridge, który wpuszcza adres produkcyjny.

## Poza etapem

- Łagodne zamknięcie przez nazwane zdarzenie w `shutdown.rs` (wymaga `unsafe` i odbioru na Windowsie). Od 0.3.0 łagodnie zamyka „Zakończ” w menu ikony.
- Pakiety arm64 i Linux.

## Decyzje właściciela

Stan na 25 grudnia 2026: punkty 1, 2, 3, 5 i 6 są rozstrzygnięte (wydania na GitHubie, adres `https://app.moonbasestudio.pl` wkompilowany lokalnie, bo zmiennej `STUDIO_ORIGIN` nie ustawiono, wersję zmienia się przy każdym wydaniu, licencja wybrana). Punkt 4: pliki wychodzą bez podpisu, a płatny certyfikat jest poza zakresem (decyzja z 26 grudnia 2026). Otwarte: 7 do 11.

1. **Zgoda na publikację** i kto wypycha tag `v*`.
2. **Hosting:** wydania tego publicznego repozytorium (wystarczy token workflowu) albo inny serwer (wymaga sekretu). Potem adres dla Studio.
3. **Produkcyjny adres Studio** jako zmienna `STUDIO_ORIGIN` i sprawdzenie pytania przeglądarki o sieć lokalną na tym adresie.
4. **Podpisywanie kodu:** certyfikat lub usługa, albo zgoda na ostrzeżenia Windowsa.
5. **Wersja:** workspace ma `0.1.0`.
6. **Licencja samego Bridge:** zdecydowano 21 grudnia 2026: `MIT OR Apache-2.0` (pliki `LICENSE-MIT` i `LICENSE-APACHE`, w pakiecie jako `.txt`). Wersja v0.1.0 wychodzi niepodpisana. Licencja nie ogranicza praw z GPL do FFmpeg.
7. **Binarka FFmpeg:** hostować przypięty zip (`FFMPEG_WIN_URL`) czy przypiąć nowszy (np. `autobuild-2026-11-30-12-45`, `n8.1.3-1018-g945159fc5b`, binarka, której etap 9 nie mierzył).
8. **Źródła FFmpeg (GPLv3):** kto rozdaje `ffmpeg.exe`, musi dać pełne pasujące źródła, także bibliotek. Inny serwer jest dozwolony z jasnym opisem, ale musi działać tak długo, jak oferowana jest binarka. Linki zależą od osób trzecich, własne archiwum jest bezpieczniejsze. `download.sh` BtbN zbiera biblioteki, ale uruchamia ich obraz Dockera, więc żaden krok agenta tego nie robi.
9. **Środowisko Microsoftu:** Microsoft pozwala redystrybuować je tylko licencjonowanym użytkownikom Visual Studio. Build release używa runnera Windows z GitHuba. Trzeba potwierdzić, że warunki to pokrywają.
10. **Patenty H.264 i AAC:** nie oceniano.
11. **Pakiety arm64 i Linux:** teraz czy później. Ten plan obejmuje tylko x64.
