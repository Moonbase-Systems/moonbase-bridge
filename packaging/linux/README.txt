Moonbase Bridge {{VERSION}} dla Linuksa
=======================================

{{KIND}}

Moonbase Bridge to mały program, który działa na Twoim komputerze obok Moonbase Studio. Studio
w przeglądarce edytuje projekt, a Bridge otwiera kamery, mikrofony i ekrany oraz wysyła
transmisję przez FFmpeg.

Wymagania

- glibc {{GLIBC}} lub nowszy: Ubuntu 24.04, Fedora 40, Debian 13, aktualny Arch.
- PipeWire i sterownik Vulkan (są w zwykłym pulpicie).
- ffmpeg 6.0 lub nowszy z koderami libx264 i aac:
  Ubuntu, Debian:  sudo apt install ffmpeg
  Arch:            sudo pacman -S ffmpeg
  Fedora:          ffmpeg-free nie ma libx264. Włącz RPM Fusion (https://rpmfusion.org/Configuration),
                   potem: sudo dnf swap ffmpeg-free ffmpeg --allowerasing

Instalacja

1. W rozpakowanym folderze uruchom: ./install.sh
   Bez sudo. Program trafia do ~/.local, pojawia się w menu programów. Skrypt niczego nie pobiera
   i mówi, czego brakuje.
2. Uruchom „Moonbase Bridge” z menu programów. Nie pojawi się żadne okno. Ikona jest w zasobniku
   (GNOME pokazuje ją tylko z rozszerzeniem AppIndicator).
3. Otwórz Studio pod adresem {{ORIGINS}}. Jeśli przeglądarka zapyta o dostęp do sieci lokalnej,
   zezwól. Możesz też otworzyć http://127.0.0.1:9473/health.

Strony internetowe (źródło „Przeglądarka”, tylko procesory x64)

Silnika stron nie ma w paczce. Bridge pobiera go, gdy poprosisz o to w Studio: 340 MB do pobrania,
330 MB na dysku (~/.local/share/moonbase/bridge/modules). Dźwięk strony włącza się w Studio, a gra tylko
w programie. Strona nie odtwarza H.264 ani AAC. install.sh mówi, których bibliotek systemu brakuje
silnikowi.

Pobrany silnik aktualizuje się sam, nigdy podczas transmisji ani nagrania. Raz na dobę Bridge pyta
o nową wersję GitHub, który widzi wtedy adres IP i wersję Bridge. W Studio (zakładka Pakiety) możesz
wybrać starszą wersję, wtedy aktualizacji nie ma. Wyłącza je też opcja --no-update-check.

Ubuntu 23.10 i nowsze nie pozwala programom na piaskownicę, a silnik bez niej nie działa. Zgoda dla
tego jednego programu (raz, przez administratora), potem uruchom Bridge ponownie:

     sudo tee /etc/apparmor.d/moonbase-bridge-browser >/dev/null <<'END'
     abi <abi/4.0>,
     include <tunables/global>
     profile moonbase-bridge-browser @{HOME}/.local/bin/moonbase-bridge-browser flags=(unconfined) {
       userns,
     }
     END
     sudo apparmor_parser -r /etc/apparmor.d/moonbase-bridge-browser

Start przy logowaniu: przełącznik w menu ikony. Bez zasobnika: ./install.sh --service
(usługa systemd użytkownika; wtedy przełącznika nie ma).

Aktualizacja: rozpakuj nową paczkę i uruchom ./install.sh. Dane i ustawienia zostają.
Potem uruchom Bridge ponownie. Na Ubuntu nowe strony internetowe do tego czasu się nie otworzą.

Usuwanie: ~/.local/share/moonbase-bridge/install.sh --uninstall
(dane zostają; z --purge znikają też dane i logi Bridge, nagrania nigdy).


Moonbase Bridge {{VERSION}} for Linux
=====================================

{{KIND_EN}}

Moonbase Bridge is a small program that runs on your computer beside Moonbase Studio. Studio edits
the project in the browser; Bridge opens cameras, microphones and screens and streams with FFmpeg.

Requirements

- glibc {{GLIBC}} or newer: Ubuntu 24.04, Fedora 40, Debian 13, current Arch.
- PipeWire and a Vulkan driver (part of a usual desktop).
- ffmpeg 6.0 or newer with the libx264 and aac encoders:
  Ubuntu, Debian:  sudo apt install ffmpeg
  Arch:            sudo pacman -S ffmpeg
  Fedora:          ffmpeg-free has no libx264. Enable RPM Fusion (https://rpmfusion.org/Configuration),
                   then: sudo dnf swap ffmpeg-free ffmpeg --allowerasing

Install

1. In the unpacked folder run: ./install.sh
   Without sudo. The program goes to ~/.local and appears in the application menu. The script
   downloads nothing and says what is missing.
2. Start "Moonbase Bridge" from the application menu. No window appears. Its icon is in the tray
   (GNOME shows it only with the AppIndicator extension).
3. Open Studio at {{ORIGINS}}. If the browser asks for access to the local network, allow it.
   You can also open http://127.0.0.1:9473/health.

Web pages (the "Browser" source, x64 processors only)

The engine of web pages is not in the package. Bridge downloads it when you ask for it in Studio:
340 MB to download, 330 MB on disk (~/.local/share/moonbase/bridge/modules). The sound of a page
goes to the mixer of Studio. A page plays no H.264 or AAC. install.sh says which system libraries the engine lacks.

A downloaded engine updates by itself, never during a stream or a recording. Once a day Bridge asks
GitHub for a new version, and GitHub sees your IP address and the Bridge version. In Studio (Packages
tab) you can choose an older version, which stops the updates. So does the option --no-update-check.

Ubuntu 23.10 and newer does not let programs make a sandbox, and the engine does not run without
one. A permission for this one program (once, as the administrator), then restart Bridge:

     sudo tee /etc/apparmor.d/moonbase-bridge-browser >/dev/null <<'END'
     abi <abi/4.0>,
     include <tunables/global>
     profile moonbase-bridge-browser @{HOME}/.local/bin/moonbase-bridge-browser flags=(unconfined) {
       userns,
     }
     END
     sudo apparmor_parser -r /etc/apparmor.d/moonbase-bridge-browser

Start at login: the switch in the menu of the icon. Without a tray: ./install.sh --service
(a systemd user service; it has no switch).

Upgrade: unpack the new package and run ./install.sh. Data and settings stay. Then restart Bridge.
Until then new web pages do not open on Ubuntu.

Remove: ~/.local/share/moonbase-bridge/install.sh --uninstall
(data stays; --purge also removes Bridge's data and logs, never recordings).

LICENSE-MIT.txt, LICENSE-APACHE.txt, THIRD-PARTY-NOTICES.txt
