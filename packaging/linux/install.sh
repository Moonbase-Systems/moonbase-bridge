#!/bin/sh
# Installs, upgrades and removes Moonbase Bridge for the current user. No root, no downloads.
# See README.txt beside this file. The values below are filled in when the package is built.
# The Polish quotation marks inside the texts are meant.
# shellcheck disable=SC1111
set -eu

VERSION='{{VERSION}}'
ARCH='{{ARCH}}'
GLIBC='{{GLIBC}}'

APP=pl.moonbasestudio.Bridge
NAME=moonbase-bridge
# Shows web pages. Only in the package for x64.
HELPER=moonbase-bridge-browser
UNIT_NAME=moonbase-bridge.service
ICON_SIZES='16 32 48 64 256'
MARKER='# Installed by install.sh of Moonbase Bridge.'

case "${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}" in
    pl | pl_* | pl.* | pl@*) PL=1 ;;
    *) PL=0 ;;
esac

# say <Polish> <English>
say() {
    if [ "$PL" = 1 ]; then printf '%s\n' "$1"; else printf '%s\n' "$2"; fi
}
warn() {
    say "UWAGA: $1" "WARNING: $2" >&2
}
die() {
    say "BŁĄD: $1" "ERROR: $2" >&2
    exit 1
}

usage() {
    say "Użycie: ./install.sh [--service]            instaluje albo aktualizuje w ~/.local
         ./install.sh --uninstall [--purge]  usuwa
  --service     uruchamia Bridge jako usługę systemd użytkownika (zamiast przełącznika w zasobniku)
  --uninstall   usuwa program; dane i nagrania zostają
  --purge       z --uninstall: usuwa też dane i logi Bridge (nagrań nigdy)
  --allow-root  pozwala uruchomić jako root (instaluje dla konta root)" \
        "Usage: ./install.sh [--service]            installs or upgrades in ~/.local
       ./install.sh --uninstall [--purge]  removes
  --service     runs Bridge as a systemd user service (instead of the switch in the tray)
  --uninstall   removes the program; data and recordings stay
  --purge       with --uninstall: also removes Bridge's data and logs (never recordings)
  --allow-root  allows running as root (installs for the root account)"
}

SERVICE=0
UNINSTALL=0
PURGE=0
ALLOW_ROOT=0
for arg in "$@"; do
    case "$arg" in
        --service) SERVICE=1 ;;
        --uninstall) UNINSTALL=1 ;;
        --purge) PURGE=1 ;;
        --allow-root) ALLOW_ROOT=1 ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            die "nieznana opcja: $arg" "unknown option: $arg"
            ;;
    esac
done
[ "$PURGE" = 0 ] || [ "$UNINSTALL" = 1 ] || die "--purge działa tylko z --uninstall" "--purge works only with --uninstall"
[ "$SERVICE" = 0 ] || [ "$UNINSTALL" = 0 ] || die "--service nie łączy się z --uninstall" "--service does not go with --uninstall"

# --- Folders, the same as the ones Bridge itself uses -----------------------------------------

