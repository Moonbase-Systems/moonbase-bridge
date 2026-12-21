MoonBase Bridge {{VERSION}} dla Windows (x64)
=============================================

{{KIND}}

MoonBase Bridge to mały program, który działa na Twoim komputerze obok MoonBase Studio. Studio
w przeglądarce edytuje projekt, a Bridge otwiera kamery, mikrofony i ekrany oraz wysyła
transmisję przez FFmpeg.

Instalacja (zalecana)

1. Uruchom plik moonbase-bridge-{{VERSION}}-windows-x64-setup.exe. Instalator działa dla Twojego
   konta i nie potrzebuje praw administratora. Program trafia do
   %LOCALAPPDATA%\Programs\MoonBase Bridge.
2. Instalator robi skróty w menu Start. Możesz też zaznaczyć skrót na pulpicie oraz uruchamianie
   razem z Windows.
3. Uruchamiaj Bridge z menu Start (MoonBase Bridge). Nie pojawi się żadne okno i to jest normalne.
   Bridge startuje w tle i przed otwarciem portu sprawdza kodeki, więc może to potrwać kilka
   sekund.
4. Otwórz Studio pod adresem {{ORIGINS}}. Jeśli przeglądarka zapyta o dostęp do urządzeń lokalnych
   albo sieci lokalnej, zezwól. Plakietka Bridge w Studio zrobi się zielona. Możesz też otworzyć
   w przeglądarce http://127.0.0.1:9473/health.

Wersja z zipa (bez instalatora)

1. Rozpakuj WSZYSTKO z zipa do stałego folderu, na przykład C:\MoonBase\Bridge. Nie uruchamiaj
   programu z wnętrza zipa. Bez pliku ffmpeg.exe obok moonbase-bridge.exe nie ma transmisji,
   a Windows pamięta zgodę na kamerę osobno dla każdej ścieżki programu.
2. Kliknij dwukrotnie moonbase-bridge.exe i otwórz Studio jak wyżej.

Zamykanie

Bridge nie ma okna ani ikony w zasobniku. Zatrzymaj najpierw transmisję w Studio. Potem wybierz
w menu Start „Zatrzymaj MoonBase Bridge” albo uruchom stop-bridge.cmd z folderu programu (zapyta,
czy na pewno). Zatrzymuje on tylko Bridge uruchomiony z tego folderu. Możesz też zakończyć
moonbase-bridge.exe w Menedżerze zadań. Zamknięcie jest natychmiastowe: trwająca transmisja się
urwie.

Aktualizacja

Uruchom nowy instalator. Zamknie on działający Bridge (trwająca transmisja się urwie) i zachowa
Twoje dane. Wersję z zipa wymień, rozpakowując nowy zip do folderu po zamknięciu Bridge.

Usunięcie

Ustawienia > Aplikacje > MoonBase Bridge > Odinstaluj. Odinstalowanie może też usunąć dane
w %LOCALAPPDATA%\MoonBase\Bridge. Nagrania w folderze Wideo\MoonBase zostają zawsze. Wersję
z zipa usuniesz, kasując jej folder.

Dobrze wiedzieć

- Program jest na licencji MIT lub Apache-2.0, do wyboru (pliki LICENSE-MIT.txt
  i LICENSE-APACHE.txt).
- Program nie jest podpisany. Jeśli Windows pokaże „System Windows ochronił ten komputer”, kliknij
  „Więcej informacji”, a potem „Uruchom mimo to”. Po pobraniu pliku przeglądarka też może ostrzec,
  że jest rzadko pobierany; wybierz „Zachowaj”. Po pobraniu zipa możesz przed rozpakowaniem kliknąć
  go prawym przyciskiem, wybrać Właściwości i zaznaczyć „Odblokuj”. Gdzie jest włączona Inteligentna
  kontrola aplikacji, niepodpisane programy są blokowane i nie ma wyjątku dla jednego z nich.
- Realizator może, gdy poprosi o to Studio, pobrać pakiet wykrywania twarzy (ok. 84 MB z github.com i
  raw.githubusercontent.com: ONNX Runtime 1.31.0 firmy Microsoft na licencji MIT i model UltraFace
  na licencji MIT) do %LOCALAPPDATA%\MoonBase\Bridge\modules. Bridge pobiera go dopiero po
  kliknięciu w Studio. Usunięcie danych przy odinstalowaniu usuwa też ten pakiet.
