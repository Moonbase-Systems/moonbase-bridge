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
   sekund. Gdy będzie gotowy, zobaczysz jego ikonę w zasobniku (obok zegara).
4. Otwórz Studio pod adresem {{ORIGINS}}. Jeśli przeglądarka zapyta o dostęp do urządzeń lokalnych
   albo sieci lokalnej, zezwól. Plakietka Bridge w Studio zrobi się zielona. Możesz też otworzyć
   w przeglądarce http://127.0.0.1:9473/health.

Wersja z zipa (bez instalatora)

1. Rozpakuj WSZYSTKO z zipa do stałego folderu, na przykład C:\MoonBase\Bridge. Nie uruchamiaj
   programu z wnętrza zipa. Bez pliku ffmpeg.exe obok moonbase-bridge.exe nie ma transmisji,
   a Windows pamięta zgodę na kamerę osobno dla każdej ścieżki programu.
2. Kliknij dwukrotnie moonbase-bridge.exe i otwórz Studio jak wyżej.

Ikona w zasobniku

Bridge nie ma okna, ale ma ikonę w zasobniku obok zegara. Kliknij ją (lewym lub prawym
przyciskiem), żeby otworzyć menu: wersja i stan Bridge, otwarcie Studio, sprawdzenie aktualizacji,
folder z logami, uruchamianie razem z Windows (tylko w wersji z instalatora), ponowne uruchomienie
i zamknięcie. Gdy trwa transmisja lub nagrywanie, ikona jest czerwona.

W Windows 11 nowa ikona może schować się pod strzałką ^ obok zegara. Przeciągnij ją stamtąd na
pasek zadań, a zostanie na wierzchu. Jeśli jej nie ma, sprawdź Ustawienia > Personalizacja > Pasek
zadań > Inne ikony w zasobniku systemowym.

Jeśli Bridge już działa, a uruchomisz go drugi raz, pojawi się dymek „MoonBase Bridge już działa”
i nic więcej się nie stanie.

Zatrzymanie transmisji z ikony

Gdy Studio się zawiesi, odświeżasz stronę albo ładuje się powoli, możesz przerwać transmisję
z ikony: wybierz „Zatrzymaj transmisję” (a przy nagrywaniu „Zatrzymaj nagrywanie”). Te pozycje
są na górze menu, tylko gdy coś trwa, i nie pytają o potwierdzenie. Działa to bez Studio. Zatrzymanie
nagrywania kończy plik normalnie.

Zamykanie

Wybierz „Zakończ” w menu ikony. Gdy trwa transmisja lub nagrywanie, Bridge zapyta, czy na pewno,
bo zamknięcie urwie transmisję. Możesz też użyć „Zatrzymaj MoonBase Bridge” w menu Start albo
stop-bridge.cmd z folderu programu (zapyta, czy na pewno). Zatrzymuje on tylko Bridge uruchomiony
z tego folderu. Ostatecznie możesz zakończyć moonbase-bridge.exe w Menedżerze zadań.

Aktualizacja

Wersja z instalatorem: Bridge sprawdza po dwóch minutach od startu, a potem raz na dobę, czy jest
nowsze wydanie. Gdy jest, pojawi się dymek, a ikona dostanie pomarańczową kropkę. Wybierz
„Zainstaluj aktualizację” w menu ikony: Bridge pobiera instalator, sprawdza jego sumę kontrolną,
zamyka się, a instalator wymienia pliki i uruchamia nową wersję. Nie trzeba nic więcej klikać.
Dane zostają. Aktualizacja nie rusza trwającej transmisji ani nagrywania: dopóki coś trwa, Bridge
odmówi instalacji. Zainstaluj ją po zakończeniu. Możesz też sprawdzić ręcznie: „Sprawdź
aktualizacje”.

Wersja z zipa: Bridge tylko pokazuje, że jest nowa wersja, a „Pobierz wersję ... ze strony” otwiera
stronę wydania. Zamknij Bridge i rozpakuj nowy zip do folderu.

Prywatność