case "${HOME:-}" in
    '') die "zmienna HOME jest pusta" "HOME is empty" ;;
    *[[:cntrl:]]*) die "HOME ma znaki sterujące" "HOME has control characters" ;;
    /*) ;;
    *) die "HOME nie jest ścieżką bezwzględną: $HOME" "HOME is not an absolute path: $HOME" ;;
esac
HOME_DIR=${HOME%/}
[ -n "$HOME_DIR" ] || die "HOME nie może być /" "HOME must not be /"
[ -d "$HOME_DIR" ] || die "folder HOME nie istnieje: $HOME_DIR" "the HOME folder does not exist: $HOME_DIR"
if [ "$(id -u)" = 0 ] && [ "$ALLOW_ROOT" = 0 ]; then
    die "nie uruchamiaj jako root ani przez sudo (albo podaj --allow-root)" \
        "do not run as root or with sudo (or pass --allow-root)"
fi

# Relative XDG values are ignored, as the base directory rules say and Bridge does.
xdg() {
    case "$1" in
        *[[:cntrl:]]*) printf '%s' "$2" ;;
        /?*) printf '%s' "${1%/}" ;;
        *) printf '%s' "$2" ;;
    esac
}
DATA=$(xdg "${XDG_DATA_HOME:-}" "$HOME_DIR/.local/share")
CONFIG=$(xdg "${XDG_CONFIG_HOME:-}" "$HOME_DIR/.config")
STATE=$(xdg "${XDG_STATE_HOME:-}" "$HOME_DIR/.local/state")

BIN_DIR="$HOME_DIR/.local/bin"
BIN="$BIN_DIR/$NAME"
HELPER_BIN="$BIN_DIR/$HELPER"
SHARE="$DATA/$NAME"
DESKTOP="$DATA/applications/$APP.desktop"
UNIT="$CONFIG/systemd/user/$UNIT_NAME"
AUTOSTART="$CONFIG/autostart/$NAME.desktop"
APP_DATA="$DATA/moonbase/bridge"
APP_STATE="$STATE/moonbase/bridge"

# Where Bridge records by default: Moonbase in the Videos folder, else in the home folder.
recordings_dir() {
    videos=
    if [ -f "$CONFIG/user-dirs.dirs" ]; then
        videos=$(sed -n 's/^[[:space:]]*XDG_VIDEOS_DIR="\(.*\)"[[:space:]]*$/\1/p' "$CONFIG/user-dirs.dirs" | tail -n 1)
    fi
    case "$videos" in
        "\$HOME/"?*) videos="$HOME_DIR/${videos#??????}" ;;
        /?*) ;;
        *) videos="$HOME_DIR" ;;
    esac
    printf '%s' "${videos%/}/Moonbase"
}

has() {
    command -v "$1" >/dev/null 2>&1
}

user_systemctl() {
    systemctl --user "$@" >/dev/null 2>&1
}

service_active() {
    [ -f "$UNIT" ] && has systemctl && user_systemctl is-active --quiet "$UNIT_NAME"
}

# A process that runs the installed binary, also one whose file has been replaced since.
bridge_running() {
    [ -d "$BIN_DIR" ] || return 1
    real="$(cd "$BIN_DIR" && pwd -P)/$NAME"
    for exe in /proc/[0-9]*/exe; do
        case "$(readlink "$exe" 2>/dev/null || true)" in
            "$real" | "$real (deleted)") return 0 ;;
        esac
    done
    return 1
}

# --- Removing ---------------------------------------------------------------------------------

# Removes a folder of Bridge, but never a recording (*.mkv), wherever it lies inside.
purge_folder() {
    [ -e "$1" ] || [ -L "$1" ] || return 0
    if [ -L "$1" ]; then
        rm -f "$1"
        return 0
    fi
    find "$1" -depth ! -type d ! -name '*.mkv' -exec rm -f {} \;
    find "$1" -depth -type d -exec rmdir {} \; 2>/dev/null || true
    if [ -d "$1" ]; then
        warn "zostały nagrania w $1" "recordings are left in $1"
    fi
}

uninstall() {
    if [ "$PURGE" = 1 ] && bridge_running && ! service_active; then
        die "Bridge działa. Zakończ go (menu ikony w zasobniku) i uruchom ponownie" \
            "Bridge is running. Quit it (menu of the tray icon) and run this again"
    fi
    had_unit=0
    if [ -f "$UNIT" ]; then
        had_unit=1
        if has systemctl && user_systemctl disable --now "$UNIT_NAME"; then
            say "Usługa zatrzymana i wyłączona." "Service stopped and disabled."
        else
            warn "nie udało się wyłączyć usługi: systemctl --user disable --now $UNIT_NAME" \
                "could not disable the service: systemctl --user disable --now $UNIT_NAME"
        fi
        if grep -qxF "$MARKER" "$UNIT"; then
            rm -f "$UNIT"
        else
            say "Zostawiam jednostkę, której ten skrypt nie zapisał: $UNIT" \
                "Leaving a unit this script did not write: $UNIT"
        fi
    fi
    rm -f "$BIN" "$HELPER_BIN" "$DESKTOP" "$AUTOSTART"
    for size in $ICON_SIZES; do
        rm -f "$DATA/icons/hicolor/${size}x${size}/apps/$APP.png"
    done
    rm -f "$SHARE/install.sh" "$SHARE/VERSION" "$SHARE/README.txt" "$SHARE/THIRD-PARTY-NOTICES.txt" \
        "$SHARE/LICENSE-MIT.txt" "$SHARE/LICENSE-APACHE.txt" "$SHARE/licenses/Rust-COPYRIGHT-library.html"
    rmdir "$SHARE/licenses" "$SHARE" 2>/dev/null || true
    if [ "$had_unit" = 1 ] && has systemctl; then
        user_systemctl daemon-reload || true
    fi
    say "Usunięto Moonbase Bridge." "Moonbase Bridge is removed."
    if bridge_running; then
        warn "Bridge nadal działa. Zakończ go z menu ikony w zasobniku" \
            "Bridge is still running. Quit it from the menu of the tray icon"
    fi
    if [ "$PURGE" = 1 ]; then
        purge_folder "$APP_DATA"
        purge_folder "$APP_STATE"
        rmdir "$DATA/moonbase" "$STATE/moonbase" 2>/dev/null || true
        say "Usunięto dane i logi Bridge." "Bridge's data and logs are removed."
    else
        say "Dane (pliki projektów, ustawienia) zostały w: $APP_DATA
Logi: $APP_STATE
Aby je usunąć: ./install.sh --uninstall --purge" \
            "Your data (project files, settings) stays in: $APP_DATA
Logs: $APP_STATE
To remove them: ./install.sh --uninstall --purge"
    fi
    rec=$(recordings_dir)
    say "Nagrań ten skrypt nie usuwa. Domyślnie są w: $rec" \
        "This script never removes recordings. By default they are in: $rec"
}

