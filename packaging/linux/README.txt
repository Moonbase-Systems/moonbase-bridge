MoonBase Bridge {{VERSION}} dla Linuksa
=======================================

{{KIND}}

MoonBase Bridge to mały program, który działa na Twoim komputerze obok MoonBase Studio. Studio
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
2. Uruchom „MoonBase Bridge” z menu programów. Nie pojawi się żadne okno. Ikona jest w zasobniku
   (GNOME pokazuje ją tylko z rozszerzeniem AppIndicator).
3. Otwórz Studio pod adresem {{ORIGINS}}. Jeśli przeglądarka zapyta o dostęp do sieci lokalnej,
   zezwól. Możesz też otworzyć http://127.0.0.1:9473/health.

Start przy logowaniu: przełącznik w menu ikony. Bez zasobnika: ./install.sh --service
(usługa systemd użytkownika; wtedy przełącznika nie ma).

Aktualizacja: rozpakuj nową paczkę i uruchom ./install.sh. Dane i ustawienia zostają.
Potem uruchom Bridge ponownie.

Usuwanie: ~/.local/share/moonbase-bridge/install.sh --uninstall
(dane zostają; z --purge znikają też dane i logi Bridge, nagrania nigdy).


MoonBase Bridge {{VERSION}} for Linux
=====================================

{{KIND_EN}}

MoonBase Bridge is a small program that runs on your computer beside MoonBase Studio. Studio edits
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
2. Start "MoonBase Bridge" from the application menu. No window appears. Its icon is in the tray
   (GNOME shows it only with the AppIndicator extension).
3. Open Studio at {{ORIGINS}}. If the browser asks for access to the local network, allow it.
   You can also open http://127.0.0.1:9473/health.

Start at login: the switch in the menu of the icon. Without a tray: ./install.sh --service
(a systemd user service; it has no switch).

Upgrade: unpack the new package and run ./install.sh. Data and settings stay. Then restart Bridge.

Remove: ~/.local/share/moonbase-bridge/install.sh --uninstall
(data stays; --purge also removes Bridge's data and logs, never recordings).

LICENSE-MIT.txt, LICENSE-APACHE.txt, THIRD-PARTY-NOTICES.txt
