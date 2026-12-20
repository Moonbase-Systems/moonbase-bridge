MoonBase Bridge {{VERSION}} dla Windows (x64)
=============================================

{{KIND}}

MoonBase Bridge to mały program, który działa na Twoim komputerze obok MoonBase Studio. Studio
w przeglądarce edytuje projekt, a Bridge otwiera kamery, mikrofony i ekrany oraz wysyła
transmisję przez FFmpeg.

Uruchomienie

1. Rozpakuj WSZYSTKO z zipa do stałego folderu, na przykład C:\MoonBase\Bridge. Nie uruchamiaj
   programu z wnętrza zipa. Bez pliku ffmpeg.exe obok moonbase-bridge.exe nie ma transmisji,
   a Windows pamięta zgodę na kamerę osobno dla każdej ścieżki programu.
2. Kliknij dwukrotnie moonbase-bridge.exe. Nie pojawi się żadne okno i to jest normalne. Bridge
   startuje w tle i przed otwarciem portu sprawdza kodeki, więc może to potrwać kilka sekund.
3. Otwórz Studio pod adresem {{ORIGINS}}. Jeśli przeglądarka zapyta o dostęp do urządzeń lokalnych
   albo sieci lokalnej, zezwól. Plakietka Bridge w Studio zrobi się zielona. Możesz też otworzyć
   w przeglądarce http://127.0.0.1:9473/health.

Zamykanie

Bridge nie ma okna ani ikony w zasobniku. Zatrzymaj najpierw transmisję w Studio, a potem
uruchom stop-bridge.cmd (zapyta, czy na pewno) albo zakończ moonbase-bridge.exe w Menedżerze
zadań. Zamknięcie jest natychmiastowe: trwająca transmisja się urwie.

Dobrze wiedzieć

- Program jest na licencji MIT lub Apache-2.0, do wyboru (pliki LICENSE-MIT.txt
  i LICENSE-APACHE.txt).
- Program nie jest podpisany. Jeśli Windows pokaże „System Windows ochronił ten komputer”, kliknij
  „Więcej informacji”, a potem „Uruchom mimo to”. Po pobraniu zipa możesz przed rozpakowaniem
  kliknąć go prawym przyciskiem, wybrać Właściwości i zaznaczyć „Odblokuj”. Gdzie jest włączona
  Inteligentna kontrola aplikacji, niepodpisane programy są blokowane i nie ma wyjątku dla
  jednego z nich.
- Dzienniki: %LOCALAPPDATA%\MoonBase\Bridge\logs
- Kamery i mikrofony: Ustawienia Windows, Prywatność, dostęp dla aplikacji klasycznych.
- Usunięcie: skasuj folder z programem i %LOCALAPPDATA%\MoonBase\Bridge.
- Licencje: THIRD-PARTY-NOTICES.txt i folder licenses. ffmpeg.exe jest na licencji GPLv3, źródła
  podano w THIRD-PARTY-NOTICES.txt.
- Sumy kontrolne: SHA256SUMS. Pokazują uszkodzenie pliku, nie jego autora.

--------------------------------------------------------------------------------

MoonBase Bridge {{VERSION}} for Windows (x64)

{{KIND_EN}}

MoonBase Bridge is a small program that runs on your computer next to MoonBase Studio. Studio, in
the browser, edits the project. Bridge opens cameras, microphones and screens, and sends the
stream through FFmpeg.

Start

1. Extract EVERYTHING from the zip to a permanent folder, for example C:\MoonBase\Bridge. Do not
   run the program from inside the zip. Without ffmpeg.exe beside moonbase-bridge.exe there is no
   streaming, and Windows keeps its camera consent per program path.
2. Double click moonbase-bridge.exe. No window opens; that is normal. Bridge starts in the
   background and tests the encoders before it opens its port, so it can take some seconds.
3. Open Studio at {{ORIGINS}}. If the browser asks for access to local devices or the local
   network, allow it. The Bridge badge in Studio turns green. You can also open
   http://127.0.0.1:9473/health in a browser.

Quit

Bridge has no window and no tray icon. Stop the stream in Studio first, then run stop-bridge.cmd
(it asks first) or end moonbase-bridge.exe in Task Manager. It closes at once: a running stream
is cut.

Good to know

- The program is under MIT or Apache-2.0, at your option (files LICENSE-MIT.txt and
  LICENSE-APACHE.txt).
- The program is not signed. If Windows shows "Windows protected your PC", click "More info", then
  "Run anyway". If you downloaded the zip, you can right-click it before unpacking, choose
  Properties and tick "Unblock". Where Smart App Control is on, unsigned programs are blocked and
  there is no exception for one program.
- Logs: %LOCALAPPDATA%\MoonBase\Bridge\logs
- Cameras and microphones: Windows Settings, Privacy, access for desktop apps.
- To remove it: delete the folder and %LOCALAPPDATA%\MoonBase\Bridge.
- Licenses: THIRD-PARTY-NOTICES.txt and the licenses folder. ffmpeg.exe is under the GPLv3; its
  source is named in THIRD-PARTY-NOTICES.txt.
- Checksums: SHA256SUMS. They show damage to a file, not who made it.