if [ "$UNINSTALL" = 1 ]; then
    uninstall
    exit 0
fi

# --- Checks before installing -----------------------------------------------------------------

SRC=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
[ -f "$SRC/$NAME" ] ||
    die "uruchom install.sh z rozpakowanej paczki (brak pliku $NAME obok)" \
        "run install.sh from the unpacked package (there is no $NAME beside it)"

machine=$(uname -m)
case "$machine" in
    x86_64 | amd64) mine=x64 ;;
    aarch64 | arm64) mine=arm64 ;;
    *) mine=$machine ;;
esac
[ "$mine" = "$ARCH" ] ||
    die "ta paczka jest dla $ARCH, a ten komputer to $machine" \
        "this package is for $ARCH and this computer is $machine"

# at_least <have> <need>: major.minor, as numbers.
at_least() {
    have_major=${1%%.*}
    have_minor=${1#*.}
    have_minor=${have_minor%%.*}
    need_major=${2%%.*}
    need_minor=${2#*.}
    need_minor=${need_minor%%.*}
    [ "$have_major" -gt "$need_major" ] ||
        { [ "$have_major" -eq "$need_major" ] && [ "$have_minor" -ge "$need_minor" ]; }
}
libc=$(getconf GNU_LIBC_VERSION 2>/dev/null || true)
libc=${libc##* }
case "$libc" in
    [0-9]*.[0-9]*) ;;
    *) die "nie widzę glibc; Bridge potrzebuje glibc $GLIBC lub nowszego" \
        "cannot find glibc; Bridge needs glibc $GLIBC or newer" ;;
esac
at_least "$libc" "$GLIBC" ||
    die "masz glibc $libc, a potrzebny jest $GLIBC lub nowszy (Ubuntu 24.04, Fedora 40, Debian 13, aktualny Arch)" \
        "you have glibc $libc and $GLIBC or newer is needed (Ubuntu 24.04, Fedora 40, Debian 13, current Arch)"

if has ldd; then
    missing=$(ldd "$SRC/$NAME" 2>/dev/null | sed -n 's/^[[:space:]]*\([^ ]*\) => not found.*/\1/p' || true)
    case "$missing" in
        '') ;;
        *libpipewire-0.3*)
            die "brak biblioteki PipeWire (libpipewire-0.3.so.0). Zainstaluj:
  Ubuntu, Debian:  sudo apt install libpipewire-0.3-0t64
  Fedora:          sudo dnf install pipewire-libs
  Arch:            sudo pacman -S pipewire" \
                "the PipeWire library (libpipewire-0.3.so.0) is missing. Install it:
  Ubuntu, Debian:  sudo apt install libpipewire-0.3-0t64
  Fedora:          sudo dnf install pipewire-libs
  Arch:            sudo pacman -S pipewire"
            ;;
        *) die "brak bibliotek: $missing" "missing libraries: $missing" ;;
    esac
fi

# Vulkan draws the program. It is loaded when Bridge runs, so ldd does not list it.
ldconfig=$(command -v ldconfig || true)
for candidate in /usr/sbin/ldconfig /sbin/ldconfig; do
    if [ -z "$ldconfig" ] && [ -x "$candidate" ]; then
        ldconfig=$candidate
    fi
