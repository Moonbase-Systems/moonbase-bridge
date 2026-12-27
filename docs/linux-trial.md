# Próby Bridge na prawdziwym Linuksie

Testy automatyczne sprawdzają kod na atrapach i na prywatnym PipeWire. Tej listy nie da się przejść bez pulpitu, kamer i karty graficznej. Przy każdym punkcie zapisz wynik. Gdy coś nie działa, dołącz log.

## Zanim zaczniesz

- System z glibc 2.39 lub nowszym (Ubuntu 24.04, Fedora 40, Debian 13, aktualny Arch), PipeWire, sterownik Vulkan i `ffmpeg` 6.0 lub nowszy z `libx264`.
- Studio z gałęzi `dev`, uruchomione lokalnie na `http://localhost:3000` (`pnpm install`, `pnpm dev`, obok folder `moonbase-core` z gałęzi `main`). Studio z internetu nie zna jeszcze wyboru ekranu na Linuksie.
- Paczka Bridge z `-dev` w nazwie. Taka paczka przyjmuje tylko lokalne Studio. Można ją też zbudować: `just package-linux`.
- Logi: `~/.local/state/moonbase/bridge/logs`.

Zapisz: dystrybucję i wersję, pulpit (GNOME albo KDE, wersja), Wayland czy X11, kartę graficzną, `ffmpeg -version`.

## Wyniki

**25 grudnia 2026, Arch Linux (Omarchy), Hyprland 0.57.2, Wayland.** Jądro 7.3.6, glibc 2.44, PipeWire 1.6.12, xdg-desktop-portal-hyprland 1.5.0, NVIDIA GTX 1660 Ti ze sterownikiem 620.85.02, ffmpeg 9.1. Bez kamery i mikrofonu USB: kamery to `v4l2loopback`, mikrofony to wirtualne wejścia PipeWire. Zaznaczone punkty dotyczą tego komputera, chyba że punkt mówi o GNOME lub KDE.

Błędy znalezione i naprawione w tej próbie: ffmpeg 9.1 nie startował, barwy kamery bez podanej macierzy, `screen.picked` mówił o tym, o co pytano, a nie o tym, co wybrano, obraz okna stawał po zmianie rozmiaru, skróty nie wracały, gdy przy starcie Bridge otwarte było okno wyboru ekranu, a pamięć rosła z każdym ponownym otwarciem kamery.

**25 grudnia 2026, GNOME 50.1 (Ubuntu 26.04.1) i KDE Plasma 6.6.6 (Kubuntu 26.04.1), Wayland.** Maszyny wirtualne z rysowaniem na procesorze, PipeWire 1.6.2, ffmpeg 8.0.1, koder libx264, 1600x900. Sprawdzone: instalacja, zasobnik, ekran i okna, nagranie, skróty, start przy logowaniu, usunięcie. Nie sprawdzone: kamery, mikrofony, transmisja, karta graficzna, skalowanie ekranu.

Błędy znalezione i naprawione w tej próbie:

- Z ffmpeg 8 nagranie nie startowało wcale, a z ffmpeg 9.1 w 60 kl./s często nie startowała transmisja.
- Po ponownym uruchomieniu usługi portalu (`xdg-desktop-portal`) KDE odrzucało skróty i znowu pytało o zapamiętany ekran. Bridge przedstawia się teraz nowemu portalowi od nowa.
- GNOME: po zmianie rozmiaru okna zostawał obraz z połowy animacji, aż do pierwszej zmiany w oknie.
- Ubuntu 26.04: gdy Bridge otwierał ekran i okno naraz, portal 1.21.1 potrafił zablokować się na około pół minuty, a jedno źródło było czarne. Zdarzyło się to 2 razy na 7 startów. Bridge otwiera teraz źródła po kolei: 11 startów bez błędu.
- Studio pokazywało skróty w zapisie GNOME (`Press <Control><Alt>1`). Teraz pokazuje `Ctrl+Alt+1`.

Ograniczenie GNOME: sam ruch kursora nad oknem, w którym nic się nie zmienia, nie daje nowego obrazu. Kursor w przechwytywanym oknie rusza się wtedy skokami.

Ograniczenia Hyprlanda, na które Bridge nie ma wpływu:

