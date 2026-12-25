//! Polish texts.

/// Polish text for `key`.
///
/// `{version}`, `{percent}` and `{port}` are replaced by the caller.
pub fn polish(key: &str) -> Option<&'static str> {
    Some(match key {
        "header" => "Moonbase Bridge {version}",
        "header.zip" => "Moonbase Bridge {version} (wersja z zipa)",
        "status.starting" => "Uruchamianie…",
        "status.running.connected" => "Działa na porcie {port} · Studio połączone",
        "status.running.disconnected" => "Działa na porcie {port} · Studio niepołączone",
        "status.live.stream" => "Na żywo: transmisja",
        "status.live.record" => "Na żywo: nagrywanie",
        "status.live.both" => "Na żywo: transmisja i nagrywanie",
        "status.stopping" => "Zamykanie…",
        "status.failed.port" => "Nie działa: port {port} jest zajęty",
        "status.failed.other" => "Nie działa: nie udało się uruchomić",
        "stop_stream" => "Zatrzymaj transmisję",
        "stop_recording" => "Zatrzymaj nagrywanie",
        "open_studio" => "Otwórz Moonbase Studio",
        "check" => "Sprawdź aktualizacje",
        "checking" => "Sprawdzanie aktualizacji…",
        "up_to_date" => "Masz najnowszą wersję",
        "check_failed" => "Nie udało się sprawdzić aktualizacji",
        "install" => "Zainstaluj aktualizację {version}",
        "install_downloaded" => "Zainstaluj pobraną aktualizację {version}",
        "downloading" => "Pobieranie {version}… {percent}%",
        "installing" => "Instalowanie {version}…",
        "get_from_site" => "Pobierz wersję {version} ze strony",
        "whats_new" => "Co nowego w {version}",
        "open_logs" => "Otwórz folder z logami",
        "autostart" => "Uruchamiaj razem z Windows",
        "restart" => "Uruchom ponownie",
        "quit" => "Zakończ",
        "confirm.live" => "Trwa transmisja lub nagranie. Zamknięcie Bridge przerwie je od razu.\n\nZakończyć mimo to?",
        "refuse.install" => {
            "Trwa transmisja lub nagranie. Zatrzymaj je w Moonbase Studio, a potem zainstaluj aktualizację."
        }
        "notice.update_found.title" => "Dostępna aktualizacja Bridge",
        "notice.update_found.text" => {
            "Wersja {version} jest gotowa. Kliknij ikonę Moonbase Bridge w zasobniku, aby ją pobrać."
        }
        "notice.up_to_date.text" => "Moonbase Bridge {version} jest aktualny.",
        "notice.check_failed.text" => "Sprawdź połączenie z internetem i spróbuj ponownie za chwilę.",
        "notice.download_failed.title" => "Nie udało się pobrać aktualizacji",
        "notice.download_failed.text" => "Pobieranie wersji {version} nie powiodło się. Spróbuj ponownie za chwilę.",
        "notice.verify_failed.title" => "Pobrany plik jest uszkodzony",
        "notice.verify_failed.text" => {
            "Plik wersji {version} nie zgadza się z sumą kontrolną i został usunięty. Spróbuj pobrać go ponownie."
        }
        "notice.deferred.title" => "Aktualizacja czeka na koniec transmisji",
        "notice.deferred.text" => {
            "Wersja {version} jest pobrana. Zainstaluj ją z menu ikony, gdy zakończysz transmisję lub nagrywanie."
        }
        "notice.install_failed.title" => "Nie udało się zainstalować aktualizacji",
        "notice.install_failed.text" => {
            "Instalator się nie uruchomił. Bridge nadal działa. Spróbuj ponownie albo pobierz wersję ze strony."
        }
        "notice.already_running.title" => "Moonbase Bridge już działa",
        "notice.already_running.text" => "Moonbase Bridge już działa — ikona jest tutaj, w zasobniku.",
        "notice.start_failed.title" => "Moonbase Bridge nie wystartował",
        "notice.start_failed.port" => {
            "Port {port} jest zajęty przez inny program. Zamknij go albo uruchom Bridge na innym porcie."
        }
        "notice.start_failed.other" => "Wystąpił błąd podczas uruchamiania. Szczegóły są w folderze z logami.",
        "autostart.linux" => "Uruchamiaj po zalogowaniu",
        "notice.update_found.linux" => {
            "Wyszła wersja {version}. Otwórz menu ikony Moonbase Bridge, aby pobrać ją ze strony."
        }
        "notice.already_running.linux" => "Moonbase Bridge już działa.",
        "confirm.menu.info" => "Trwa transmisja lub nagrywanie",
        "confirm.menu.quit" => "Przerwij i zakończ",
        "confirm.menu.restart" => "Przerwij i uruchom ponownie",
        "confirm.menu.notice" => {
            "Trwa transmisja lub nagrywanie. Aby je przerwać, otwórz menu ponownie i potwierdź tam."
        }
        _ => return None,
    })
}