done
if [ -n "$ldconfig" ]; then
    libraries=$("$ldconfig" -p 2>/dev/null || true)
    case "$libraries" in
        '' | *libvulkan.so.1*) ;;
        *) warn "brak Vulkana (libvulkan.so.1), bez niego nie ma obrazu:
  Ubuntu, Debian:  sudo apt install libvulkan1 mesa-vulkan-drivers
  Fedora:          sudo dnf install vulkan-loader mesa-vulkan-drivers
  Arch:            sudo pacman -S vulkan-icd-loader i sterownik Vulkan karty" \
            "Vulkan (libvulkan.so.1) is missing, without it there is no picture:
  Ubuntu, Debian:  sudo apt install libvulkan1 mesa-vulkan-drivers
  Fedora:          sudo dnf install vulkan-loader mesa-vulkan-drivers
  Arch:            sudo pacman -S vulkan-icd-loader and the Vulkan driver of your card" ;;
    esac
fi

# Web pages. Their engine is not in the package: Bridge downloads it when Studio asks, so ldd cannot
# say what it needs. Without these there are no web pages, and the rest works.
ENGINE_LIBS='libasound.so.2 libatk-1.0.so.0 libatk-bridge-2.0.so.0 libatspi.so.0 libcairo.so.2 libcups.so.2
    libdbus-1.so.3 libexpat.so.1 libgbm.so.1 libgio-2.0.so.0 libglib-2.0.so.0 libgobject-2.0.so.0 libnspr4.so
    libnss3.so libnssutil3.so libpango-1.0.so.0 libsmime3.so libudev.so.1 libX11.so.6 libxcb.so.1
    libXcomposite.so.1 libXdamage.so.1 libXext.so.6 libXfixes.so.3 libxkbcommon.so.0 libXrandr.so.2'
RESTRICTED=/proc/sys/kernel/apparmor_restrict_unprivileged_userns
if [ -f "$SRC/$HELPER" ]; then
    lacking=
    if [ -n "${libraries:-}" ]; then
        for library in $ENGINE_LIBS; do
            case "$libraries" in
                *"$library "*) ;;
                *) lacking="$lacking $library" ;;
            esac
        done
    fi
    if [ -n "$lacking" ]; then
        warn "brak bibliotek dla stron internetowych:$lacking
  Ubuntu 24.04, Debian 13:  sudo apt install libnss3 libatk-bridge2.0-0t64 libcups2t64 libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libgbm1 libxkbcommon0 libpango-1.0-0 libcairo2 libasound2t64
  Fedora:                   sudo dnf install nss at-spi2-atk cups-libs libXcomposite libXdamage libXrandr mesa-libgbm libxkbcommon pango cairo alsa-lib
  Arch:                     sudo pacman -S nss at-spi2-core libcups libxcomposite libxdamage libxrandr mesa libxkbcommon pango cairo alsa-lib
Reszta Bridge działa bez nich." \
            "libraries for web pages are missing:$lacking
  Ubuntu 24.04, Debian 13:  sudo apt install libnss3 libatk-bridge2.0-0t64 libcups2t64 libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libgbm1 libxkbcommon0 libpango-1.0-0 libcairo2 libasound2t64
  Fedora:                   sudo dnf install nss at-spi2-atk cups-libs libXcomposite libXdamage libXrandr mesa-libgbm libxkbcommon pango cairo alsa-lib
  Arch:                     sudo pacman -S nss at-spi2-core libcups libxcomposite libxdamage libxrandr mesa libxkbcommon pango cairo alsa-lib