Sprawdzanie aktualizacji łączy się raz na dobę z GitHub (api.github.com). GitHub widzi wtedy Twój
adres IP i wersję Bridge, jak przy każdym połączeniu. Bridge nie wysyła nic poza tym. Żeby wyłączyć
automatyczne sprawdzanie, uruchom moonbase-bridge.exe z opcją --no-update-check (w instalatorze
dopisz ją do skrótu w polu „Cel”). Ręczne „Sprawdź aktualizacje” nadal działa. Opcja --no-tray
wyłącza ikonę i wszystkie sprawdzenia.

Usunięcie

Ustawienia > Aplikacje > MoonBase Bridge > Odinstaluj. Odinstalowanie może też usunąć dane
w %LOCALAPPDATA%\MoonBase\Bridge. Nagrania w folderze Wideo\MoonBase zostają zawsze. Wersję
z zipa usuniesz, kasując jej folder.

Dobrze wiedzieć

- Program jest na licencji MIT lub Apache-2.0, do wyboru (pliki LICENSE-MIT.txt
  i LICENSE-APACHE.txt).
- Aktualizacja z ikony nie jest podpisana cyfrowo. Plik sprawdza suma kontrolna z tego samego
  wydania, więc wykrywa uszkodzenie, ale nie jego autora.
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

Tray icon

Bridge has no window, but it has an icon in the notification area next to the clock. Click it (left
or right button) to open the menu: version and state of Bridge, open Studio, check for updates,
logs folder, start with Windows (installer version only), restart and quit. While a stream or a
recording runs, the icon is red.

In Windows 11 a new icon may hide under the ^ arrow next to the clock. Drag it from there to the
taskbar and it stays visible. If it is not there, check Settings > Personalization > Taskbar >
Other system tray icons.

If Bridge already runs and you start it again, a balloon says "MoonBase Bridge is already running"
and nothing else happens.

Stop the stream from the icon

If Studio hangs, you refresh the page, or it loads slowly, you can stop the stream from the icon:
choose "Stop stream" (and for a recording "Stop recording"). These items are at the top of the
menu, only while something runs, and do not ask for confirmation. They work without Studio.
Stopping a recording finishes the file normally.

Quit

Choose "Quit" in the icon menu. While a stream or a recording runs, Bridge asks first, because
quitting cuts it off. You can also use "Stop MoonBase Bridge" in the Start menu, or stop-bridge.cmd
in the program folder (it asks first). It stops only the Bridge that runs from that folder. As a
last resort, end moonbase-bridge.exe in Task Manager.

Update

Installer version: Bridge checks two minutes after it starts, then once a day, whether a newer
release exists. If so, a balloon appears and the icon gets an amber dot. Choose "Install update" in
the icon menu: Bridge downloads the installer, checks its checksum, closes, and the installer
replaces the files and starts the new version. You do not need to click anything else. Your data
stays. An update never touches a running stream or recording: while one runs, Bridge refuses to
install. Install it afterwards. You can also check by hand with "Check for updates".

Zip version: Bridge only shows that a new version exists, and "Get version ... from the website"
opens the release page. Close Bridge and extract the new zip over the folder.

Privacy

The update check connects once a day to GitHub (api.github.com). GitHub sees your IP address and
the Bridge version, as with any connection. Bridge sends nothing else. To turn the automatic check
off, start moonbase-bridge.exe with the --no-update-check option (for the installer version, add
it to the shortcut's "Target" field). The manual "Check for updates" still works. The --no-tray
option turns off the icon and all checks.

Removal

Settings > Apps > MoonBase Bridge > Uninstall. The uninstaller can also remove the data in
%LOCALAPPDATA%\MoonBase\Bridge. Recordings in the Videos\MoonBase folder are always kept. For
the zip version, delete its folder.

Good to know

- The program is under MIT or Apache-2.0, at your option (files LICENSE-MIT.txt and
  LICENSE-APACHE.txt).
- An update from the icon is not signed either. The checksum from the same release shows damage
  to the file, not who made it.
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
