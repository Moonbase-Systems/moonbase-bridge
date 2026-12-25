# Próby Bridge na prawdziwym Linuksie

Testy automatyczne sprawdzają kod na atrapach i na prywatnym PipeWire. Tej listy nie da się przejść bez pulpitu, kamer i karty graficznej. Przy każdym punkcie zapisz wynik. Gdy coś nie działa, dołącz log.

## Zanim zaczniesz

- System z glibc 2.39 lub nowszym (Ubuntu 24.04, Fedora 40, Debian 13, aktualny Arch), PipeWire, sterownik Vulkan i `ffmpeg` 6.0 lub nowszy z `libx264`.
- Studio z gałęzi `dev`, uruchomione lokalnie na `http://localhost:3000` (`pnpm install`, `pnpm dev`, obok folder `moonbase-core` z gałęzi `main`). Studio z internetu nie zna jeszcze wyboru ekranu na Linuksie.
- Paczka Bridge z `-dev` w nazwie. Taka paczka przyjmuje tylko lokalne Studio. Można ją też zbudować: `just package-linux`.
- Logi: `~/.local/state/moonbase/bridge/logs`.

Zapisz: dystrybucję i wersję, pulpit (GNOME albo KDE, wersja), Wayland czy X11, kartę graficzną, `ffmpeg -version`.

## 1. Instalacja

- [ ] `./install.sh` bez sudo kończy się komunikatem o instalacji i mówi, czego brakuje w systemie.
- [ ] Bridge jest w menu programów z ikoną i uruchamia się.
- [ ] `http://127.0.0.1:9473/health` odpowiada, a Studio pokazuje połączenie z Bridge.

## 2. Kamery

Z repozytorium: `just camera-linux` zapisuje `camera.png`.

- [ ] Kamera USB jest na liście Studio i daje obraz z dobrymi kolorami.
- [ ] Rozdzielczości i liczba klatek zgadzają się z kamerą.
- [ ] Po odłączeniu Studio mówi, że kamery nie ma. Po podłączeniu obraz wraca sam.
- [ ] Kamera zajęta przez inny program daje czytelny komunikat.
- [ ] Dwie kamery naraz.

## 3. Ekran i okna

Z repozytorium: `just screen-linux display` i `just screen-linux window` zapisują `screen.png`.

- [ ] „Wybierz w systemie” otwiera okno wyboru. Ekran i okno dają obraz z dobrymi kolorami.
- [ ] **Okno w GNOME** ma tylko swoją treść, bez pustego miejsca dookoła, także po zmianie rozmiaru.
- [ ] Restart Bridge otwiera to samo źródło **bez** kolejnego pytania.
- [ ] Anulowanie wyboru nic nie zmienia i nie wywołuje kolejnych okien.
- [ ] „Zatrzymaj udostępnianie” w systemie: Studio prosi o ponowny wybór.
- [ ] Zamknięte okno i odłączony monitor: Studio podaje przyczynę. Zapisz, czy trzeba było wybrać ponownie.
- [ ] Kursor włączony i wyłączony.
- [ ] Monitor 4K albo skalowanie ekranu inne niż 100%.

## 4. Dźwięk

- [ ] Mikrofon jest na liście i słychać go w nagraniu bez trzasków.
- [ ] Dźwięk systemu słychać w nagraniu. Program uruchomiony później też słychać.
- [ ] Odsłuch w słuchawkach działa i **nie** słychać go w nagraniu.
- [ ] Zmiana domyślnego wyjścia w trakcie nagrania.
- [ ] Odłączenie i podłączenie mikrofonu USB w trakcie.
- [ ] Słuchawki Bluetooth jako mikrofon i odsłuch.
- [ ] Jeśli pojawi się „PipeWire does not answer”, dołącz log. Raz wystąpiło to w testach i nie znamy przyczyny.

## 5. Program, nagranie i transmisja

- [ ] W logu startu jest karta, na której Bridge koduje (`h264_vaapi` albo `h264_nvenc`). Przy dwóch kartach zapisz, którą wybrał.
- [ ] Nagranie z kamerą, ekranem i dźwiękiem odtwarza się, a dźwięk zgadza się z obrazem.
- [ ] „Otwórz folder nagrań” otwiera menedżer plików.
- [ ] Transmisja przez godzinę: prędkość 1,0, brak spóźnionych klatek, pamięć nie rośnie.

## 6. Realizator

- [ ] Dwa mikrofony i dwie kamery: scena zmienia się na mówiącego.
- [ ] Wykrywanie twarzy pobiera się i działa.

## 7. Zasobnik i skróty

- [ ] Ikona i menu w KDE. W GNOME z rozszerzeniem AppIndicator. W GNOME bez rozszerzenia Bridge działa bez ikony.
- [ ] Podczas nagrania zamknięcie z menu wymaga drugiego kliknięcia.
- [ ] Skróty globalne (KDE, GNOME od 48): system pyta o klawisze, a Studio pokazuje te, które przydzielił. Skrót działa przy zamkniętym Studio.
- [ ] Skróty działają po restarcie Bridge bez kolejnego pytania.
- [ ] Start przy logowaniu włączony w menu działa po ponownym zalogowaniu, a ekran nadal da się przechwycić.

## 8. Usługa, aktualizacja i usunięcie

- [ ] `./install.sh --service` uruchamia usługę. Zasobnik, ekran i dźwięk działają także wtedy.
- [ ] Ponowne `./install.sh` przy działającym Bridge nie przerywa nagrania.
- [ ] `--uninstall` usuwa program z menu. Nagrania i dane zostają.