- Okno wyboru pokazuje ekrany i okna niezależnie od tego, o co prosi Studio.
- Po zamknięciu przechwytywanego okna portal nic nie mówi: zostaje ostatni obraz, a Studio nie dostaje błędu. Gdy przy starcie okna już nie ma, portal sam pokazuje swoje okno wyboru.
- Hyprland nie ma przycisku „Zatrzymaj udostępnianie”.
- O zapamiętaniu wyboru decyduje okno wyboru. W Omarchy (`allow_token_by_default = true`) wybór jest zapamiętywany zawsze i nie ma o tym ani słowa. Zwykłe okno Hyprlanda ma pole wyboru. Bez zgody Bridge po ponownym otwarciu źródła prosi w Studio o nowy wybór.
- Dopóki okno wyboru jest otwarte, portal nie odpowiada żadnemu programowi. Bridge czeka, bo nie da się tego odróżnić od zawieszenia.
- Portal potrafi się też naprawdę zawiesić: ekranu nie da się wtedy wybrać, a okno wyboru się nie pojawia. Zdarzyło się to raz, po około 90 przechwyceniach okna z ciągłą zmianą rozmiaru. Pomaga `systemctl --user restart xdg-desktop-portal-hyprland`.
- Hyprland nie przydziela klawiszy skrótom, więc Studio pokazuje je jako nieprzydzielone. Trzeba je dopisać w konfiguracji Hyprlanda. Nazwy podaje `hyprctl globalshortcuts`, a cel to na przykład `hl.dsp.global("pl.moonbasestudio.Bridge:scene.1")`.

## 1. Instalacja

- [x] `./install.sh` bez sudo kończy się komunikatem o instalacji i mówi, czego brakuje w systemie.
  - Paczka zbudowana na Ubuntu 24.04.
- [x] Bridge jest w menu programów z ikoną i uruchamia się.
- [x] `http://127.0.0.1:9473/health` odpowiada, a Studio pokazuje połączenie z Bridge.
  - Studio łączy się samo, także po ponownym uruchomieniu Bridge.

## 2. Kamery

Z repozytorium: `just camera-linux` zapisuje `camera.png`.

- [ ] Kamera USB jest na liście Studio i daje obraz z dobrymi kolorami.
  - Kamera wirtualna: działa, w Studio i w nagraniu. Kamery USB nie było.
- [ ] Rozdzielczości i liczba klatek zgadzają się z kamerą.
  - Kamera wirtualna: działa, 30 kl./s.
- [ ] Po odłączeniu Studio mówi, że kamery nie ma. Po podłączeniu obraz wraca sam.
  - Kamera wirtualna: `device_lost`, potem obraz wraca sam.
- [x] Kamera zajęta przez inny program daje czytelny komunikat.
  - `device_busy`, sprawdzone z kamerą wirtualną otwartą przez drugi Bridge.
  - Nie sprawdzone: `v4l2loopback` pozwala czytać kilku programom naraz.
- [x] Dwie kamery naraz.
  - Dwie wirtualne: działa.

## 3. Ekran i okna

Z repozytorium: `just screen-linux display` i `just screen-linux window` zapisują `screen.png`.

- [x] „Wybierz w systemie” otwiera okno wyboru. Ekran i okno dają obraz z dobrymi kolorami.
- [x] **Okno w GNOME** ma tylko swoją treść, bez pustego miejsca dookoła, także po zmianie rozmiaru.
  - Działa, także w KDE.
- [x] Restart Bridge otwiera to samo źródło **bez** kolejnego pytania.
  - Działa, dla ekranu i dla okna, które nadal istnieje. W GNOME i KDE też, w KDE sprawdzone dla ekranu.
- [x] Anulowanie wyboru nic nie zmienia i nie wywołuje kolejnych okien.
  - Studio dostaje `cancelled`.
- [x] „Zatrzymaj udostępnianie” w systemie: Studio prosi o ponowny wybór.
  - GNOME i KDE: działa, nagranie trwa dalej. Hyprland nie ma takiego przycisku.
- [ ] Zamknięte okno i odłączony monitor: Studio podaje przyczynę. Zapisz, czy trzeba było wybrać ponownie.
  - Zamknięte okno: w GNOME i KDE Studio prosi o ponowny wybór, a nagranie trwa dalej. Hyprland tego nie zgłasza (patrz wyżej). Monitora nie odłączano.
- [x] Kursor włączony i wyłączony.
  - GNOME i KDE: działa bez ponownego pytania.
  - Hyprland: portal 1.5.0 przy zapamiętanym wyborze przywraca ustawienie kursora z chwili wyboru, a to z żądania pomija. Bridge trzyma więc osobny wybór dla obrazu bez kursora: przy pierwszym wyłączeniu kursora system pyta o ekran jeszcze raz, potem już nie.
- [ ] Monitor 4K albo skalowanie ekranu inne niż 100%.

## 4. Dźwięk

- [x] Mikrofon jest na liście i słychać go w nagraniu bez trzasków.
  - Wirtualny: działa, bez trzasków i bez przerw.
- [x] Dźwięk systemu słychać w nagraniu. Program uruchomiony później też słychać.
  - Działa, także z programu uruchomionego później.
- [x] Odsłuch w słuchawkach działa i **nie** słychać go w nagraniu.
  - Działa, na głośniku Bluetooth.
- [x] Zmiana domyślnego wyjścia w trakcie nagrania.
  - Ubuntu 26.04 w maszynie wirtualnej, wyjścia wirtualne: nagranie i odsłuch przechodzą na drugie wyjście, także gdy pierwsze znika. Przerwa w dźwięku przy zmianie: 20-43 ms.
  - Ta próba znalazła przerwy w każdym cyklu, gdy PipeWire pracuje z cyklem 1024 próbek (domyślnie w maszynie wirtualnej). Naprawione: zapas źródła rośnie, gdy braki się powtarzają.