- Dzienniki: %LOCALAPPDATA%\MoonBase\Bridge\logs
- Kamery i mikrofony: Ustawienia Windows, Prywatność, dostęp dla aplikacji klasycznych.
- Licencje: THIRD-PARTY-NOTICES.txt i folder licenses. ffmpeg.exe jest na licencji GPLv3, źródła
  podano w THIRD-PARTY-NOTICES.txt.
- Sumy kontrolne: SHA256SUMS. Pokazują uszkodzenie pliku, nie jego autora.

--------------------------------------------------------------------------------

MoonBase Bridge {{VERSION}} for Windows (x64)

{{KIND_EN}}

MoonBase Bridge is a small program that runs on your computer next to MoonBase Studio. Studio, in
the browser, edits the project. Bridge opens cameras, microphones and screens, and sends the
stream through FFmpeg.

Install (recommended)

1. Run moonbase-bridge-{{VERSION}}-windows-x64-setup.exe. The installer works for your account
   and needs no administrator rights. The program goes to
   %LOCALAPPDATA%\Programs\MoonBase Bridge.
2. The installer makes Start menu shortcuts. You can also tick a desktop shortcut and starting
   with Windows.
3. Start Bridge from the Start menu (MoonBase Bridge). No window opens; that is normal. Bridge
   starts in the background and tests the encoders before it opens its port, so it can take some
   seconds.
4. Open Studio at {{ORIGINS}}. If the browser asks for access to local devices or the local
   network, allow it. The Bridge badge in Studio turns green. You can also open
   http://127.0.0.1:9473/health in a browser.

Zip version (no installer)

1. Extract EVERYTHING from the zip to a permanent folder, for example C:\MoonBase\Bridge. Do not
   run the program from inside the zip. Without ffmpeg.exe beside moonbase-bridge.exe there is no
   streaming, and Windows keeps its camera consent per program path.
2. Double click moonbase-bridge.exe and open Studio as above.

Quit

Bridge has no window and no tray icon. Stop the stream in Studio first. Then choose "Stop
MoonBase Bridge" in the Start menu, or run stop-bridge.cmd from the program folder (it asks
first). It stops only the Bridge that runs from that folder. You can also end moonbase-bridge.exe
in Task Manager. It closes at once: a running stream is cut.

Update

Run the new installer. It closes the running Bridge (a running stream is cut) and keeps your
data. For the zip version, close Bridge and extract the new zip over the folder.

Removal

Settings > Apps > MoonBase Bridge > Uninstall. The uninstaller can also remove the data in
%LOCALAPPDATA%\MoonBase\Bridge. Recordings in the Videos\MoonBase folder are always kept. For
the zip version, delete its folder.

Good to know

- The program is under MIT or Apache-2.0, at your option (files LICENSE-MIT.txt and
  LICENSE-APACHE.txt).
- The program is not signed. If Windows shows "Windows protected your PC", click "More info", then
  "Run anyway". The browser may also warn that the file is rarely downloaded; choose "Keep". If you
  downloaded the zip, you can right-click it before unpacking, choose Properties and tick "Unblock".
  Where Smart App Control is on, unsigned programs are blocked and there is no exception for one
  program.
- The director can, when Studio asks for it, download the face detection package (about 84 MB from
  github.com and raw.githubusercontent.com: ONNX Runtime 1.31.0 by Microsoft under the MIT license
  and the UltraFace model under the MIT license) to %LOCALAPPDATA%\MoonBase\Bridge\modules.
  Bridge downloads it only after you click in Studio. Removing the data when you uninstall removes this
  package too.
- Logs: %LOCALAPPDATA%\MoonBase\Bridge\logs
- Cameras and microphones: Windows Settings, Privacy, access for desktop apps.
- Licenses: THIRD-PARTY-NOTICES.txt and the licenses folder. ffmpeg.exe is under the GPLv3; its
  source is named in THIRD-PARTY-NOTICES.txt.
- Checksums: SHA256SUMS. They show damage to a file, not who made it.