The rest of Bridge works without them."
    fi
    # Ubuntu since 23.10. The engine never runs without its sandbox, so it needs a permission.
    if [ "$(cat "$RESTRICTED" 2>/dev/null || true)" = 1 ] && [ ! -e "/etc/apparmor.d/$HELPER" ]; then
        warn "ten system nie pozwala silnikowi stron internetowych na jego piaskownicę, więc strony nie zadziałają.
  README.txt podaje, jak na to pozwolić (rozdział „Strony internetowe”). Reszta Bridge działa." \
            "this system does not allow the engine of web pages its sandbox, so web pages will not work.
  README.txt says how to allow it (\"Web pages\"). The rest of Bridge works."
    fi
fi

# Fedora's own ffmpeg-free has no libx264; the full ffmpeg comes from RPM Fusion.
# shellcheck disable=SC2016
RPMFUSION='sudo dnf install https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm'

# ffmpeg_help <Polish> <English> <dnf command after RPM Fusion>
ffmpeg_help() {
    warn "$1
  Ubuntu, Debian:  sudo apt install ffmpeg
  Arch:            sudo pacman -S ffmpeg
  Fedora (ffmpeg z RPM Fusion; ffmpeg-free z Fedory nie ma libx264):
    $RPMFUSION
    $3
Instalacja Bridge idzie dalej." \
        "$2
  Ubuntu, Debian:  sudo apt install ffmpeg
  Arch:            sudo pacman -S ffmpeg
  Fedora (ffmpeg from RPM Fusion; Fedora's ffmpeg-free has no libx264):
    $RPMFUSION
    $3
Bridge is installed anyway."
}

check_ffmpeg() {
    ffmpeg="$BIN_DIR/ffmpeg"
    if [ ! -f "$ffmpeg" ] || [ ! -x "$ffmpeg" ]; then
        ffmpeg=$(command -v ffmpeg || true)
    fi
    if [ -z "$ffmpeg" ]; then
        ffmpeg_help "brak ffmpeg, bez niego nie ma transmisji ani nagrywania:" \
            "ffmpeg is missing, without it there is no streaming or recording:" \
            "sudo dnf install ffmpeg --allowerasing"
        return 0
    fi
    version=$("$ffmpeg" -version 2>/dev/null | sed -n '1s/^ffmpeg version \([^ ]*\).*/\1/p' || true)
    major=${version#n}
    major=${major%%.*}
    case "$major" in
        '' | *[!0-9]*)
            warn "nie umiem odczytać wersji ffmpeg ($ffmpeg: ${version:-brak}); potrzebna 6.0 lub nowsza" \
                "cannot read the version of ffmpeg ($ffmpeg: ${version:-none}); 6.0 or newer is needed"
            ;;
        *)
            say "ffmpeg $version ($ffmpeg)" "ffmpeg $version ($ffmpeg)"
            [ "$major" -ge 6 ] ||
                warn "ffmpeg $version jest za stary, potrzebny 6.0 lub nowszy" \
                    "ffmpeg $version is too old, 6.0 or newer is needed"
            ;;
    esac
    encoders=$("$ffmpeg" -hide_banner -encoders 2>/dev/null || true)
    lacking=
    printf '%s\n' "$encoders" | grep -q '^ V[^ ]* libx264 ' || lacking=libx264
    printf '%s\n' "$encoders" | grep -q '^ A[^ ]* aac ' || lacking="$lacking aac"
    if [ -n "$lacking" ]; then
        lacking=${lacking# }
        ffmpeg_help "ten ffmpeg nie ma koderów: $lacking. Bridge ich potrzebuje:" \
            "this ffmpeg lacks the encoders: $lacking. Bridge needs them:" \
            "sudo dnf swap ffmpeg-free ffmpeg --allowerasing"
    fi
}
check_ffmpeg

if [ "$SERVICE" = 1 ]; then
    has systemctl || die "brak systemctl, nie można zainstalować usługi" "there is no systemctl, so no service"
    case "$BIN" in
        *'"'* | *\\* | *'$'*)
            die "usługa systemd nie przyjmie tej ścieżki: $BIN" "a systemd unit cannot carry this path: $BIN"
            ;;
    esac
fi

# --- Installing -------------------------------------------------------------------------------

# put <source> <target> <mode>: written beside the target, then renamed over it, so a running
# Bridge keeps its old file and nobody sees half a file.
put() {
    [ ! -d "$2" ] || die "w miejscu pliku jest folder: $2" "there is a folder where a file goes: $2"
    mkdir -p "$(dirname -- "$2")"
    cp "$1" "$2.mbnew"
    chmod "$3" "$2.mbnew"
    mv -f "$2.mbnew" "$2"
}

old=
[ ! -f "$SHARE/VERSION" ] || old=$(cat "$SHARE/VERSION")
running=0
! bridge_running || running=1
active=0
! service_active || active=1

if [ -f "$SRC/$HELPER" ]; then
    put "$SRC/$HELPER" "$HELPER_BIN" 755
fi
put "$SRC/$NAME" "$BIN" 755
for size in $ICON_SIZES; do
    put "$SRC/icons/${size}x${size}/$APP.png" "$DATA/icons/hicolor/${size}x${size}/apps/$APP.png" 644
done

# The Exec line by the Desktop Entry rules, as Bridge writes its autostart entry.
# shellcheck disable=SC2016
quoted=$(printf '%s' "$BIN" |
    sed -e 's/\\/\\\\\\\\/g' -e 's/"/\\\\"/g' -e 's/`/\\\\`/g' -e 's/\$/\\\\$/g' -e 's/%/%%/g')
mkdir -p "$(dirname -- "$DESKTOP")"
MB_EXEC="\"$quoted\"" awk '/^Exec=/ { print "Exec=" ENVIRON["MB_EXEC"]; next } { print }' \
    "$SRC/$APP.desktop" >"$DESKTOP.mbnew"
chmod 644 "$DESKTOP.mbnew"
mv -f "$DESKTOP.mbnew" "$DESKTOP"

for file in README.txt THIRD-PARTY-NOTICES.txt LICENSE-MIT.txt LICENSE-APACHE.txt licenses/Rust-COPYRIGHT-library.html; do
    put "$SRC/$file" "$SHARE/$file" 644
done
put "$SRC/install.sh" "$SHARE/install.sh" 755
printf '%s\n' "$VERSION" >"$SHARE/VERSION"

# The unit: written with --service, and refreshed on an upgrade when this script wrote it before.
failed=0
if [ "$SERVICE" = 1 ] || { [ -f "$UNIT" ] && grep -qxF "$MARKER" "$UNIT"; }; then
    percent=$(printf '%s' "$BIN" | sed 's/%/%%/g')
    mkdir -p "$(dirname -- "$UNIT")"
    {
        printf '%s\n' "$MARKER"
        MB_EXEC="\"$percent\"" awk '/^ExecStart=/ { print "ExecStart=" ENVIRON["MB_EXEC"]; next } { print }' \
            "$SRC/$UNIT_NAME"
    } >"$UNIT.mbnew"
    chmod 644 "$UNIT.mbnew"
    mv -f "$UNIT.mbnew" "$UNIT"
    if has systemctl; then
        user_systemctl daemon-reload || true
    fi
fi

if [ "$SERVICE" = 1 ]; then
    if user_systemctl enable "$UNIT_NAME"; then
        # Never both: the service replaces the entry of the tray's switch.
        rm -f "$AUTOSTART"
        if [ "$active" = 0 ]; then
            if [ "$running" = 1 ]; then
                say "Bridge już działa poza usługą. Zakończ go, potem: systemctl --user start $UNIT_NAME" \
                    "Bridge already runs outside the service. Quit it, then: systemctl --user start $UNIT_NAME"
            elif user_systemctl start "$UNIT_NAME"; then
                say "Usługa włączona i uruchomiona." "Service enabled and started."
            else
                warn "usługa nie wystartowała: systemctl --user status $UNIT_NAME" \
                    "the service did not start: systemctl --user status $UNIT_NAME"
                failed=1
            fi
        fi
    else
        warn "nie udało się włączyć usługi (czy to sesja użytkownika?): systemctl --user enable --now $UNIT_NAME" \
            "could not enable the service (is this a user session?): systemctl --user enable --now $UNIT_NAME"
        failed=1
    fi
elif [ -f "$UNIT" ] && has systemctl && user_systemctl is-enabled --quiet "$UNIT_NAME"; then
    rm -f "$AUTOSTART"
fi

if [ -n "$old" ]; then
    say "Zaktualizowano Moonbase Bridge $old do $VERSION. Dane i ustawienia zostały." \
        "Moonbase Bridge $old is upgraded to $VERSION. Data and settings are kept."
else
    say "Zainstalowano Moonbase Bridge $VERSION." "Moonbase Bridge $VERSION is installed."
fi
if [ "$active" = 1 ]; then
    say "Działa jeszcze stara wersja. Uruchom ponownie (przerwie transmisję): systemctl --user restart $UNIT_NAME" \
        "The old version still runs. Restart it (this cuts a stream): systemctl --user restart $UNIT_NAME"
elif [ "$running" = 1 ]; then
    say "Działa jeszcze stara wersja. Wybierz „Uruchom ponownie” w menu ikony albo zakończ Bridge i uruchom go z menu." \
        "The old version still runs. Choose Restart in the menu of the tray icon, or quit Bridge and start it from the menu."
elif [ "$SERVICE" = 0 ] && [ ! -f "$UNIT" ]; then
    say "Uruchom „Moonbase Bridge” z menu programów. Start przy logowaniu włącza przełącznik w menu ikony
(bez ikony w zasobniku: ./install.sh --service)." \
        "Start Moonbase Bridge from the application menu. The menu of the tray icon can start it at login
(without a tray icon: ./install.sh --service)."
fi
say "Usunięcie: \"$SHARE/install.sh\" --uninstall" "To remove: \"$SHARE/install.sh\" --uninstall"
exit "$failed"