- [ ] Odłączenie i podłączenie mikrofonu USB w trakcie.
  - Wejście wirtualne usunięte i dodane w trakcie nagrania: dźwięk wraca sam. Mikrofonu USB nie było.
- [ ] Słuchawki Bluetooth jako mikrofon i odsłuch.
- [ ] Jeśli pojawi się „PipeWire does not answer”, dołącz log. Raz wystąpiło to w testach i nie znamy przyczyny.

## 5. Program, nagranie i transmisja

- [x] W logu startu jest karta, na której Bridge koduje (`h264_vaapi` albo `h264_nvenc`). Przy dwóch kartach zapisz, którą wybrał.
  - `h264_nvenc`, jedna karta.
- [x] Nagranie z kamerą, ekranem i dźwiękiem odtwarza się, a dźwięk zgadza się z obrazem.
  - Przesunięcie dźwięku poniżej 1 ms (`av offset` w logu). `just av-check-linux`: 537 z 538 punktów. Jedyny niezaliczony, `open-folder`, umie czytać tylko Eksplorator Windows.
- [x] „Otwórz folder nagrań” otwiera menedżer plików.
- [x] Transmisja przez godzinę: prędkość 1,0, brak spóźnionych klatek, pamięć nie rośnie.
  - Pierwsza próba: pamięć rosła z 369 do około 620 MB, bo alokator glibc zostawiał klatki po każdym ponownym otwarciu kamery. Naprawione.
  - Druga próba, godzina ze zmianą sceny co 30 s i 80 otwarciami kamery: pamięć 300-340 MB razem ze swapem i bez wzrostu, prędkość 1,0, zero zgubionych klatek, zero dziur w dźwięku. Na około 108 000 klatek 28 spóźnionych i 69 pominiętych przez koder, przy innych ciężkich zadaniach na tym komputerze.

## 6. Realizator

- [x] Dwa mikrofony i dwie kamery: scena zmienia się na mówiącego.
  - Działa, scena zmienia się po około sekundzie.
- [ ] Wykrywanie twarzy pobiera się i działa.
  - Pobiera się (12,7 MB) i działa: mówi, że na obrazie testowym nie ma twarzy. Prawdziwej twarzy przed kamerą nie było.

## 7. Strony internetowe

Tylko x64. Dopóki Studio nie ma przycisku, pakiet `browser` instaluje polecenie `director.modules.install` albo `just check-browser-linux --install` (na próbę, we własnym folderze).

- [ ] Bez silnika źródło „Przeglądarka” mówi, że nie jest obsługiwane, a reszta działa.
- [ ] Po pobraniu silnika strona pojawia się bez restartu Bridge.
- [ ] Prawdziwa nakładka (StreamElements albo Streamlabs) ma przezroczyste tło i animuje się płynnie.
- [ ] **Ubuntu 23.10 lub nowsze:** log mówi o piaskownicy. Po dodaniu zgody z `README.txt` i restarcie Bridge strona działa.
- [ ] Po zamknięciu Bridge program `moonbase-bridge-browser` też się kończy.

## 8. Zasobnik i skróty

- [x] Ikona i menu w KDE. W GNOME z rozszerzeniem AppIndicator. W GNOME bez rozszerzenia Bridge działa bez ikony.
  - Pasek Omarchy: ikona i menu są, działają wszystkie sprawdzone pozycje. KDE i GNOME: działa. Ubuntu ma potrzebne rozszerzenie od razu; po jego wyłączeniu Bridge działa bez ikony.
- [x] Podczas nagrania zamknięcie z menu wymaga drugiego kliknięcia.
  - „Zakończ” otwiera podmenu z potwierdzeniem. Plik jest cały.
- [x] Skróty globalne (KDE, GNOME od 48): system pyta o klawisze, a Studio pokazuje te, które przydzielił. Skrót działa przy zamkniętym Studio.
  - Hyprland: skróty są zgłoszone, a wywołane przez `hyprctl` zmieniają scenę realizatora. Klawisze trzeba dopisać samemu (patrz wyżej).
  - KDE i GNOME: działa, system pyta raz.
- [x] Skróty działają po restarcie Bridge bez kolejnego pytania.
- [x] Start przy logowaniu włączony w menu działa po ponownym zalogowaniu, a ekran nadal da się przechwycić.
  - KDE i GNOME: działa, ekran i skróty wracają bez pytania. Hyprland: wpis powstaje i systemd go widzi, ponownego logowania nie było.

## 9. Usługa, aktualizacja i usunięcie

- [x] `./install.sh --service` uruchamia usługę. Zasobnik, ekran i dźwięk działają także wtedy.
- [x] Ponowne `./install.sh` przy działającym Bridge nie przerywa nagrania.
- [x] `--uninstall` usuwa program z menu. Nagrania i dane zostają.
  - KDE i GNOME: działa. Usuwa też start przy logowaniu.
