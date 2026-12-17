# Etap 10, część 3: pomiar kreatora (benchmark)

Cel: kreator automatycznej konfiguracji w Studio wie, jak szybko ten komputer rysuje Program i koduje obraz, więc nie zgaduje profilu. Bridge mierzy, Studio decyduje (`passesSpeed` w Studio). Rozmowa z Studio jest w `contract.md` (1.10).

## Co jest mierzone

- **Renderer.** Prawdziwa scena (tło, osiem kształtów z dwoma gradientami, jedno rozmycie, jeden tekst) rysowana w 1920×1080 i 2560×1440, po około sekundzie każde. Liczone są klatki narysowane i odczytane do pamięci na sekundę. Pierwsze 10 klatek tylko uruchamia zegar.
- **Każdy działający koder H.264** (te z sondy przy starcie) w 1080p: surowe RGBA przez rurę do `ffmpeg -f null -`, ze strumieniowymi opcjami kodera i macierzą koloru, bez `-re` i bez dźwięku. Liczone są klatki na sekundę z `-progress` w oknie 3 s po rozgrzewce 1 s (i co najmniej 30 klatek).
- **Drugi rozmiar kodera.** Koder, który w 1080p osiągnął co najmniej 90 kl./s, jest mierzony w 2560×1440, pozostałe w 1280×720. Bitrate: 720p 4500, 1080p 6000, 1440p 12000 kb/s.

Wynik (`benchmark.state`, `completed`) niesie adapter, próbki renderera i próbki każdego kodera. Pole `encoders[].error` jest ustawione, gdy któryś przebieg kodera się nie udał albo przekroczył 8 s. Próbki, które się udały, zostają.

## Zasady

- Jedno uruchomienie naraz. `benchmark.start` jest odrzucany jako `invalid_state` z `details.reason`: `stream_active` (sesja `running` lub `stopping`), `recording_active` (nagrywanie `starting`, `recording` lub `stopping`; `idle` i `error` nie blokują) albo `benchmark_active`.
- Start transmisji (`stream.start`, `stream.resume`) albo nagrywania (`recording.start`) kończy działający pomiar (powód `stream_started`, `recording_started`) i czeka, aż proces `ffmpeg` pomiaru zniknie (najwyżej 1 s), zanim komenda pójdzie dalej. Niepoprawny start dostaje swój własny błąd. Pomiar nigdy nie powoduje błędu ani zauważalnego opóźnienia startu.
- Argumenty `ffmpeg` transmisji i nagrania są bez zmian (testy złotych wzorców).
- Koniec pomiaru: `user` (`benchmark.cancel`), `no_clients` (żadna karta Studio przez 1 s albo zamknięcie Bridge), `timed_out` (cały przebieg ponad 60 s, stan `failed`), `render_failed`, `encoders_failed`.
- Żadna praca blokująca nie idzie na wątkach asynchronicznych. Pierścień klatek (8 obrazów) jest zwalniany między rozmiarami, a anulowany pomiar nie zostawia procesu, wątku ani dużego bufora.
- Bridge ogłasza `benchmark` tylko z renderem, `ffmpeg`, co najmniej jednym koderem i bez `--simulate-output` i `--test-pattern`.

## Kroki

Bridge:

- [x] B1. `Destination::Discard` (`-f null -`).
- [x] B2. Pomiar kodera (`bridge_encoder::encoder_fps`).
- [x] B3. Pomiar renderera (`bridge_render::bench`).
- [x] B4. Kontrakt 1.10.
- [x] B5. Przebieg, odmowy, ustępowanie transmisji i nagraniu (`crates/moonbase-bridge/src/benchmark.rs`).

## Co sprawdzone

Testy z atrapą pomiarów (czas wstrzymany): kolejność przebiegów, próg 89,9 i 90 kl./s, numeracja kroków, błędny koder, powody odmów, ustępowanie `stream.start` i `recording.start` (w chwili przekazania dalej atrapa nie ma żywego dziecka), anulowanie, ostatnia karta, limit 60 s, jeden pierścień naraz. Testy `bridge-encoder` z atrapą `ffmpeg` (stała szybkość, zawieszenie, wczesne wyjście, brak procesów po anulowaniu) i testy renderera na `llvmpipe`.

## Czego nie sprawdzono

- Na Windows nic: ani rzeczywiste kodery NVENC, AMF i QSV, ani rzeczywisty GPU. Liczby z Linuksa (`llvmpipe`, `libx264`) nie mówią nic o tym sprzęcie.
- Pomiar jest krótki (około 3 s na przebieg). Nie widzi dławienia termicznego ani pracy z jednoczesnym obciążeniem gry czy przeglądarki.
- Kolejka, rura i procesor transmisji nie są mierzone razem: wynik kodera to górna granica, nie obietnica.
- Zabicie dziecka po anulowaniu (`reap`) nie ma testu, który wykryłby jego brak poza czasem: `kill_on_drop` łapie ten sam przypadek.

## Pierwszy pomiar na Windows (16 grudnia 2026)

RX 9070 XT, wersja `debug` programu Bridge, kontrakt 1.10. Cały pomiar trwał 20,2 s i skończył się stanem `completed`.

| Krok | 1920x1080 | 2560x1440 |
| --- | --- | --- |
| Renderer | 304 kl./s | 173 kl./s |
| AMD AMF | 297 kl./s | 165 kl./s |
| x264 (CPU) | 151 kl./s | 88 kl./s |

Anulowanie, start transmisji i start nagrania w trakcie pomiaru nie były jeszcze sprawdzone na Windows. Zrobi to przypadek `bench` w `av-check`.
