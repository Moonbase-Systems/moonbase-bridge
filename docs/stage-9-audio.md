# Etap 9: Miks programu

Rozpisanie etapu 9 z [plan.md](./plan.md) (STU-29). Cel: Bridge sam miksuje dźwięk programu według dokumentu i wysyła go do `ffmpeg` razem z obrazem, zamiast `anullsrc`. Kanały mają głośność, mute i balans jak w mikserze Studio. Efekty (EQ, filtr górnoprzepustowy, kompresor, bramka, limiter) brzmią tak samo jak w Studio. Studio w trybie połączonym pokazuje mierniki z Bridge, a odsłuch gra Bridge. Utrata mikrofonu nie zatrzymuje obrazu ani RTMP. Najpierw Windows. Linux idzie na sam koniec, razem z [linux-plan.md](./linux-plan.md).

## Stan wyjściowy

- Etap 8 jest zamknięty na Windows. Ten etap jest na `feature/program-audio` w obu repozytoriach, odbitej od `dev`.
- **Enkoder.** `Input::RawPipe` daje obraz ze stdin, a dźwięk to `-re -f lavfi -i anullsrc` (`bridge-encoder/src/args.rs:96-114`). Pisarz klatek `FrameWriter` trzyma zegar strumienia i pisze jedną klatkę na tik (`process.rs:296-359`). Przed `live` przesuwa zegar, zamiast pomijać tiki (`process.rs:343-348`). Częstotliwość próbkowania i liczba kanałów przychodzą z `settings.audio` przez `StreamSettings` (`bridge-session/src/session.rs:103-107, 173, 191`) i trafiają do `-ar` i `-ac`.
- **Dekoder wideo.** `ffmpeg` dekoduje pliki z `-an` (`bridge-encoder/src/decode/args.rs:43`). Dźwięk z wideo i animacji jest dziś wyrzucany.
- **Model dokumentu.** `bridge-project` czyta już `audioMixer`, czyli master, kanały i efekty z parametrami (`bridge-project/src/audio.rs`), a także `AudioSource { assetId?, deviceId? }` (`source.rs:216-224`). Nie czyta szyny nakładek `audioMixer.overlay` (komentarz w `audio.rs:12`). Nie czyta też `settings.audio.monitorDeviceId` (`settings.rs:99-108`). Fixtura `tests/fixtures/studio/audio-mixer.json` ma kanały z efektami.
- **Urządzenia.** Lista wejść i wyjść audio idzie z `IMMDeviceEnumerator` (`bridge-platform/src/windows/audio.rs:67-71`). `deviceId` to identyfikator punktu końcowego MMDevice, stały między restartami (krok B etapu 8). `windows` 0.62 ma już włączone `Win32_Media_Audio`, `Win32_System_Threading` i `Win32_System_Variant`.
- **Zegar.** `MediaClock` stoi na QPC (`bridge-platform/src/clock.rs`). D1a etapu 8 zapowiedział ten sam zegar dla próbek audio.
- **Sesje.** `SourceManager` daje subskrypcje RAII, linger 10 s, ponowną próbę co 2 s i odstępy 1, 2, 5, 10 s (`manager.rs:19-30, 77-90`). Typy są jednak związane z klatkami (`LiveSource`, `VideoFrame`).
- **Renderer.** Odczyt klatki idzie przez pierścień 3 buforów (`bridge-render/src/gpu.rs:375`). Klatka w `FrameBus` jest więc o dwa tiki starsza niż tik pisarza.
- **Kontrakt 1.5.** Zdarzeń audio nie ma. Kolejka zdarzeń na gniazdo ma 64 ramki, a gniazdo, które nie nadąża, jest zamykane z `1008` (`bridge-server/src/publisher.rs:14`).
- **Studio (krok F etapu 8).** W trybie połączonym mikrofon wybiera się z listy Bridge. Mimo to dźwięk gra przeglądarka: otwiera mikrofon o tej samej nazwie (lustro w `composables/useStudioAudioDevices.ts:97-106, 245-266`). Odsłuch gra przeglądarka przez `setSinkId`.
- **ADR do poprawy w kroku A:**
  - ADR-002 mówi `cpal`, a etap 8 przeszedł na `windows`.
  - ADR-003 mówi „PCM na stdin”.
  - ADR-011 mówi `anullsrc`.

## Spis ze Studio

Stan `moonbase-studio-web` na `feature/program-audio` z 14 grudnia 2026. Bridge ma brzmieć tak samo. Każda liczba niżej pochodzi z kodu Studio albo ze specyfikacji Web Audio, którą Studio wykonuje.

**Graf kanału** (`infrastructure/audio/audio-engine.ts:494-519`):

    źródła (suma) → trim → efekty → fader → panorama → mute → miernik ─┬→ wysyłka na program → master
                                                                        └→ wysyłka na odsłuch → wyjście odsłuchu

- Tylko źródła `audio` mogą wejść do kanału (`application/commands/mixer-commands.ts:89-90`). Jedno źródło należy najwyżej do jednego kanału (walidacja w `schemas/project-file.schema.ts:550-570`).
- Wartości gainów: `trim.gain = dbToGain(trimDb)` i `fader.gain = dbToGain(faderDb)`, gdzie `dbToGain(db) = 10^(db/20)` (`models/audio.domain.ts:90`). Do tego `pan.pan = pan` i `mute.gain = muted ? 0 : 1`. Wszystkie są ustawiane od razu, bez rampy (`audio-engine.ts:340-343`).
- Zakresy: trim −24…24 dB, fader −60…12 dB, pan −1…1 (`audio.domain.ts:25-34`). Fader −60 dB to 0,001, nie zero.
- Liczba kanałów sygnału w kanale: mono, gdy wszystkie źródła są mono. W przeciwnym razie stereo (`GainNode` w trybie `max`). Panorama zawsze oddaje stereo. **Wyjątek: kompresor.** Węzeł `DynamicsCompressorNode` ma zawsze dwa wyjścia, więc kanał mono z kompresorem dochodzi do panoramy jako stereo, a środek daje 0 dB, nie −3 dB (C2).
- Panorama to `StereoPannerNode` według specyfikacji Web Audio:
  - wejście mono: `x = (pan + 1) / 2`, `L = in·cos(xπ/2)`, `R = in·sin(xπ/2)`. Środek daje −3 dB na każdą stronę;
  - wejście stereo, `pan ≤ 0`: `x = pan + 1`, `L = inL + inR·cos(xπ/2)`, `R = inR·sin(xπ/2)`;
  - wejście stereo, `pan > 0`: `x = pan`, `L = inL·cos(xπ/2)`, `R = inR + inL·sin(xπ/2)`. Przy skrajnej panoramie kanały się sumują.
- `syncOffsetMs` (−1000…1000) jest zapisany, ale przeglądarka go nie stosuje (`audio.domain.ts:48`). Pole `filters` kanału jest stare i nieużywane.

**Trasowanie** (`application/audio-routing.ts`):

- Kanał gra w scenie (`enabledInScene`), gdy jest `global` albo scena ma widoczny element `audioVisual` z jego `channelId` (`audio.domain.ts:139-142`, `composables/useStudioAudioEngine.ts:35-61`). **Studio bierze scenę edytora (`activeSceneId`), nie Program.**
- `routeChannel`:
  - kanał nieaktywny w scenie: ani program, ani odsłuch;
  - program: `monitoring !== 'monitor'`;
  - odsłuch: jeśli w scenie jest solo, to `solo`, w przeciwnym razie `monitoring !== 'off'`.
- Solo nigdy nie zmienia programu. Mute jest przed rozdziałem, więc wycisza oba.

**Master** (`audio-engine.ts:442-454`): suma → efekty → `volume` (liniowo 0…1, nie dB) → mute → miernik → program. Odsłuch to osobna suma, bez efektów mastera i bez `volume`, prosto na wyjście (`audio-engine.ts:456-457`).

**Szyna nakładek** (`audio-engine.ts:461-475`, `models/overlay-sound.domain.ts`):

- Tor: wejście → efekty → fader (dB, rampa 20 ms) → mute (rampa 20 ms) → miernik.
- Program idzie na **wejście mastera**, odsłuch idzie na odsłuch.
- `routeOverlayBus`:
  - program: `monitoring !== 'monitor'`;
  - odsłuch: jeśli jest solo kanału albo solo szyny, to `bus.solo`, w przeciwnym razie `monitoring !== 'off'`.
- Głos (`infrastructure/audio/overlay-voice.ts`): gain `dbToGain(volumeDb)` (−24…12) albo 0 przy `muted`. Zmiana gainu to rampa liniowa 20 ms. Do tego `playbackRate` 0,25–4, `loop`, a także `startTimeSec` i `endTimeSec` (pętla między nimi).
- Kiedy dźwięk gra, decyduje Studio (`application/overlay-playback-session.ts`): operator ręcznie, bo system alertów usunięto. Wyzwalaczy, limitów instancji, cooldownu, kolejki i polityki zmiany sceny już nie ma. Port do silnika to `OverlayAudioPort` (`overlay-playback-session.ts:36-42`): `loadBuffer`, `start`, `stop`, `setGain`, `retain`.

**Efekty** (`models/audio-effect.domain.ts`, `infrastructure/audio/effects/`):

- Wyłączony efekt wypada z toru. Zmiana listy włączonych efektów (ich id i typów) przebudowuje łańcuch z przenikaniem 20 ms między starym a nowym (`effect-insert.ts:4`). Zmiana parametru to `setTargetAtTime` ze stałą 15 ms.
- `eq-band`: `BiquadFilterNode`, filtry `peaking`, `lowshelf`, `highshelf` i `notch` (`biquad-response.ts:24-42`). Zakresy: 20–20 000 Hz, ±18 dB, Q 0,1–18. Domyślnie `peaking`, 1000 Hz, 0 dB, Q 1. Wzory według specyfikacji Web Audio (książka kucharska RBJ), `w0 = 2π·f/fs`, `A = 10^(G/40)`:
  - `peaking`: `α = sin w0 / (2Q)`;
  - `lowshelf` i `highshelf`: `S = 1`, więc `α = sin w0 / √2`. **Q nie działa**;
  - `notch`: `α = sin w0 / (2Q)`, gain nie działa (Studio wpisuje 0).
- `high-pass`: `highpass`, 20–20 000 Hz, Q 0,1–10, domyślnie 80 Hz i Q 0,707. **W Web Audio Q filtra górnoprzepustowego jest w dB:** `α = sin w0 / (2·10^(Q/20))`. Domyślne 0,707 to więc liniowe Q ≈ 1,085, czyli mały garb.
- `compressor`: `DynamicsCompressorNode` z `threshold`, `knee`, `ratio`, `attack` i `release` w sekundach, a za nim `GainNode` z `dbToGain(makeupDb)` (`compressor-node.ts:19-30`).
  - Zakresy: próg −100…0, kolano 0…40, ratio 1…20, atak 0…1000 ms, zwolnienie 0…1000 ms, makeup −12…24 dB.
  - Domyślnie: −18, 12, 3, 10 ms, 120 ms, 0 dB.
  - Węzeł Chrome sam dokłada: opóźnienie wyprzedzające 6 ms, automatyczny makeup `(1/fullRangeGain)^0,6`, zwolnienie adaptacyjne i detekcję po największej wartości z kanałów.
  - Studio pokazuje `reduction` węzła.
- `noise-gate`: worklet `public/audio-worklets/noise-gate-processor.js` (ten sam wzór w `dynamics-envelope.ts:27-50`).
  - Na próbkę: `peak = max|x|` z kanałów, `open = peak ≥ 10^(thr/20)`.
  - Gdy otwarta: cel 1, `hold = holdSec·fs`. Gdy `hold > 0`: cel 1, `hold -= 1`. W przeciwnym razie cel `10^(range/20)`.
  - `env += (cel − env)·(1 − e^(−1/(τ·fs)))`, gdzie `τ` to atak przy otwartej albo trzymanej bramce, a w przeciwnym razie zwolnienie (najmniej 0,1 ms). Na początku `env = 1`.
  - Zakresy: próg −80…0, atak 0,1…200 ms, hold 0…2000 ms, zwolnienie 5…2000 ms, zakres −80…0 dB. Domyślnie −40, 5, 80, 150, −60.
  - Parametry są stałe przez kwant 128 próbek.
- `limiter`: wejście → `DelayNode(lookahead)` → VCA. Detektor `public/audio-worklets/limiter-processor.js` liczy się na sygnale **bez** opóźnienia:
  - `needed = peak > ceil ? ceil/peak : 1`;
  - spadek gainu natychmiastowy, powrót z `1 − e^(−1/(release·fs))`.
  - Zakresy: sufit −24…0 dB, zwolnienie 5…500 ms, lookahead 1…20 ms. Domyślnie −1 dB, 80 ms, 5 ms.
  - **Błąd w Studio, poprawiony:** `vca` jest nowym `GainNode` z wartością 1, a detektor jest podłączony do `vca.gain` (`build-effect.ts`). Web Audio dodaje sygnał do wartości parametru, więc gain byłby `1 + g`: +6 dB w spoczynku, a limiter nigdy nie schodziłby poniżej 1×. Commit `73009e1` ustawił `vca.gain.value = 0`.
  - **Drugi błąd w Studio, poprawiony w kroku C:** detektor nie miał `outputChannelCount`, więc przy stereo miał dwa wyjścia, a pisał tylko pierwsze. Parametr audio dostaje sygnał zmiksowany do mono jako `0,5·(L+R)`, więc gain wynosił `0,5·g`, czyli −6 dB na stereofonicznej magistrali. Teraz `{ outputChannelCount: [1] }` (commit `534a67b`), a Bridge stosuje `g`.

**Mierniki** (`audio-engine.ts:562-615`, `audio.domain.ts:114-133`):

- `AnalyserNode` za mute. Dane czasowe są zmiksowane do mono (`(L+R)/2`), okno 2048 próbek, odczyt co klatkę animacji.
- `peak = max|x|`, `rms = √(Σx²/n)`, dB to `max(−60, 20·log10 a)`, a zero daje −60.
- Balistyka w Studio:
  - RMS rośnie jako `0,35·stare + 0,65·now`, a opada jako `0,82·stare + 0,18·now`;
  - szczyt jest trzymany 800 ms.
- Kompresor zgłasza redukcję w dB na id efektu.

**Źródła dźwięku w Studio:**

- `deviceId` mikrofonu: identyfikator przeglądarki (Standalone) albo MMDevice z Bridge (połączony, lustro z kroku F).
- `deviceId: "system"`: dźwięk systemu z `getDisplayMedia` (`components/scenes-sidebar/OverlaySoundList.vue:200-224`).
- `deviceId: "moonbase:browser-tab"`: dźwięk karty dla źródeł `browser` (`models/source.domain.ts:44`).
- `assetId`: plik w pętli przez `<audio loop>` (`audio-engine.ts:278-300`). Gra od uzbrojenia przez operatora.
- Wideo i animacje są zawsze wyciszone (`infrastructure/pixi/pixi-composition-engine.ts:598, 1463`). `volume` i `muted` wideo oraz `volume` animacji nic nie robią.
- `CameraSource.settings.audioInputDeviceId` nie ma interfejsu, jest tylko w fixturze.

## Decyzje

### D1. Crate `bridge-audio` i podział jak w etapie 8

- **`bridge-audio`** (dowolny system, bez `unsafe`):
  - plan miksu z dokumentu (czysta funkcja);
  - DSP;
  - silnik miksu na własnym wątku;
  - pierścienie, kompensacja dryfu, mierniki;
  - `PcmBus` dla enkodera.

  Zależy od `bridge-project`, `bridge-session` (`ProgramView`) i `bridge-platform` (`MediaClock`, `LiveStatus`, `LiveError`, typy przechwytywania).
- **`bridge-platform`**:
  - typy przechwytywania dźwięku (`AudioKey`, `AudioCapture`) i menedżer sesji audio;
  - WASAPI pod `cfg(windows)`: wejścia, loopback i wyjście odsłuchu.
- **`bridge-encoder`**:
  - dekoder plików audio przez `ffmpeg` (D7), tak jak `VideoSessions` opakowuje sesje systemu;
  - transport PCM do `ffmpeg` (D12).

```rust
/// Co przechwytuje sesja audio. Jedna sesja na klucz, wielu czytelników.
pub enum AudioKey {
    /// Wejście: identyfikator punktu końcowego MMDevice.
    Input { endpoint: String },
    /// Dźwięk systemu bez odsłuchu Bridge (D6).
    System,
    /// Plik z cache assetów, w pętli (D7).
    File { sha256: String },
}

/// Strona czytelnika. Klonuje się, bo kilka subskrypcji dzieli jedną sesję.
pub struct AudioLive {
    /// Format ostatniego otwarcia. `None` do pierwszego otwarcia.
    pub format: watch::Receiver<Option<AudioFormat>>,
    /// Ten sam status co źródła obrazu.
    pub status: watch::Receiver<LiveStatus>,
    // Pierścień SPSC próbek f32 (przeplot) i znaczniki czasu `MediaClock` co pakiet.
    // `take_reader()` oddaje czytelnika najnowszego pierścienia dokładnie raz.
}
```

Pierścień jest SPSC, a każde otwarcie sesji tworzy nowy, być może w innym formacie. Dlatego czytelnik nie jest polem: `AudioLive::take_reader()` oddaje go raz, a wątek sterujący miksera zakłada na nim kompensator dryfu. Sesja nazywa się `AudioSession`, a jej fabryka `AudioSessionFactory`.

`SourceManager` z etapu 8 jest związany z klatkami. Uogólnianie go przed terminem jest ryzykowne. Menedżer audio ma te same zasady (RAII, linger 10 s, `RETRY`) i używa tych samych stałych. `RECOVERY_DELAYS` nie dotyczy dźwięku: ma tylko utratę urządzenia GPU, a dźwięk nie używa GPU. Ma osobny kod, około 250 linii, z testami na atrapie sesji. Uogólnienie obu idzie do „Poza etapem”.

### D2. Format wewnętrzny: 48 kHz, f32, stereo, blok 10 ms

- Mikser zawsze liczy w 48 kHz i f32. Blok ma 480 ramek (10 ms). Po panoramie wszystko jest stereo, jak w Studio.
- Do `ffmpeg` idzie 48 kHz stereo. `ffmpeg` przelicza na `settings.audio.sampleRate` i `channels` (`-ar`, `-ac` już są w `args.rs:140-143`). Mikser nie startuje więc od nowa przy zmianie tych pól. Zmiana w trakcie transmisji i tak czeka do `stream.stop`, bo ustawienia strumienia są zamrożone.
- Studio też liczy w częstotliwości urządzenia, zwykle 48 kHz. Złote liczby (D9) są liczone w 48 kHz.

### D3. Zegar i dryf

- **Zegar główny to `MediaClock` (QPC).** Na nim stoją pisarz klatek (tokio `Instant` na Windows to QPC), znaczniki WASAPI (`GetBuffer` oddaje pozycję QPC) i znaczniki klatek WGC.
- **Mikser liczy, ile bloków należy się do teraz.** Wątek budzi się co około 10 ms. Robi tyle bloków, ile wynika z `(now − start)·48000/480`. Spóźnione wybudzenie nie zmienia liczby próbek, tylko chwilę ich powstania. Wątek ma priorytet MMCSS „Pro Audio” (`AvSetMmThreadCharacteristicsW`).
- **Dryf urządzeń.**
  - Zegar karty dźwiękowej różni się od QPC o ±50–200 ppm. Przy 100 ppm to 360 ms na godzinę.
  - Każde źródło ma pierścień z docelowym zapasem 30 ms. Gdy braki się powtarzają (PipeWire z cyklem 1024 lub 2048 próbek), zapas tego źródła rośnie, najwyżej do 100 ms, i jego dźwięk jest o tyle późniejszy. Tak samo odsłuch.
  - Mikser czyta z niego przez resampler asynchroniczny `rubato` 5.1: `Async::<f32>::new_sinc(…, FixedAsync::Output)` z sinc o długości 64 i interpolacją liniową. Bufory to adaptery `audioadapter` (`InterleavedSlice`). Stosunek to stosunek formatów razy korekta z regulatora PI na poziomie zapasu, ograniczona do ±1000 ppm i zmieniana płynnie (`Adjustable::set_resample_ratio_relative(…, true)`).
  - Ten sam resampler zamienia 44,1 kHz urządzenia na 48 kHz. Nie używamy `AUTOCONVERTPCM` WASAPI: jedna ścieżka konwersji, ta sama później na Linuksie.
- **Odsłuch** ma ten sam kompensator, odwrotnie: mikser pisze w tempie QPC, a urządzenie czyta w swoim.
- **Pliki** (D7) nie dryfują. Dekoder pisze w tempie zapotrzebowania miksera, a pełny potok zatrzymuje `ffmpeg`, jak przy wideo.
- `rubato` 5.1.1 (MIT lub Apache-2.0, bez funkcji `fft_resampler`) i `rtrb` 0.4.1 (MIT lub Apache-2.0) przechodzą `deny.toml` bez wyjątków. Ich zależności (`audioadapter*`, `windowfunctions`, `num-*`) to MIT lub Apache. Sprawdza to `just deny`.

### D4. Mikrofony na Windows: WASAPI przez crate `windows`

Kandydaci:

| Droga | Za | Przeciw |
| --- | --- | --- |
| `cpal` | jedna biblioteka dla Windows i Linuksa | nie otwiera urządzenia po identyfikatorze MMDevice, tylko po nazwie, a dwa takie same mikrofony USB mają tę samą nazwę (krok F etapu 8). Błędy są ogólne (`BackendSpecific`), więc nie da się odróżnić `device_busy` od `permission_denied`. Nie ma loopbacku procesu (D6) ani znaczników QPC |
| crate `wasapi` | cienka nakładka, ma loopback procesu | przypina własną wersję `windows`, czyli drugą kopię crate'a w drzewie i dłuższy build |
| `windows` 0.62 wprost | już w drzewie, funkcje włączone, pełne HRESULT, QPC, loopback procesu | więcej kodu `unsafe` (około 400 linii) |

**Wybór: `windows` wprost**, tak jak `IMFSourceReader` zamiast `nokhwa` w etapie 8. ADR-002 dostaje nowy wiersz: „Audio I/O: `windows` (WASAPI) / `pipewire`”.

- **Otwarcie.**
  1. `IMMDeviceEnumerator::GetDevice(endpoint)`, potem `Activate::<IAudioClient>`.
  2. `GetMixFormat`.
  3. `Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 20 ms)`.
  4. `SetEventHandle`, `GetService::<IAudioCaptureClient>`.
- **Wątek urządzenia** z MMCSS czeka na zdarzenie (najwyżej 100 ms). W pętli robi `GetNextPacketSize` → `GetBuffer`, kopiuje do pierścienia, a znacznik QPC przelicza na `MediaClock`. Flagi:
  - `SILENT`: zera;
  - `DATA_DISCONTINUITY`: licznik i ponowne ustawienie zapasu;
  - `TIMESTAMP_ERROR`: pakiet bez znacznika.
- **Kanały urządzenia.** Mono zostaje mono, stereo zostaje stereo, tak jak w Studio. Więcej niż 2 kanały: pierwsze dwa i ostrzeżenie w logu raz.
- **Błędy** (mapowane z HRESULT, test mapowania jako czysta funkcja):
  - `E_NOTFOUND` z `GetDevice`, urządzenie nieaktywne albo `AUDCLNT_E_DEVICE_INVALIDATED` w trakcie: `device_lost`;
  - `AUDCLNT_E_DEVICE_IN_USE` (inny program w trybie wyłącznym): `device_busy`;
  - `E_ACCESSDENIED` przy `Activate` (Ustawienia → Prywatność → Mikrofon → aplikacje klasyczne): `permission_denied`;
  - inne: `device_lost` z HRESULT w `message`.
- **Ponowne próby** co 2 s (`RETRY`), tak jak kamera. Wyjęty mikrofon USB wraca pod tym samym identyfikatorem punktu końcowego i sesja otwiera się sama.
- Identyfikator przeglądarki zostaje w dokumencie, gdy mikrofon wybrano w Standalone i nie było dopasowania (krok F etapu 8). Bridge zgłasza wtedy `device_lost`, tak jak przy kamerze.
- Zgoda na mikrofon, tak jak na kamerę, zależy od ścieżki programu. `just run-win` już kopiuje `.exe` do `%LOCALAPPDATA%` (krok E etapu 8).

### D5. Sesje audio i odbiorcy

- Klucz sesji to `AudioKey`. Dwa źródła z tym samym `deviceId` czytają jedną sesję. Mikser czyta każdą sesję raz na blok i rozdaje próbki źródłom.
- **Otwarte są wszystkie źródła z kanałów wczytanego dokumentu, nie tylko te, które grają w scenie programu.** Mierniki w Studio pokazują każdy kanał (miernik jest przed wysyłkami), a otwieranie mikrofonu przy „Na program” dawałoby przerwę. Kanał spoza sceny jest cichy przez trasowanie (D8).
- Zamknięcie: 10 s po zniknięciu źródła z dokumentu albo po zamknięciu dokumentu, tak jak w etapie 8.
- Otwarcie i ponowna próba idą w wątku menedżera. Mikser nigdy na nie nie czeka: źródło bez danych jest ciche.
- Testy na atrapie sesji: wspólna sesja, linger, anulowanie, ponowna próba, zmiana `deviceId` źródła.

### D6. Dźwięk systemu i aplikacji

- **`deviceId: "system"`** to dźwięk systemu **bez odsłuchu Bridge**: loopback procesu w trybie wykluczenia.
  - `ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK)` z `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`, `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE` i PID Bridge.
  - Bez wykluczenia odsłuch z mikrofonem wraca do programu z opóźnieniem jako echo.
  - Format podaje Bridge (48 kHz, f32 albo PCM 16 bit, do sprawdzenia w kroku I), bo `GetMixFormat` tu nie działa.
  - Wymaga Windows 11 albo Windows 10 od kompilacji 20348 (według przykładu Microsoftu „ApplicationLoopback”, do potwierdzenia na Windows 10).
- **Zapas:** zwykły loopback domyślnego wyjścia (`AUDCLNT_STREAMFLAGS_LOOPBACK`). Gdy odsłuch gra na tym samym urządzeniu, log ostrzega raz (pytanie 8).
- Loopback nie daje pakietów, gdy system milczy. Brak danych to cisza, a nie `device_lost`.
- Zmiana domyślnego wyjścia: przy zwykłym loopbacku lista urządzeń (co 2 s, `isDefault`) otwiera sesję na nowym. Loopback procesu nie zależy od wyjścia.
- **`moonbase:browser-tab`**: Bridge nie renderuje źródeł `browser`, więc źródło zgłasza `unsupported` raz, a kanał jest cichy.
- **Dźwięk pojedynczej aplikacji:** dokument nie ma takiego źródła, Studio też nie. Loopback procesu w trybie włączenia to ten sam kod, więc to później tanie. Idzie do „Poza etapem”.

### D7. Pliki audio, wideo i animacje, dźwięki nakładek

- **Źródło `audio` z `assetId`.** `ffmpeg` dekoduje plik z cache (`-stream_loop -1 -i … -vn -f f32le -ar 48000 -ac 2 pipe:1`) w tempie miksera. Gra w pętli od wczytania dokumentu, jak `<audio loop>` w Studio po uzbrojeniu. Błędy jak przy wideo: brak pliku `asset_missing`, zły plik `decode_failed`, brak `ffmpeg` `unsupported`. Po 2 s Bridge otwiera dekoder ponownie.
- **Dźwięk wideo i animacji nie wchodzi do miksu w etapie 9.** Studio go nie gra (wideo jest wyciszone), a dokument nie ma kanału na dźwięk wideo: tylko źródła `audio` wchodzą do kanałów. Bridge zostawia `-an`.
  - **Zmiana (etap 10, kontrakt 1.11, cecha `visual_audio`).** Kanał może listować źródło `video` albo `animation` z plikiem wideo, a Bridge gra dźwięk razem z obrazem, jednym dekoderem `ffmpeg` (AVI na rurze). Opis, limity i to, co niesprawdzone: [stage-10-visual-audio.md](./stage-10-visual-audio.md). Stare zdanie o `-an` dotyczy już tylko Bridge bez tej cechy, klucza bez `sound` i pliku bez ścieżki dźwięku.
- **Dźwięki nakładek.**
  - Kiedy dźwięk gra, decyduje Studio (`OverlayPlaybackController`), ręcznie. Wyzwalaczy, kolejki, limitów i cooldownu już nie ma. Bridge gra głosy na komendy z D15.
  - W trybie połączonym Studio dostaje adapter portu `OverlayAudioPort`, który wysyła komendy zamiast grać w WebAudio. Bridge zgłasza koniec głosu zdarzeniem.
  - Pliki nakładek już są w cache Bridge, bo Studio wysyła wszystkie assety z `sha256` (`application/bridge-asset-upload.ts:30-45`).
  - Bridge dekoduje plik raz do pamięci (f32 48 kHz) i trzyma go w cache w pamięci do 256 MB (LRU).
  - Głos: gain `dbToGain(volumeDb)` z rampą 10 ms przy zmianie (J4), `playbackRate` przez interpolację, `loop`, `startTimeSec` i `endTimeSec` jak w `overlay-voice.ts`. Wchodzi na szynę nakładek (D8).
  - Dźwięki z adresu `https` w etapie 9 nie grają w Bridge (alerty z `playUrl` usunięto ze Studio).

### D8. Graf miksu jak w Studio

`MixPlan` to czysta funkcja `(ProgramView, ustawienia) → plan`. Wejście daje `ProgramView` z `bridge-session/src/driver.rs:130-146`. Plan zawiera:

- kanały w kolejności dokumentu: źródła, trim, efekty, fader, panorama, mute i dwie wysyłki;
- master: efekty, `volume`, mute;
- szynę nakładek: efekty, fader, mute i wysyłki.

Kolejność i wzory są dokładnie takie, jak w „Spisie ze Studio”.

- **Scena programu, nie edytora.** `enabledInScene` liczy się ze sceny Program: `global` albo widoczny `audioVisual` z `channelId` w scenie programu. W trybie połączonym operator słyszy i widzi na miernikach to, co idzie na antenę (pytanie 4).
- **Mute i fader** idą rampą 10 ms (jeden blok). Studio ustawia je od razu, a Chrome może przy tym kliknąć. Ramp nie słychać, a w Bridge chronią przed trzaskiem na antenie.
- **Parametry efektów** dochodzą do nowej wartości z wygładzeniem o stałej 15 ms, jak `setTargetAtTime`. Współczynniki biquada są liczone co 32 próbki, dopóki wartość się zmienia.
- **Zmiana łańcucha** (inne włączone efekty albo inna kolejność): nowy łańcuch powstaje poza wątkiem miksera, a mikser przenika stary w nowy przez 20 ms.
- Nieznany typ efektu: pominięty, ostrzeżenie w logu raz. Nieznane `monitoring`: tak, jak `off`.
- **Odsłuch** to suma wysyłek odsłuchowych kanałów i szyny nakładek, bez efektów mastera.

### D9. DSP: własny kod, zgodny z Web Audio

ADR-002 już to rozstrzyga: `fundsp` odpadł. Bridge ma własny kod, mały i testowany na buforach.

- **Biquad** w f64 (stan i współczynniki), postać Direct Form I. Wzory z „Spisu”, w tym Q w dB dla górnoprzepustowego i shelfy bez Q. Bridge kopiuje zachowanie Web Audio, a nie poprawia go (pytanie 3).
- **Bramka** to port workleta 1:1, z `hold` jako liczbą próbek bez zaokrąglania (tak gra worklet; `stepGate` w TS zaokrągla).
- **Limiter** jak w Studio, ale z gainem `g` zamiast `1 + g`. Studio poprawia swoje błędy (`vca.gain.value = 0` i `outputChannelCount: [1]`, patrz „Spis ze Studio”). Bez tego Bridge i Studio brzmią różnie.
- **Kompresor** to port jądra kompresora Chromium (`DynamicsCompressorKernel`, BSD-3, nota licencyjna w nagłówku pliku):
  - krzywa z kolanem;
  - opóźnienie 6 ms;
  - automatyczny makeup `(1/fullRangeGain)^0,6`;
  - zwolnienie adaptacyjne;
  - detekcja po największej wartości z kanałów, przetwarzanie co 32 próbki;
  - plus makeup użytkownika.

  Gdy port zajmie więcej niż dzień, zapasem jest prosty kompresor z tą samą krzywą statyczną, makeupem i atakiem/zwolnieniem jednobiegunowym. Zgodność jest wtedy tylko w stanie ustalonym (pytanie 10).
- **Zasady czasu rzeczywistego.**
  - W `process` nie ma alokacji, blokad ani logów.
  - Bufory są przydzielone przy budowie grafu.
  - Nowy graf przychodzi kolejką `rtrb`, a stary wraca drugą kolejką do zwolnienia poza wątkiem.
  - Liczniki to atomiki, a logi pisze wątek sterujący.
  - W testach `process` jest owinięty w `assert_no_alloc` z `bridge-audio`: własny licznik alokacji (`GlobalAlloc` nad `System`, flaga i licznik w `thread_local`), tylko pod `cfg(test)`. Crate `assert_no_alloc` ma licencję BSD-1-Clause, której `deny.toml` nie dopuszcza, więc go nie używamy i `deny.toml` zostaje bez wyjątku.
- **Złote liczby.**
  - Bramka i limiter: Studio dokłada do `pnpm bridge:fixtures` plik `audio-dynamics.json` z `stepGate` i `stepLimiter` na sygnałach testowych (skok, impulsy, sinus z obwiednią). Tolerancja to 1e-6. `hold` w testach to zawsze całkowita liczba próbek, więc nie trzeba pozwalać na ±1 próbkę.
  - Biquad: wzory z „Spisu” plus odpowiedź z Chrome. Mała strona `scripts/audio-goldens.html` w Studio, uruchamiana ręcznie w Chrome, zapisuje `getFrequencyResponse` w 48 punktach (`EQ_CURVE_POINTS`) dla kilkunastu ustawień. Plik trafia do `crates/bridge-audio/tests/goldens/`. Tolerancja 0,05 dB.
  - Kompresor: ta sama strona renderuje w `OfflineAudioContext` (48 kHz) sinus 1 kHz ze skokami −40 → −6 → −40 dBFS i paczkami dla 4 ustawień. Do porównania idzie RMS co 10 ms. Tolerancja ±0,5 dB w stanie ustalonym i ±1,5 dB w przejściach była planem z góry. Port jest 1:1 tej samej wersji Chromium, więc test ma 0,1 dB na okno 10 ms (C9).
  - Panorama i mierniki: wzory dokładne, test do 1e-6.

### D10. Mierniki z Bridge

- Mikser liczy miernik tak jak `AnalyserNode` i `measureTimeDomain`: sygnał za mute, zmiksowany do mono `(L+R)/2`. RMS z ostatnich 2048 próbek. Szczyt to maksimum od poprzedniego wysłania, żeby krótki szczyt między wysłaniami nie zginął. Wynik w dB z podłogą −60.
- Dochodzą redukcja każdego kompresora (dB) i master oraz szyna nakładek.
- Zdarzenie `audio.levels` (D15) idzie 15 razy na sekundę, gdy wczytany jest dokument i jest co najmniej jedno gniazdo po `hello`.
- **Wysyłka stratna.** Kolejka gniazda ma 64 ramki, a pełna kolejka zamyka gniazdo (`publisher.rs:14`). Przy 15 Hz karta z zajętym wątkiem zapełniłaby ją w 4 s. `Publisher::publish_lossy` wstawia ramkę tylko wtedy, gdy kolejka gniazda nie jest w połowie pełna (`Sender::capacity() > max_capacity() / 2`, jak w kontrakcie), więc ramki stratne zajmują najwyżej 32 z 64 miejsc. W przeciwnym razie pomija ją bez oznaczania gniazda jako opóźnione. Ważne zdarzenia (`rtmp.state`, `source.error`) zawsze mają miejsce.
- Balistyka (zbocza RMS, trzymanie szczytu) zostaje w Studio, przeniesiona do `application/` jako czysta funkcja wspólna dla obu trybów.

### D11. Odsłuch przez Bridge

- Wyjście to `settings.audio.monitorDeviceId`, a bez pola domyślne wyjście systemu, śledzone przez listę urządzeń. `bridge-project` dostaje pole w kroku A, bez zmiany `formatVersion`.
- WASAPI do odtwarzania, tryb współdzielony sterowany zdarzeniami, MMCSS, pierścień z kompensacją dryfu (D3). Docelowe opóźnienie odsłuchu to około 45-60 ms: blok miksera 10 ms, zapas 20 ms i bufor urządzenia około 20 ms (H5).
- Odsłuch **nie** jest opóźniany dla synchronizacji z obrazem (D13). Operator słyszy na żywo. Wyjątkiem są dźwięki nakładek (K5).
- Utrata wyjścia: ponowna próba co 2 s, log i brak `source.error`, bo odsłuch nie jest źródłem. Program i RTMP grają dalej. Zmiana urządzenia w dokumencie przełącza odsłuch w trakcie.
- Przy `audio_monitor` przeglądarka milczy tylko tam, gdzie odsłuch gra Bridge (pytanie 12, rozstrzygnięte w kroku H: bramka per kanał, H1). Utrata wyjścia daje `monitor.state` (kontrakt 1.7, H6).

### D12. PCM do `ffmpeg`: drugie wejście przez gniazdo TCP na loopbacku

Kandydaci:

| Droga | Za | Przeciw |
| --- | --- | --- |
| Drugi deskryptor (`pipe:3`) | proste na Linuksie | na Windows `std::process` nie przekazuje dodatkowych uchwytów, a `ffmpeg` nie wie, który to |
| Nazwany potok (`\\.\pipe\…`) | bez portu, `tokio::net::windows::named_pipe` | inny kod na Linuksie (FIFO), trudniej podmienić w atrapie |
| Jeden strumień na stdin (NUT) | jeden potok, jawne znaczniki | własny muxer kontenera (CRC, varinty) przed terminem |
| **TCP na `127.0.0.1`** | jeden kod dla Windows i Linuksa, atrapa `ffmpeg` łatwo się łączy, `tokio::net` | jeden port więcej na loopbacku |

**Wybór: TCP.**

- Bridge słucha na `127.0.0.1:0`, a `ffmpeg` łączy się jako klient: `-thread_queue_size 1024 -probesize 32 -f f32le -ar 48000 -ac 2 -i tcp://127.0.0.1:{port}`. To zastępuje `-re -f lavfi -i anullsrc` w `args.rs:108-113`. Wejście obrazu też dostaje `-thread_queue_size 1024`. **Zmiana (25.12.2026):** tę opcję dostaje tylko `ffmpeg` 6. Od wersji 7 nic nie robi przy wejściu, a wersja 9.1 z nią nie startuje (`input_queue.rs`).
- Bridge przyjmuje dokładnie jedno połączenie, w ciągu 5 s od startu procesu (dłużej to `spawn_failed`), i zamyka gniazdo nasłuchujące. `TCP_NODELAY`.
- Nasłuch na loopbacku nie wywołuje zapory Windows, tak jak port 9473.
- Nazwany potok zostaje zapasem, gdy pomiar w kroku E pokaże problem.

**Pisarz.** `FrameWriter` (`process.rs:296`) dostaje subskrypcję `PcmBus` i gniazdo.

- Na tik `n` liczba próbek to `s(n+1) − s(n)`, gdzie `s(n) = ⌊n·48000·den/num⌋` z ułamka `Rate`. Przy 29,97 obraz i dźwięk nie rozjeżdżają się ani o próbkę.
- **Najpierw dźwięk, potem obraz.** Paczka dźwięku jest mała (12,8 KB na tik przy 30 kl./s), a `ffmpeg` ma od wersji 7 osobny wątek na każde wejście, więc dźwięk nigdy nie czeka za obrazem.
- **Znaczniki.** `ffmpeg` liczy czas obrazu z numeru klatki, a dźwięku z liczby próbek. Oba wejścia zaczynają od 0, a pisarz trzyma je w kroku, więc są zgodne z założenia.
- **Pominięty tik** (`ffmpeg` nie nadąża) pomija też jego dźwięk. Synchronizacja zostaje, a przerwa słyszalna jest tylko tam, gdzie i tak widać zacięcie.
- **Przed `live`** zegar przesuwa się dla obu naraz (`process.rs:343-348`).
- **Brak próbek w `PcmBus`** (mikser się spóźnił albo nie działa): pisarz dopełnia ciszą i liczy `audioFilledMs`. RTMP nigdy nie stoi z powodu dźwięku.
- **Za dużo próbek** (powyżej docelowego zapasu 40 ms plus 2 bloki, K3): nadmiar jest wyrzucany i liczony.
- **Zatrzymanie:** zamknięcie gniazda razem ze stdin.
- `--test-pattern` zostaje przy `sine`.

### D13. Synchronizacja obrazu z dźwiękiem

- Obraz w strumieniu jest starszy od chwili tiku o dwa tiki odczytu (`RING = 3`) i o czas przechwycenia źródła. Dźwięk mikrofonu jest starszy o około 20–40 ms (okres WASAPI i zapas).
- **Dźwięk prowadzi, obraz idzie za nim (od kroku K, K1).** Pisarz wie, kiedy przechwycono próbkę, którą właśnie wysyła, i dobiera do niej klatkę narysowaną w tym samym czasie. `PcmBus` trzyma stały zapas 40 ms. Pierwotny plan był odwrotny: stały zapas `D = 2·okres klatki − opóźnienie toru audio` i zawsze najnowsza klatka.
- **`syncOffsetMs` kanału** jest stosowany: dodatnia wartość to linia opóźniająca kanału (przydzielona na 1 s). Ujemna oznacza „dźwięk wcześniej”. Bridge przyjmuje wtedy 0 i loguje raz (pytanie 6), a Studio o tym mówi. Opóźnienie dotyczy tylko programu, nie odsłuchu.
- Wynik sprawdza pomiar w kroku K: klaśnięcie przed kamerą i mikrofonem, nagranie z RTMP, przesunięcie klatka po klatce. Cel to |Δ| < 1 klatki.

### D14. Odporność

| Awaria | Skutek |
| --- | --- |
| Mikrofon znika | Kanał cichy, `source.error` `device_lost`, ponowna próba co 2 s, po powrocie `source.recovered`. Obraz i RTMP bez zmian |
| Mikser się spóźnia albo pada | Pisarz dopełnia ciszą (D12). Panika wątku miksera jest łapana: wątek startuje od nowa z planu z dokumentu, log `error` |
| Pierścień źródła pusty (urządzenie przestało dawać dane) | Cisza w źródle, bez błędu przez 2 s. Dłużej: `device_lost` dla wejścia, cisza dla loopbacku (D6) |
| Odsłuch znika | Ponowna próba co 2 s, program bez zmian |
| `ffmpeg` pada | Jak dziś: RTMP `error`. Mikser działa dalej dla mierników i odsłuchu |
| Reset GPU (D12 etapu 8) | Pisarz powtarza ostatnią klatkę i pisze dźwięk dalej, więc dźwięk nie ma przerwy |

`source.error` dla źródeł audio idzie tym samym kanałem co błędy renderera (`forward_source_events`, `moonbase-bridge/src/main.rs:82-95`), raz na źródło i przyczynę.

### D15. Kontrakt 1.6

Zmiany wyłącznie dodające:

- `capabilities.features`:
  - `audio_mix`: program ma miks z Bridge, a `audio.levels` działa;
  - `audio_monitor`: odsłuch gra Bridge;
  - `system_audio`: źródło `system` działa;
  - `overlay_sounds`: komendy głosów działają.
- Zdarzenie `audio.levels { channels: { channelId, peakDb, rmsDb }[], master: { peakDb, rmsDb }, overlay: { peakDb, rmsDb }, reductions: { effectId, db }[] }`. Do 15 razy na sekundę, stratne (D10), poza snapshotem.
- Komendy:
  - `overlay.voice.start { instanceId, assetId, volumeDb, muted, loop, playbackRate, startTimeSec, endTimeSec? }`;
  - `overlay.voice.stop { instanceId }`;
  - `overlay.voice.gain { instanceId, volumeDb, muted }`.

  Wszystkie są ważne w każdym stanie z wczytanym dokumentem. Nieznany `assetId` daje `invalid_payload`. Brak pliku daje `ack` i zaraz `overlay.voice.ended` z `reason: failed` i `code: asset_missing`.
- Zdarzenie `overlay.voice.ended { instanceId, reason: 'ended' | 'stopped' | 'failed', code? }`.
- `runtime.stats.audio: { filledMs, droppedMs, programDelayMs, sources: { sourceId, driftPpm, bufferMs }[] } | null`. Wartości:
  - `filledMs` i `droppedMs` liczą się od `stream.start`;
  - `null` bez miksera, jak `previews`.
- `source.error` dla źródeł audio z istniejącymi kodami: `device_lost`, `device_busy`, `permission_denied`, `unsupported`, `asset_missing`, `decode_failed`. Nowych kodów nie ma.
- Document: `bridge-project` czyta `settings.audio.monitorDeviceId` i `audioMixer.overlay` (fader, mute, solo, monitoring, efekty, dźwięki). `formatVersion` się nie zmienia.
- `contract.md`: nowe sekcje, a `Device` audio bez zmian.

### D16. Studio w trybie połączonym

Przy `audio_mix` i gotowej sesji, **jak zrobił to krok G**:

- Zmienia się tylko **źródło odczytów** i **napisy**. Przechwytywanie w przeglądarce, graf Web Audio, odsłuch, `setSinkId`, nagrywanie lokalne i lustro mikrofonu z kroku F zostają bez zmian (patrz „Zmiany względem planu” kroku G, G1). Wszystko to ma jeszcze innych użytkowników niż odsłuch: nagranie lokalne klonuje ścieżkę `programDestination`, widmo `audioVisual` czyta `masterAnalyser`, a dźwięki nakładek, dźwięk systemu i pliki grają tylko w grafie przeglądarki, dopóki Bridge nie dostanie kroków I i J.
- `levels` (`useStudioAudioEngine.ts`) karmi `audio.levels` z Bridge przez czystą funkcję w `application/audio-meters.ts` z balistyką, gdy Bridge ma `audio_mix`, sesja jest `ready`, `running` albo `stopping`, a wczytany projekt to projekt tej karty. W przeciwnym razie, i po 500 ms bez odczytu (wtedy z notą), pokazuje odczyty przeglądarki.
- Szyna nakładek i redukcje jej kompresorów zostają z przeglądarki do czasu `overlay_sounds`, z widoczną notą.
- Stan mikrofonu w polach wyboru bierze z `source.error` i `source.recovered`. Przeglądarka nadal otwiera mikrofon (pole `capturing`), żeby słuchawki i nagranie lokalne miały dźwięk.
- Rząd mierników pokazuje kanały sceny **Program**, nie edytora.
- **Pytanie 12 rozstrzygnięte w kroku H:** przy `audio_monitor` przeglądarka dalej otwiera mikrofon, miksuje, nagrywa i liczy widmo, a wyciszona jest tylko wysyłka odsłuchowa kanałów, które gra Bridge (H1).
- Dźwięki nakładek idą przez adapter `OverlayAudioPort` do Bridge (D7) dopiero w kroku J. `loadBuffer` nie dekoduje w przeglądarce, tylko sprawdza, że asset ma `sha256`.
- „Dźwięk systemowy” (`OverlaySoundList.vue:200-224`) przy `system_audio` dodaje źródło `system` bez `getDisplayMedia` dopiero w kroku I.
- **Zostaje w Studio:**
  - cały silnik WebAudio dla trybu Standalone i nagrywania lokalnego;
  - logika wyzwalaczy nakładek;
  - rysowanie krzywej EQ;
  - balistyka;
  - dopasowanie urządzeń po nazwie.
- Opcje: wiersz „Opóźnienie dźwięku programu” (`programAudioDelayMs`, `studio-option-catalog.ts:266-272`) zostaje wyłączony (pytanie 7). `sampleRate` i `channels` zostają bez zmian.
- Poprawka limitera w Studio (D9) idzie od razu, także dla trybu Standalone.

### D17. Linux później

Tylko zapis w `linux-plan.md`, bez kodu w tym etapie:

- **Wejścia i lista:** PipeWire przez crate `pipewire` (już w planie ekranu). Węzły `Audio/Source`, `deviceId` z `node.name` (stały między restartami). Lista z rejestru.
- **Dźwięk systemu:** monitor domyślnego ujścia (`stream.capture.sink = true`). Żeby wykluczyć własny odsłuch, odsłuch Bridge idzie osobnym strumieniem, a przechwytywanie pomija jego węzeł. Do sprawdzenia, czy da się to bez własnego ujścia.
- **Odsłuch:** strumień PipeWire z `target.object`.
- **Reszta bez zmian:** TCP do `ffmpeg`, kompensator dryfu, `bridge-audio`.

## Kroki

Kolejność idzie „od końca do końca”, jak w etapach 6 i 7. Najpierw ton testowy w VLC z obrazem, potem mikrofon, potem reszta.

### A. Kontrakt 1.6 i dokumenty (0,5 dnia)

- [x] `contract.md` i typy według D15, `CONTRACT_VERSION` 1.6 (`bridge-contract/src/version.rs:39`), cechy w `hello.rs:35-47`, `RuntimeStats.audio` (`event.rs:102`), `just schema`. Przykłady: `audio-levels.json`, `overlay-voice-start.json`, `overlay-voice-ended.json`, `runtime-stats-audio.json`. Studio: `pnpm bridge:types`.
- [x] `bridge-project`: `settings.audio.monitorDeviceId`, `audioMixer.overlay` (szyna i `sounds`). Testy na `audio-mixer.json` i fixturze z nakładkami.
- [x] `architecture.md`: `bridge-audio` w tabeli crate'ów i przepływ dźwięku. ADR-002 (WASAPI przez `windows`, `rubato`, `rtrb`), ADR-003 (PCM przez TCP), ADR-011 (koniec `anullsrc`).
- [x] `linux-plan.md`: punkty z D17.

### B. `bridge-audio`: plan miksu z dokumentu (0,75 dnia)

- [x] Crate `bridge-audio`. `MixPlan` jako czysta funkcja z `ProgramView`: kanały, źródła, gainy w liniowej skali, trasowanie (`routeChannel`, `routeOverlayBus`, solo, `global`, `audioVisual` w scenie programu), master, szyna nakładek, odsłuch (D8).
- [x] Testy: tabela trasowania przepisana z `audio-routing.spec.ts`, scena programu zamiast edytora, kanał `global`, ukryty `audioVisual`, mute przed wysyłkami, nieznany efekt pominięty, źródło spoza kanału ignorowane.

### C. DSP na buforach i złote liczby (2 dni, równolegle z D)

- [x] Panorama (mono i stereo) i gainy z rampą: zrobione w kroku D. Miernik `(L+R)/2` z oknem 2048 (D10) przechodzi do kroku G, bo kod ma tam swoje miejsce (`graph.rs`: „Step G: meter tap here”).
- [x] Biquad: `peaking`, `lowshelf`, `highshelf`, `notch`, `highpass` z Q w dB, wygładzanie parametrów 15 ms (`effects/biquad.rs`, `effects/smooth.rs`). Odpowiedź częstotliwościowa 16 ustawień zgadza się z `getFrequencyResponse` Chrome do 2e-5 dB.
- [x] Bramka i limiter jako port workleta i `dynamics-envelope.ts` (`effects/gate.rs`, `effects/limiter.rs`). Limiter z gainem `g`. Zgodne ze `stepGate` i `stepLimiter` do 5e-10, a z workletami w Chrome do 1e-6 dB.
- [x] Kompresor: port jądra Chromium, bez zapasu (`effects/compressor.rs`, nagłówek BSD-3). Redukcja w dB w atomiku, `MixStats::reductions()`. Zgodny z `DynamicsCompressorNode` w Chrome do 3e-5 dB na oknie 10 ms i do 4e-6 dB w redukcji.
- [x] Łańcuch: kolejność, pominięcie wyłączonych (w `MixPlan`), przenikanie 20 ms przy zmianie, wymiana grafu bez alokacji na wątku miksera (`rtrb` w obie strony, stan kopiowany w `carry_from`).
- [x] Studio: `vca.gain.value = 0` już było (`73009e1`). Poprawka `outputChannelCount: [1]` z testem. `audio-dynamics.json` w `pnpm bridge:fixtures`. `pnpm bridge:audio-goldens` uruchamia `scripts/audio-goldens.html` w Chrome bez głowy i zapisuje `biquad.json`, `compressor.json` i `worklets.json` w `crates/bridge-audio/tests/goldens/`.
- [x] Testy z tolerancjami z D9 (ostrzejszymi, C9) i `assert_no_alloc` wokół `carry_from` i `process` podczas przenikania. Ten sam sprawdza `the_mix_does_not_allocate` na fixturze z efektami.

**Jak powstały złote liczby.** `pnpm bridge:audio-goldens` w Studio podaje stronę z lokalnego serwera i otwiera ją w Chrome bez głowy na Windows (`chrome.exe --headless=new` z własnym profilem w `%TEMP%`, uruchamiany z WSL). Strona renderuje w `OfflineAudioContext` 48 kHz i odsyła wyniki do skryptu. Chrome `159.0.8154.59`, `HeadlessChrome/159.0.0.0`. Skrypt zamyka tylko procesy, w których wierszu poleceń jest nazwa jego tymczasowego profilu, i usuwa profil. Bez Chrome działa `--serve`: skrypt podaje adres do otwarcia w dowolnym Chromium.

Największe odchylenia Bridge od złotych liczb:

| Efekt | Odchylenie | Tolerancja testu |
| --- | --- | --- |
| biquad, 16 ustawień po 48 punktów | 1,9e-5 dB | 0,05 dB |
| bramka (`stepGate`, gainy) | 5e-10 | 1e-6 |
| limiter (`stepLimiter`, gainy) | 5e-10 | 1e-6 |
| bramka (worklet w Chrome, RMS okien 10 ms) | 6e-7 dB | 0,05 dB |
| limiter (worklet w Chrome, RMS okien 10 ms) | 8e-8 dB | 0,05 dB |
| kompresor (Chrome, RMS okien 10 ms, 8 przebiegów) | 2,7e-5 dB | 0,1 dB |
| kompresor (Chrome, `reduction`) | 3,2e-6 dB | 0,1 dB |

#### Zmiany względem planu

- **C1. Limiter w Studio tracił 6 dB na stereo.** Detektor bez `outputChannelCount` brał liczbę kanałów wejścia i pisał tylko pierwszy kanał, a Chrome miksuje wejście parametru do mono jako `0,5·(L+R)`. Magistrala mastera jest zawsze stereo, więc limiter mastera zawsze tracił 6 dB. `73009e1` tego nie naprawiło. Poprawka: `{ outputChannelCount: [1] }` w `build-effect.ts` z testem (`534a67b`). Złota liczba limitera w `worklets.json` powstała już z tą poprawką.
- **C2. Kompresor Chrome zawsze oddaje stereo** (`DynamicsCompressor::Process` ma `CHECK_EQ(number_of_channels, 2u)`, a węzeł ma dwa wyjścia). „Mono, gdy wszystkie źródła są mono” nie dotyczy kanału z kompresorem: dochodzi do panoramy jako stereo, więc środek daje 0 dB zamiast −3 dB. Bridge kopiuje to, a `EffectChain::process` zwraca nową szerokość. Przy zmianie szerokości (dodany kompresor, urządzenie z mono na stereo) panorama przechodzi przez jeden blok z prawa mono do prawa stereo, żeby nie kliknąć.
- **C3. Miernik poziomu przeszedł do kroku G** (patrz wyżej). Rampy panoramy i gainów były już w kroku D.
- **C4. `vca.gain.value = 0` było już zrobione** (`73009e1`). Zostało drugie poprawienie limitera (C1).
- **C5. `audio-dynamics.json` leży w `crates/bridge-audio/tests/goldens/`**, nie w `bridge-project/tests/fixtures/studio`. Ten katalog ma dokumenty projektu, a specyfikacja fixtur kasuje w nim każdy `.json`.
- **C6. Istniejące testy musiały zmienić fixturę.** `testing::fixture()` ma teraz puste listy efektów (kanały, master, nakładki), a `fixture_with_effects()` zwraca plik taki, jaki zapisało Studio. Testy trasowania, gainów i czasu słyszą czysty miks, a filtry nie psują sprawdzeń dokładnej ciszy.
- **C7. Szew efektów miał zły kształt.** `pub trait Effect` z `Box<dyn Effect>` nie niesie typowanego stanu ani zmiany szerokości. Nic poza crate'em z niego nie korzystało, więc zastąpiło go prywatne `enum Unit`, a `pub use effects::Effect` zniknęło.
- **C8. Limiter przepuszcza pojedyncze szczyty.** Zwolnienie zaczyna się od razu, przed nadejściem opóźnionego szczytu: impuls 2,0 przy ustawieniach domyślnych wychodzi z 0,9584, powyżej sufitu 0,8913. Studio robi to samo, więc Bridge też, a testy nie sprawdzają `wyjście ≤ sufit`.
- **C9. Tolerancje złotych liczb kompresora są ostrzejsze niż w D9.** Plan z góry dawał ±0,5 dB i ±1,5 dB, bo nie było pewności, że port będzie 1:1. Jest 1:1 tej samej wersji Chromium (`dynamics_compressor.cc` jest identyczny w tagu `159.0.8154.59`), a odchylenie to 3e-5 dB, więc test ma 0,1 dB. Chwilowe pęknięcie tego testu znaczyłoby błąd w porcie, nie powód do poszerzenia tolerancji.
- **C10. Opóźnienie łańcucha.** Kompresor dodaje 6 ms, a limiter do 20 ms (lookahead), więc dźwięk jest później niż obraz. Krok K wyrównuje kanały i obraz do najdłuższego łańcucha (K4), a pomiar z efektami jest w `sync-effects`.
- **C11. Zmiana kształtu filtra EQ to zmiana łańcucha.** Studio przełącza `type` na żywym węźle, co może kliknąć. W Bridge inny kształt filtra to inny rodzaj efektu, więc łańcuch przenika 20 ms, a zmiana częstotliwości, wzmocnienia i Q nie.
- **C12. Licencja BSD-3, punkt 2.** Nagłówek `effects/compressor.rs` zawiera pełną notę, co wystarcza dla źródeł. Dla binarnych wydań nota musi trafić też do materiałów, które z nimi idą, a w repozytorium nie ma jeszcze pliku z notami. To zadanie pakowania, do zrobienia przed pierwszym wydaniem.
- **C13. Test „dodanie kompresora nie robi skoku panoramy” sprawdza pierwsze 280 próbek, nie cały blok.** Nowy kompresor ma pustą linię opóźniającą 6 ms, więc przez 288 próbek jego wyjście to cisza, a potem nagle sygnał. W przenikaniu 20 ms ten skok ma wagę około 0,3 i wynosi mniej więcej 0,15 przy sygnale 0,5. Chrome i Studio robią to samo, a Bridge kopiuje kompresor 1:1, więc zostaje. Skok panoramy, którego dotyczył test, jest sprawdzony na próbkach przed nim.
- **C14. Drobne różnice w kodzie.** `ReductionCell` i `upmix` leżą w `effects/compressor.rs`, nie w `effects/mod.rs`. Wielomian zwolnienia liczy się z `y1…y4` jak w Chromium, a nie jako suma współczynników razy `release_frames`: te same liczby. Przy kompresorze stan kopiuje `Run::copy_from`, bo `clone_from` z derive alokuje pierścień. Pierścień limitera zapisuje mono po obu stronach, więc przejście mono→stereo nie wymaga kopii. `db(0)` to −1000, jak w Chromium.

### D. Silnik miksu (1,5 dnia)

- [x] Wątek miksera: blok 10 ms, liczenie należnych bloków z `MediaClock`, MMCSS na Windows (D3). MMCSS to na razie punkt zaczepienia `pro_audio_thread()`, który nic nie robi. Krok F go wypełnia.
- [x] `AudioKey`, `AudioLive`, menedżer sesji audio w `bridge-platform` (D1, D5). Atrapa sesji: sinus, cisza, przerwa, dryf.
- [x] Kompensator dryfu: pierścień, regulator PI, `rubato` asynchroniczny. `just deny` po dodaniu przechodzi bez wyjątków.
- [x] `PcmBus` z subskrypcją. Nie budzi miksera: mikser działa zawsze (sesje są otwarte, a mierniki i odsłuch potrzebują miksu), a pisarz kroku E czyta magistralę na własnym ticku. Zapas docelowy to od kroku K stała `PROGRAM_RESERVE_FRAMES` (40 ms).
- [x] Testy na wirtualnym zegarze, szybciej niż w czasie rzeczywistym:
  - godzina z dryfem +200 i −200 ppm: zapas w granicach ±5 ms, zero przerw;
  - źródło 44,1 kHz;
  - źródło znika i wraca;
  - dwa źródła z jednej sesji;
  - zmiana dokumentu w trakcie bez przerwy w `PcmBus`.

Od kroku D dokument z źródłami `audio` daje jeden `source.error` `unsupported` na źródło, bo `system_audio_sessions()` nie otwiera niczego aż do kroku F. Studio pokazuje błędy źródeł tylko dla ekranów i `asset_missing`, więc nic się nie zmienia na ekranie. Bez źródeł audio Bridge działa jak przedtem. Mikser nie wpina się jeszcze w `ffmpeg`.

### E. PCM do `ffmpeg` (1 dzień, po D)

- [x] `args.rs`: wejście `tcp://` z `-thread_queue_size` i `-probesize 32` zamiast `anullsrc` (D12). Snapshot argumentów. Wejście PCM ma zawsze 48 kHz i 2 kanały, a wyjście zostaje przy `-ar` i `-ac` zadania.
- [x] `process.rs`: gniazdo nasłuchujące, jedno połączenie, zadanie `pump` przy gnieździe, pisarz z dźwiękiem przed obrazem, `s(n)` z `Rate` liczone po klatkach zapisanych, cisza przy braku próbek, wyrzucanie nadmiaru, pomijanie obu przy pominiętym tiku, zamknięcie gniazda przy stopie. `Telemetry.audio` z klatkami dopełnionymi, wyrzuconymi i czekającymi w magistrali.
- [x] `FfmpegConfig::with_audio(PcmBus)` obok `with_program`, wpięcie w `main.rs`. `runtime.stats.audio` z pisarza i z miksera.
- [x] Atrapa `fake-ffmpeg`: łączy się z `tcp://` po pierwszej klatce, jak `ffmpeg`, czyta próbki i raportuje ich liczbę, szczyt i EOF. Scenariusze `slowaudio` (czyta dźwięk w połowie tempa), `noaudio` (nie łączy się) i `slowreport`.
- [x] Testy:
  - suma próbek po 10 000 klatkach 29,97 to dokładnie `⌊n·48000·den/num⌋` (test czysty, bo 10 000 tików trwa 5,5 min);
  - 3 s z atrapą przy 30 i 29,97 kl./s: liczba próbek to `s(v)` albo `s(v+1)`;
  - mikser zatrzymany: strumień trwa, `filledMs` rośnie;
  - pominięte tiki pomijają oba strumienie;
  - ffmpeg nie otwiera wejścia dźwięku: `spawn_failed`;
  - wznowienie po błędzie zwalnia magistralę i otwiera nowe połączenie.
- [x] Test e2e w WSL (`publishes_program_audio_with_the_picture`, prawdziwy `ffmpeg`, lavapipe): dwa błyski w obrazie i dwa tony w tych samych chwilach `MediaClock`. `ffprobe` widzi AAC, 48 kHz, 2 kanały. Dźwięk jest 22 ms i 12 ms za obrazem. Granice testu to 100 ms i 50 ms. Od kroku K: średnia do 8 ms, każdy błysk poniżej jednej klatki, 30 i 60 kl./s.
- [x] **Mini kamień milowy:** ton testowy (`--audio-test-tone`, tylko diagnostyka) z obrazem programu w VLC na Windows. `speed` 1,0. Pięć razy „Na program” bez przerwy w dźwięku.
  - Wynik z 15 grudnia 2026 (RX 9070 XT, strumień nagrany z MediaMTX i sprawdzony w `ffmpeg`, nie na słuch w VLC): AAC 48 kHz stereo, RMS −15,05 dB (oczekiwane −15), pięć razy „Na program” bez ciszy.
  - Pomiar wykrył błąd: spóźniony tik wyrzucał czekający dźwięk jako nadmiar, więc zapas spadał z 37 do około 10 ms i obciążenie dawało przerwy. Próg liczy teraz spóźnienie (`read_late`), a pominięty tik wyrzuca tylko swój dźwięk (`skip`).
  - Po poprawce: zapas 36–53 ms, `filledMs` i `droppedMs` 0, bez przerw w 170 s nagrania przy minucie pełnego obciążenia procesora.

#### Zmiany względem planu

- **E1. Dźwięk nie może pójść do gniazda przed pierwszą klatką.** `ffmpeg` otwiera wejścia po kolei i łączy się z TCP dopiero po przeczytaniu pierwszej klatki. Pisarz kolejkuje więc dźwięk każdego tiku, przed klatką, w ograniczonym kanale (32 tiki). Zadanie `pump` przyjmuje połączenie i opróżnia kolejkę. Kolejność z D12 („najpierw dźwięk”) zachodzi w kolejce.
- **E2. `s(n)` liczy się po klatkach zapisanych, nie po numerze tiku.** Czas obrazu w `ffmpeg` to liczba klatek. Pominięty tik przesunąłby wzór 1601/1602 i suma rozjechałaby się z `⌊klatki·48000·den/num⌋`. Dźwięk pominiętych tików jest czytany z magistrali i wyrzucany bez liczenia.
- **E3. `filledMs` i `droppedMs` liczą się od `live`, osobno dla każdego procesu `ffmpeg`.** Telemetria zeruje się przy każdym uruchomieniu, tak jak `encoderSkippedFrames`. Przed `live` pisarz przesuwa zegar zamiast pomijać tiki, więc magistrala przepełnia się z założenia i tych strat się nie liczy. Zdanie w `contract.md`.
- **E4. `Telemetry` ma klatki, nie milisekundy.** `stats.rs` przelicza je przez `SAMPLE_RATE`.
- **E5. Test 10 000 tików w czasie rzeczywistym odpada** (5,5 min przy 30 kl./s). Suma jest w czystym teście z kroku D. Krok E dodaje czysty test pominięć i dwa przebiegi po 3 s z atrapą.
- **E6. „Próbek na klatkę” nie da się zaobserwować deterministycznie.** Atrapa raportuje sumy, a test sprawdza `audio_frames ∈ {s(v), s(v+1)}`. Plus jeden to przerwanie między dźwiękiem a klatką ostatniego tiku.
- **E7. Test e2e „przesunięcie < 1 klatki” jest nierealny w WSL.** Renderer podejmuje zmianę sceny w następnym ticku (0–33 ms), odczyt ma 3 bufory (2 tiki), pisarz ma fazę (0–33 ms), blok ma 10 ms, kompensator dokłada 10 ms po przerwie, a AAC dodaje 1024 próbki (21 ms). Test ma granice 100 ms i 50 ms i drukuje oba przesunięcia jako punkt wyjścia dla kroku K. Krok K usunął te przyczyny i test ma już granicę jednej klatki.
- **E8. `--audio-test-tone` wymagał dodatku do API kroku D:** `MixerConfig.test_tone`. Ton idzie do programu po masterze, w ostatnim slocie, niezależnie od dokumentu, routingu i wyciszeń. Inaczej „Na program” przy kanale nie-`global` ucinałoby ton i nie badało toru. `Control::new` zostaje przy siedmiu argumentach, a ton wchodzi przez `with_test_tone`.
- **E9. Błąd wejścia PCM wyglądałby jak `connection_refused`** (na Windows komunikat to „Error number -138”). Reguła `error opening input file tcp://` daje `spawn_failed`.
- **E10. `supervise` przerywał pisarza bez czekania na niego** przy wyjściu procesu i przy limicie czasu. Następny przebieg mógł zastać `PcmBus` jeszcze zajętą. Teraz każda gałąź czeka na pisarza.
- **E11. `-probesize 32` na wejściu PCM.** Z domyślną sondą `ffmpeg` czyta około sekundy dźwięku, zanim przeczyta drugą klatkę. Pisarz wysyła dźwięk dopiero z klatkami, więc oba czekały na siebie i strumień nie startował (wykryte w teście e2e, atrapa tego nie pokazała). Format jest podany w wierszu poleceń, więc sonda nie jest potrzebna. Poprawka to osobny commit.
- **E12. Bufor wysyłania gniazda to 64 KB.** Domyślne bufory pętli zwrotnej to megabajty (około 18 s dźwięku), więc `ffmpeg`, który czyta za wolno, nie powodowałby pominięć tików przez długi czas. Dźwięk to 384 KB/s, więc 64 KB to 170 ms.
- **E13. `slowaudio` czyta w połowie tempa, nie wcale.** Pisarz, który zablokował się na kolejce dźwięku, nie dochodzi do liczenia pominięć. `ffmpeg`, który nie czyta dźwięku, zatrzymałby też obraz, a to jest to samo zatrzymanie co przy stdin. Test sprawdza więc wolny odczyt.
- **E14. `supervise` dostaje zadania w jednej strukturze (`Tasks`)**, bo osiem argumentów przekraczało limit clippy.
- **E15. Gałąź `NotConnected` kończy się `spawn_failed` po 5 s** od startu zadania `pump`, a nie od startu procesu. Różnica to ułamek sekundy.

### F. Mikrofony na Windows (1,5 dnia, po D)

- [x] WASAPI za `AudioLive`: otwarcie po identyfikatorze punktu końcowego, zdarzenia, QPC, flagi, mono i stereo (D4). Sprawdzone na dwóch mikrofonach (48 kHz, stereo, `F32`) 15 grudnia 2026.
- [x] Mapowanie HRESULT jako czysta funkcja: `device_lost`, `device_busy`, `permission_denied`. Ponowna próba co 2 s, `source.error` i `source.recovered` przez `forward_source_events`.
- [ ] `just audio-win [numer] [sekundy]`: lista wejść, nagranie do `audio.wav`, zmierzony dryf w ppm, odstęp znaczników QPC. Lista działa (3 wejścia na tej maszynie). Nagrania i dryfu nie zmierzono, bo nie wolno nagrywać pokoju bez operatora.
- [x] Testy na Windows (`just test-win`): mapowanie błędów, konwersja formatów. Bez urządzeń w CI.
- [ ] **Mini kamień milowy:** mikrofon na kanale słychać w VLC. Fader, pan, mute i solo działają. Wyjęcie mikrofonu w `live`: obraz i RTMP trwają, `device_lost`, powrót sam.
  - Sprawdzone 15 grudnia 2026: operator słyszy mikrofon w strumieniu, a zmiana mikrofonu w trakcie `live` działa bez zerwania RTMP (log Bridge).
  - Sprawdzone z operatorem 15 grudnia 2026, razem z krokami C i G („wszystko działa”): fader, pan, mute i efekty na strumieniu, mierniki z głosem, słuchawki, solo i nagranie lokalne w przeglądarce.
  - Zostało: wyjęcie mikrofonu w `live` i jego powrót. Log Bridge z tego strumienia (niecałe 2 minuty) nie ma `device_lost`, więc utrata urządzenia nie jest potwierdzona. Jedno z wejść to wirtualne SteelSeries Sonar, które może nie znikać razem z mikrofonem USB. Solo w Bridge czeka na krok H.

#### Zmiany względem planu

- **F1. `E_NOTFOUND` nie istnieje w `windows` 0.62.** Jest tylko `ERROR_NOT_FOUND`. Kod używa stałej `0x8007_0490`.
- **F2. Identyfikatory `KSDATAFORMAT_SUBTYPE_*` wymagają cech, które nie są włączone** (`Win32_Media_KernelStreaming`, `Win32_Media_Multimedia`). Są zapisane lokalnie jako `u128`. `Cargo.toml` bez zmian.
- **F3. `Initialize` w trybie współdzielonym ze zdarzeniami bierze okresowość 0.** To `Initialize(SHARED, EVENTCALLBACK, 200_000, 0, mix, None)`.
- **F4. `E_ACCESSDENIED` może przyjść z `Activate`, `Initialize` albo `Start`.** Mapowanie idzie więc po HRESULT, nie po wywołaniu.
- **F5. `just lint` nie sprawdza kodu `cfg(windows)`.** Do kontroli dochodzi `cargo xwin clippy --target x86_64-pc-windows-msvc -p bridge-platform -p bridge-audio -p moonbase-bridge --all-targets -- -D warnings`.
- **F6. Część punktów mini kamienia milowego nie zadziała jeszcze.** Solo zmienia tylko odsłuch, czyli krok H, więc VLC brzmi bez zmian. Efekty są pomijane do kroku C. Studio pokazuje `source.error` tylko dla ekranów do kroku G, więc `device_lost` sprawdza się w logu Bridge (`just logs-win`).
- **F7. `AudioThreadPriority` jest `!Send`.** MMCSS trzeba oddać na wątku, który go wziął.
- **F8. `just audio-win` bez argumentów tylko wypisuje listę.** Nagranie wymaga numeru wejścia, żeby nic nie nagrywało się przez przypadek. Plik `audio.wav` jest w `.gitignore`.
- **F9. Zegar WASAPI i WGC dzielą jedną funkcję.** `capture_time` z `capture.rs` przeszła do `windows/mod.rs` jako `qpc_100ns_to_media_ns`.

### G. Mierniki i Studio w trybie połączonym (1 dzień, po D)

- [x] Bridge: `audio.levels` 15 Hz, `Publisher::publish_lossy` (D10). Test: gniazdo, które nie czyta, nie zostaje zamknięte z powodu mierników, a `rtmp.state` dochodzi (`meters_never_close_a_slow_client`). Mierniki: `meter.rs`, odczyt przez `MixStats::take_levels`, zadanie `levels.rs`.
- [x] Studio: `levels` z Bridge przy `audio_mix`, balistyka przeniesiona z `audio-engine.ts` do `application/audio-meters.ts` jako czysta funkcja zależna od czasu. Testy w `application/`. **Bez zmian w przeglądarce:** lustro mikrofonu zostaje (patrz G1).
- [x] Studio: redukcja kompresora i napisy o mikrofonie z `source.error` (`bridge-audio-source.ts`).
- [x] Bridge: po handshake'u powtórzenie otwartych `source.error` (G2).
- [x] Bridge ogłasza `audio_mix` (tylko Windows, bez `--test-pattern`, z rendererem albo `--simulate-output`).
- [x] Sprawdzone na Windows bez operatora 15 grudnia 2026 (drugi Bridge na porcie 9573, wersja debug, dokument z pięcioma efektami na kanale i dwoma nieistniejącymi mikrofonami): `audio.levels` 15,0 na sekundę przez minutę strumienia, dwa `device_lost` powtórzone drugiemu połączeniu, sygnał testowy w RTMP −15,05 dB RMS bez przerw przez 20 s, `filled` 0, `dropped` 0, rezerwa 32–45 ms. Kanały były ciche, więc nie sprawdza to brzmienia efektów ani ruchu mierników.
- [x] Sprawdzone z operatorem 15 grudnia 2026: mierniki ruszają się z głosem, a mute je zbija; słuchawki i solo działają jak przedtem; nagranie lokalne ma dźwięk mikrofonu.
- [ ] Zostało do sprawdzenia:
  - wyjęcie mikrofonu pokazuje notę „odłączony” i −60, a powrót ją czyści, także po przeładowaniu gniazda;
  - zatrzymanie Bridge przełącza mierniki na przeglądarkę w ciągu sekundy, a start wraca;
  - przeciąganie suwaka nie migocze miernikami;
  - dźwięk nakładki rusza miernikiem nakładek (od kroku J bez noty „tylko w tej przeglądarce”), a testy Overlay Lab przechodzą.

#### Zmiany względem planu

- **G1. D16 nie da się wykonać przy `audio_mix`.** Lustro mikrofonu w przeglądarce ma innych użytkowników niż odsłuch. Bez niego: (a) operator nie słyszy żadnych mikrofonów w słuchawkach, a solo (kanału i szyny) nic nie robi, bo zmienia tylko wysyłkę do odsłuchu, który Bridge liczy w `MixGraph::process` i odrzuca do kroku H (`audio-engine.ts`, `routeChannel`, `useMonitorOutput.ts`); (b) nagranie lokalne (`useStudioRecording.ts` → `output-capture.ts`) klonuje ścieżkę `programDestination` i nie miałoby mikrofonu; (c) widmo `audioVisual` na kanwie edytora, także w nagraniu, czyta `masterAnalyser` i byłoby płaskie; (d) dźwięki nakładek, dźwięk systemu, karty i pliki grają tylko w grafie przeglądarki, dopóki Bridge nie dostanie kroków I i J. Krzywa EQ potrzebuje tylko `AudioContext`. **Decyzja kroku G:** `audio_mix` zmienia tylko źródło odczytów i napisy. `startMicrophone`, `resumeMicrophones`, `mirrorId`, `useMonitorOutput`, graf, odsłuch, `setSinkId`, nagrywanie i lustro zostają bez zmian. Wynik dla operatora: mierniki kanałów i mastera oraz redukcje kompresorów kanałów i mastera pokazują Bridge, czyli to, co idzie na antenę. Słuchawki dalej idą za sceną **edytora** w przeglądarce. Rząd mierników pokazuje kanały sceny Program (pytanie 4). Kanały systemu i plików pokazują −60 z notą, bo Bridge ich jeszcze nie wysyła.
- **G2. `source.error` ginął przy ponownym połączeniu.** Studio czyści `sourceErrors` przy `hello_acked`, Bridge raportuje raz na źródło, przyczynę i rewizję, a snapshot nie niesie błędów. Po zerwanym gnieździe z tą samą rewizją martwy mikrofon wyglądał na zdrowy. Tak samo kamery i ekrany. Poprawka: `OpenErrors` w `source_events.rs` trzyma otwarte błędy, a snapshot każdego nowego połączenia powtarza te, których źródło jest w dokumencie (zapis w `contract.md`). Inne otwarte karty dostają identyczne powtórzenie, co nic nie zmienia.
- **G3. Szyna nakładek ma w Bridge zawsze −60 do kroku J.** Overlay Lab potrzebuje prawdziwego odczytu (wpis `signal` w `overlay-lab-log.ts`, test `overlay-mute`), więc poziom nakładek i redukcje jej kompresorów zostają z przeglądarki do `overlay_sounds`, z notą „Dźwięki nakładek grają tylko w tej przeglądarce”. Błąd łańcucha (`chainError`) zawsze z przeglądarki, bo ona dalej odsłuchuje i nagrywa.
- **G4. Reguła „pół kolejki” z kontraktu, nie z D10.** D10 mówił „wolna co najmniej połowa”, kontrakt mówi „pomija, gdy w połowie pełna”. Kod: pomiń, gdy `capacity() <= max_capacity() / 2`. Ramki stratne zajmują więc najwyżej 32 z 64 miejsc.
- **G5. Balistyka liczy się z czasu, nie z ramki animacji.** Stałe 0,35 i 0,82 dotyczyły ramki 60 Hz. Przy 15 Hz wskaźnik byłby około 4 razy za wolny. Funkcja `stepMeter` podnosi współczynnik do potęgi `dt / 16,67 ms` i daje identyczne liczby przy 60 Hz (jeden krok 66,7 ms równa się czterem krokom 16,7 ms). Nowy kanał zaczyna od podłogi w chwili poprzedniego kroku.
- **G6. Stan `active` w polach wyboru miał dwa znaczenia.** `InspectorAudioDevices.attachSource` i `OverlaySoundList.addMicrophone` używały go, żeby pominąć `startMicrophone`. Gdyby karmił go Bridge, nowo wybrany mikrofon nigdy by się nie otworzył w przeglądarce. Dochodzi pole `capturing` (stan przeglądarki), a `status` w liście Bridge to stan z `source.error`.
- **G7. `audio_mix` jest ustalane przed miksem.** `Server::bind` bierze `Capabilities`, a mikser startował w jego domknięciu, więc `AudioManager::spawn` przeniesiono przed `bind` (`AudioSetup::new`).
- **G8. Sygnał testowy (`--audio-test-tone`) dochodzi po grafie**, więc nie ma go w `audio.levels`. Zapisane w `contract.md`.
- **G9. Znane, bez zmiany:** `AudioReports` powtarza błąd przy każdej rewizji dokumentu (test to sprawdza), więc przy nieobsługiwanym źródle każda edycja wysyła jedno zdarzenie więcej.
- **G10. Mniejsze różnice w kodzie.** Redukcje kompresorów biorą się z `MixStats::reductions()` z kroku C, nie z osobnych komórek planu G, więc `MeterBoard` nie ma pola `reductions`. `take_levels` zwraca `None` bez dokumentu i gdy mikser nie zrobił bloku od poprzedniego wywołania (licznik `blocks`). Mierniki liczą też, gdy kanał nie jest w scenie Program (odczyt kanału bez zmian, master −60). `LevelCell::take` zeruje szczyt, a RMS tylko odczytuje. `levels.rs` nie ma testu zadania z czasem (potrzebowałby `Publisher`, którego konstruktor jest prywatny dla `bridge-server`), a sama wysyłka stratna ma testy w `publisher.rs` i `transport.rs`. W Studio `audibleChannels` bez sceny zwraca kanały globalne (tak jak graf przeglądarki), a wcześniej rząd był wtedy pusty. Status mikrofonu w polach wyboru jest stanem Bridge tylko wtedy, gdy mierniki idą z Bridge.

### H. Odsłuch (0,75 dnia, po F)

- [x] WASAPI do odtwarzania na `monitorDeviceId` albo domyślnym wyjściu, kompensator dryfu, zmiana urządzenia w trakcie, utrata bez wpływu na program (D11). `bridge-platform/src/windows/audio_render.rs`, `bridge-audio/src/monitor.rs`, `drift.rs` (`CompensatorSpec::monitor`).
- [x] Kontrakt 1.7: zdarzenie `monitor.state`, cecha `audio_monitor` ogłaszana na Windows bez `--no-monitor`. Studio: `pnpm bridge:types`.
- [x] Studio: przy `audio_monitor` przeglądarka nie gra odsłuchu kanałów, które gra Bridge. Pytanie 12 rozstrzygnięte: lustro, graf, nagranie i widmo zostają, a wyciszona jest wysyłka odsłuchowa per kanał (`monitorInBrowser`, H1).
- [x] `just monitor-win [sekundy]`: ton 1 kHz −50 dBFS przez prawdziwy mikser i wyjście, nagranie pętlą zwrotną tego wyjścia, pomiar. Bez mikrofonu, bez zapisu na dysk.
- [x] Testy: kompensator przez wirtualną godzinę ±200 ppm (48 000 i 44 100 Hz), postój 100 ms, rozmiary żądań, wyładowanie dokumentu, NaN i +6 dB, program bez zmian bit w bit z odsłuchem grającym, nieczytającym i padającym, `the_mix_does_not_allocate` z pierścieniem odsłuchu, `MonitorControl` na czasie wirtualnym.
- [ ] Pomiary z tonem po zmianie zasady poziomu (`just monitor-win 60` i `just monitor-win 600`): **otwarte.** Przebieg 600 s z 15 grudnia 2026 (23:26) miał wyciszony `monitor.exe` w mikserze głośności Windows, więc pomiary tonu są nieważne (poziom −146 dBFS, „przerwy” i skoki fazy to cisza). Liczniki niezależne od tonu są ważne, patrz H8. Do powtórzenia.
- [ ] Zostało do sprawdzenia ręcznie:
  - słychać odsłuch w słuchawkach, bez trzasków, przy zmianie wyjścia w opcjach Studio w trakcie `live`;
  - wyjęcie słuchawek: Studio pokazuje, że Bridge nie może odtworzyć odsłuchu, program i RTMP grają dalej, po podłączeniu odsłuch wraca;
  - po zamknięciu karty Studio odsłuch milknie po 10 s, a po otwarciu wraca;
  - zatrzymanie i start Bridge nie daje podwójnego odsłuchu dłużej niż 10 s.

#### Zmiany względem planu

- **H1. Pytanie 12: bramka per kanał, nie `monitorInput`.** Wyciszenie `monitorInput` uciszyłoby też dźwięki nakładek, pliki i dźwięk karty, których Bridge jeszcze nie gra. `AudioGraphChannel` i `overlay` mają pole `monitorInBrowser`, a wysyłka odsłuchowa to `monitorGain(route.monitor, monitorInBrowser)`. Kanał, który miesza mikrofon z plikiem, gra tylko w Bridge (w słuchawkach brakuje wtedy pliku, ale mikrofon nie gra podwójnie). Mikrofony i dźwięk systemu (od kroku I) gra Bridge, pliki, dźwięk karty i nakładki (do kroku J) przeglądarka. Reszta grafu, `programDestination`, analizatory i `setSinkId` bez zmian. Tablica z planu 1.2 (kto gra przy którym stanie połączenia) jest w `application/bridge-monitor.ts`, a 10 s zwłoki w `useBridgeMonitor.ts`.
- **H2. Zapas bloku odsłuchu po wyładowaniu dokumentu.** `MixerCore::make_block` zerował tylko program, więc bez grafu odsłuch powtarzałby ostatnie 10 ms. Teraz zeruje też odsłuch (test `unload` sprawdza dokładne zero od następnego bloku).
- **H3. Suma odsłuchu jest czyszczona i obcinana jak program.** NaN daje 0, a wartości poza ±1 są obcinane (`push_monitor`). Test z NaN i +6 dB w grafie.
- **H4. `moonbase:browser-tab` (krok I, punkt 2) było już zrobione.** `control.rs::audio_key`, test `a_browser_tab_source_reports_unsupported_once_per_revision`. Punkt zaznaczony w kroku I bez zmian w kodzie.
- **H5. Opóźnienie odsłuchu to 45-60 ms, nie 40 ms.** Blok 10 ms, zapas 20 ms i bufor urządzenia 20-22 ms. Zmierzone w H8: zapas 20,0 ms, bufor urządzenia 22,0 ms, razem z blokiem 52 ms do urządzenia.
- **H6. Utrata wyjścia jest widoczna.** D11 mówiło o samym logu. Kontrakt 1.7 dodaje `monitor.state` (`idle`, `starting`, `playing`, `failed`, `echoRisk`), jedno zdarzenie na zmianę i powtórzenie po handshake'u. Studio pokazuje powód pod wyborem wyjścia i pod miernikami. Brakujące wyjście wybrane przez operatora milczy i nie spada na domyślne (głośniki przy otwartym mikrofonie). Bridge zamyka odsłuch po 10 s bez Studio.
- **H7. Flaga `--no-monitor`** (`MOONBASE_BRIDGE_NO_MONITOR`), żeby drugi Bridge testowy nie grał na wyjściu operatora.
- **H8. Pomiar na sprzęcie (`just monitor-win`, 15 grudnia 2026, wyjście domyślne, pętla zwrotna 96 kHz stereo).**
  - 60 s: 580 okien po 100 ms po pierwszych 2 s. Częstotliwość 1000,0076 Hz (z nachylenia fazy, kryterium ±0,5 Hz). 0 skoków fazy powyżej 0,2 rad (największy 0,1039 rad), 0 przerw, 0 nieciągłości pętli zwrotnej. 0 niedopełnień, 0 przepełnień, 0 odrzuconych ramek. Zapas po 30 s: 20,03 ms (19,92-20,10), dryf 19,1 ppm. Opóźnienie: zapas 20,07 ms + bufor urządzenia 22,00 ms + blok 10 ms = 52,07 ms (granica 80 ms). Program z `PcmBus`: cisza (6006 bloków, szczyt 0), 0 spóźnionych bloków. Przerwa 300 ms w źródle: ton znika w 1,08 s i wraca 80 ms po jej końcu (granica 500 ms).
  - **Kryterium „ton powyżej −70 dBFS” nie przechodzi na tej maszynie, i to nie jest błąd Bridge.** Mediana poziomu to −95,02 dBFS. Głośność punktu końcowego, odczytana tylko do odczytu przez `IAudioEndpointVolume`, to 5 % (−45,02 dB), a −50 − 45,02 = −95,02. Pętla zwrotna leży więc za głośnością punktu końcowego, co potwierdza zastrzeżenie z planu (0.4). Pozostałe pomiary (częstotliwość, fazę, przerwy) liczy się względem mediany, więc to poziom bezwzględny jest jedynym, który zależy od ustawienia głośności. Dlatego po tym przebiegu zasada poziomu została zmieniona (krok I, I8): `just monitor-win` czyta głośność i wyciszenie punktu końcowego oraz sesji tego procesu (tylko odczyt) i oczekuje −50 dBFS plus te głośności, w oknie ±3 dB. Wyciszone wyjście lub aplikacja, oczekiwany poziom poniżej −110 dBFS albo zmiana głośności w trakcie dają „nie da się zmierzyć” i kod wyjścia 2. Pomiar po zmianie jest otwarty (patrz niżej).
  - 600 s: **pomiar tonu nieważny**, bo operator wyciszył `monitor.exe` w mikserze głośności w trakcie przebiegu (poziom −146 dBFS, 2944 „przerwy”, 5 skoków fazy, brak powrotu po przerwie 300 ms: to skutek wyciszenia, nie wady). Liczniki niezależne od tonu są ważne: 0 niedopełnień, 0 przepełnień, 0 odrzuconych ramek, zapas po 30 s 20,01 ms w zakresie 19,64-20,38 ms przez 570 s, dryf −3,0 ppm, opóźnienie 51,98 ms, 60 006 bloków programu w całości cichych, 0 spóźnionych bloków, 0 nieciągłości pętli zwrotnej. Pomiar tonu zostaje otwarty.
- **H9. Odstępstwa od planu w kodzie.** (a) `DeviceFormat::write_stereo` skaluje przez 2^(n−1) z nasyceniem, dokładna odwrotność `convert` (plan: ×32767), bo inaczej test okrężny przekraczał 1 LSB, a tolerancji nie poszerzano. (b) Plan 5 mówi „solo ucisza pozostałe w obu”, kod (`routing.rs`) izoluje solo tylko odsłuch, a program zostaje bez zmian, więc test sprawdza to drugie. (c) `FakeOutputScript.record` oraz `FakeOutputs::attempts` i `set_default_endpoint` doszły do atrapy. (d) Test postoju używa sinusa 0,05, żeby przejście przez cięcie było poniżej 0,1. (e) Kompensator odsłuchu korzysta z istniejącego rachunku `undelivered` kompensatora, bez dodatkowej flagi `in_flight`. (f) Test godzinny pompuje urządzenie przed zapisem bloku na końcu każdego kroku, bo inaczej stos testowy dawał zapas poza 15-25 ms.

### I. Dźwięk systemu (0,75 dnia, po F)

- [x] Loopback procesu z wykluczeniem drzewa Bridge, zapas na zwykły loopback (D6). Cisza bez pakietów to nie błąd. `bridge-platform/src/windows/audio_activate.rs`, `audio_system.rs`, `LoopbackState`.
- [x] `moonbase:browser-tab`: `unsupported` raz (zrobione wcześniej, patrz H4).
- [x] Zapas na zwykłym loopbacku wyłącza wysyłkę odsłuchową kanałów z dźwiękiem systemu i ustawia `echoRisk` (I2). Testy w `engine_tests.rs` i `monitor.rs`.
- [x] `system_audio` ogłaszane razem z `audio_mix` (I4).
- [x] Studio: „Dźwięk systemowy” bez `getDisplayMedia` przy `system_audio` (`bridge-system-audio.ts`, `OverlaySoundList.vue`, `InspectorAudioDevices.vue`).
- [x] `just loopback-win` zbudowane i sprawdzone na sztucznych próbkach (`tone_check.rs`). **Nie uruchomione** z tonem, bo operator nie chce słyszeć tonu do czasu zapowiedzi.
- [ ] Pomiar `just loopback-win` i powtórzone `just monitor-win` z nową zasadą poziomu: **otwarte.** Wyniki do wpisania po przebiegu z operatorem.
- [ ] Zostało do sprawdzenia ręcznie:
  - film w przeglądarce jako dźwięk systemu, odsłuch na tym samym wyjściu: w VLC nie ma echa odsłuchu (kamień milowy 7);
  - Windows bez przechwytywania procesu (przed buildem 20348) albo wymuszone niepowodzenie: zapas działa, log ostrzega raz, `echoRisk` w Studio, gdy odsłuch gra na tym samym wyjściu.

#### Zmiany względem planu

- **I1. Przechwytywanie procesu: fakty z cichego testu (`loopbacks_deliver_packets_without_a_sound`, 16 grudnia 2026, Windows 10.0.26300).** Test otwiera przechwytywanie procesu w obu trybach i loopback domyślnego wyjścia, nic nie gra, zlicza tylko pakiety i nie patrzy na próbki. Wynik: (a) `Initialize` przyjmuje 48 kHz, 2 kanały, float 32 (`F32`) od razu, więc zapas PCM16 nie był potrzebny; (b) w ciągu 2 s przychodzi 200 pakietów na każdy tryb (100 na sekundę, bloki 10 ms), także gdy nic nie gra, i żaden nie ma flagi „cisza”, więc przy ciszy pakiety nadal płyną (nie sprawdzano, czy zawierają same zera); (c) 0 z 200 pakietów miało znacznik poza 100 ms od zegara, 0 nieciągłości, więc znaczniki QPC są prawidłowe; (d) loopback domyślnego wyjścia przy ciszy dał **0 pakietów w 2 s** (wyjście ma 96 kHz, 8 kanałów, `F32`, Bridge bierze pierwsze dwa), zgodnie z założeniem, że Windows nic nie wysyła dla cichego punktu końcowego. Pytania z 0.4 planu o format, znaczniki i pakiety w ciszy mają więc odpowiedź. Ton nie był grany, więc „czy ton jest w przechwyceniu” i „czy wykluczenie działa” zostają do `just loopback-win`.
- **I2. Reguła echa.** Z przechwytywaniem procesu odsłuch Bridge nigdy nie wraca na program, bo drzewo procesów Bridge jest wykluczone. W zapasie (`LoopbackState::endpoint()` jest `Some`) `Control::rebuild` zeruje `monitor_send` kanałów ze źródłem `SourceInput::System`, bo loopback, odsłuch i wyjście tworzyłyby pętlę ze wzmocnieniem 1. Kanał mieszający system z mikrofonem traci wtedy cały odsłuch. `Control` przebudowuje graf, gdy endpoint zmienia się między `None` i `Some`. Gdy ten endpoint jest wyjściem, na którym gra odsłuch, `monitor.state` ma `echoRisk: true` i log ostrzega raz (pytanie 8). Ten strażnik nie był w pytaniu 8.
- **I3. Zapas podąża za domyślnym wyjściem.** Wątek `audio-system` sprawdza `GetDefaultAudioEndpoint` co 2 s. Zmiana domyślnego albo unieważniony punkt końcowy otwiera loopback od nowa w tym samym pierścieniu (ten sam `AudioWriter`, gdy format jest ten sam, z `mark_discontinuity`). Gdy ponowne otwarcie się nie uda, sesja zgłasza błąd, a `AudioManager` próbuje po 2 s.
- **I4. `system_audio` nie zależy od odsłuchu ani od wyjścia.** Ogłaszane razem z `audio_mix`, także z `--no-monitor`. Test w `main.rs` (Windows: cecha jest, inne systemy: brak).
- **I5. Przechwytywanie procesu nie sprawdza numeru buildu.** Dokumentacja Microsoftu podaje 20348 w jednym miejscu i 20438 w drugim, więc Bridge próbuje i przy błędzie przechodzi na zapas (jeden ostrzegawczy log na proces). Windows 10 19045 zawsze wpada w zapas. Ta maszyna ma build 26300.
- **I6. Zmiany zachowania do zapowiedzenia operatorowi (plan 0.3).** (a) Z `system_audio` to, co przeglądarka nadal gra w słuchawkach (pliki, dźwięk karty, nakładki do kroku J), trafia do dźwięku systemu i na program, bo wykluczenie drzewa Bridge nie wyklucza przeglądarki. (b) Studio nie przechwytuje już dźwięku systemu, więc nagranie lokalne i widmo go nie mają (nota `systemFromBridge`).
- **I7. Znaczniki pakietów loopbacku.** Dla obu rodzajów loopbacku znacznik spoza 100 ms od zegara albo z flagą błędu zastępuje „teraz minus długość pakietu” (`loopback_stamp`). Mikrofony bez zmian.
- **I8. Zasada poziomu w `just monitor-win` i `just loopback-win`.** Pętla zwrotna leży za głośnością punktu końcowego i sesji aplikacji (H8). `bridge_platform::output_volume` czyta (nigdy nie ustawia) głośność i wyciszenie punktu końcowego oraz sesji procesu przez `IAudioEndpointVolume` i `IAudioSessionManager2` (nowa cecha `Win32_Media_Audio_Endpoints` istniejącej paczki `windows`, bez nowych paczek). Oczekiwany poziom to −50 dBFS plus te głośności, dopuszczalne ±3 dB (stała granica −70 dBFS odpadła). Wyciszenie, oczekiwany poziom poniżej −110 dBFS albo zmiana głośności w trakcie przebiegu kończą się „nie da się zmierzyć” i kodem 2. Przechwytywanie procesu może leżeć przed głośnościami albo za nimi (nieznane), więc `loopback-win` przyjmuje poziom −50 dBFS albo poziom po głośnościach i drukuje, który. Arytmetyka (`tone_check.rs`, Goertzel, faza, oczekiwany poziom, wykluczenie o 30 dB) ma testy na sztucznych próbkach.
- **I9. Studio: brak testu komponentu.** Repozytorium nie ma `@vue/test-utils`, więc „z warunkiem `captureSystemAudio` nie jest wołane” nie ma testu komponentu. Warunek jest czystą funkcją (`systemAudioFromBridge`) z testami, a komponenty tylko ją czytają.
- **I10. Przegląd kroku (16 grudnia 2026).** Dwie poprawki po przeczytaniu diffu. (a) Gdy Windows nie odpowie na żądanie loopbacku procesu w 2 s, parametry żądania zostają w pamięci, zamiast zniknąć ze stosu, bo system może je jeszcze czytać. (b) „Dźwięk systemowy” w Studio czyta warunek raz, przed oknem przeglądarki. Wcześniej anulowane okno dodawało źródło, jeśli Bridge połączył się w tym czasie. Wyjścia awaryjnego na zwykły loopback nie sprawdzono na sprzęcie, bo ta maszyna ma loopback procesu.

### J. Pliki audio i dźwięki nakładek (1,5 dnia, po E)

- [x] `bridge-encoder`: dekoder plików audio jako sesja `AudioKey::File` (`decode/audio.rs`, `AudioFileSessions`), pętla, błędy `asset_missing`, `decode_failed` i `unsupported` jak przy wideo.
- [x] Głosy nakładek: cache w pamięci (`overlay.rs`), rampy, `playbackRate`, pętla między `startTimeSec` i `endTimeSec`, szyna nakładek z własnym łańcuchem i miernikiem (`voices.rs`, `graph.rs`). Komendy `overlay.voice.*` i `overlay.voice.ended` (D15).
- [x] Cecha `overlay_sounds` ogłaszana, gdy działa miks, otwarty jest katalog assetów i jest `ffmpeg`. Oznacza też, że Bridge gra źródła z plików (J2).
- [x] Studio: adapter portu nakładek (`bridge-overlay-port`), odsłuch plików i nakładek po stronie Bridge, noty w interfejsie. Testy adaptera i komend.
- [x] `just av-check-win`: test na prawdziwym strumieniu na Windows (`tools/av-check.mjs`). Uruchamia własnego Bridge na porcie 9573 bez odsłuchu i bez urządzeń, nagrywa strumień z MediaMTX i mierzy błyski i dźwięki. Wyniki z 16 grudnia 2026 (24 z 24, dwa pełne przebiegi):
  - plik w pętli przez 10 minut: 119 powtórzeń co 5,000 s, bez odchyłki, `filledMs` i `droppedMs` równe 0;
  - brak pliku: `asset_missing` ze źródłem i assetem, a po wgraniu pliku powrót w 1 s;
  - dźwięk nakładki wobec zmiany sceny wysłanej razem z nim: od −50 do −10 ms, średnio −26 i −32 ms (dźwięk za wcześnie, limit kroku J to 120 ms; po kroku K średnio −6 i −8 ms, limit 50 ms);
  - pętla bez przerw przy 5 zmianach sceny, cisza 47 ms po zerwaniu połączenia ze Studio.
- [ ] Zostało do sprawdzenia ręcznie:
  - dźwięk nakładki z listy i z wyzwalacza słychać w VLC i w słuchawkach z Bridge, raz, bez drugiego głosu z przeglądarki (kamień milowy 9);
  - plik audio jako źródło kanału: to samo, a fader i mute w Studio działają na niego w VLC.

#### Zmiany względem planu

- **J1. Sesja bez odbiorcy otwiera się od nowa.** `AudioManager` trzyma sesję 10 s po zwolnieniu. Źródło wzięte ponownie w tym czasie nie dostawało pierścienia z próbkami i milczało. Teraz taka sesja zamyka się i otwiera jeszcze raz. Dotyczy to też mikrofonów.
- **J2. Jedna cecha na dwie rzeczy.** Pliki audio i dźwięki nakładek potrzebują tego samego (`ffmpeg` i katalog assetów), więc `overlay_sounds` mówi Studio o obu. Opis w `contract.md`.
- **J3. Limity.** 64 głosy naraz, 128 MiB próbek na jeden dźwięk (około 5,8 minuty stereo), 256 MiB cache (LRU). Dźwięk, który właśnie gra, nie wypada z cache. Przekroczenie zgłasza `overlay.voice.ended` z `failed` i kodem. Pliki źródeł kanałów grają strumieniem i nie mają limitu długości.
- **J4. Rampa głosu ma 10 ms, nie 20 ms.** To długość bloku miksera i wszystkich innych ramp w Bridge. Różnicy względem Studio nie słychać jako trzasku.
- **J5. Pętle kończą się, gdy żadne Studio nie jest połączone.** Po przeładowaniu karty nikt nie zna identyfikatorów tych głosów, więc nie dałoby się ich zatrzymać. Dźwięki jednorazowe grają do końca. Zmiana dokumentu na inny kończy wszystkie głosy, zmiana sceny żadnego.
- **J6. Poprawka w Studio przy okazji.** Zapętlony dźwięk nakładki z ustawionym `endTimeSec` grał w przeglądarce tylko raz, a bez niego wracał do początku pliku zamiast do `startTimeSec`. Teraz Studio i Bridge grają tę samą pętlę.
- **J7. Znane ograniczenia.**
  - Pozycja pliku w Bridge i w lokalnym nagraniu z przeglądarki jest różna, bo to dwa osobne odtwarzacze.
  - Dźwięki z adresu `https` (`remoteUrl`; `playUrl` usunięto razem z alertami) nie wchodzą na Program ani do odsłuchu z Bridge. Trafiają tylko do lokalnego nagrania. Wcześniej było je słychać w słuchawkach z przeglądarki. Studio pokazuje o tym notę.
  - Gdy Bridge nie zagra dźwięku (brak pliku, zły plik), w słuchawkach jest cisza, a Studio pokazuje powód.
  - Przy dwóch kartach Studio pętla włączona w jednej zostaje po jej zamknięciu, dopóki druga jest połączona.
  - Źródło, które ma naraz urządzenie i plik, zostaje w przeglądarce.
  - Podpięcie portu w komponentach Vue nie ma testu komponentu (jak I9).
- **J8. Test, który mylił raporty.** `program_audio_reaches_ffmpeg_in_step_with_the_frames` i `program_audio_at_29_97_follows_the_frame_count` padły razem raz na kilkanaście przebiegów na Windows. Przyczyna była w teście: dwa testy obudzone tym samym tyknięciem zegara dostawały tę samą nazwę pliku raportu i jeden czytał liczby drugiego (94 klatki i 150 550 próbek to dokładnie 29,97 kl./s). Nazwa ma teraz licznik. Po poprawce 35 z 35 pełnych przebiegów na Windows. Tolerancje bez zmian.
- **J9. `just e2e-rtmp` nie restartuje już MediaMTX.** Recepta tworzyła kontener od nowa przy każdym teście i przerywała każdy działający strumień (tak padł jeden przebieg 10-minutowy). Teraz używa serwera, który już odpowiada na porcie 1935.

### K. Synchronizacja A/V i `syncOffsetMs` (0,5 dnia, po E i F)

- [x] Obraz dobierany do dźwięku zamiast stałego zapasu `D` (K1). Linia opóźniająca kanału dla dodatniego `syncOffsetMs`, ujemny jako 0 z logiem i notą w Studio.
- [x] Pomiar na Windows bez operatora: `just av-check-win` z syntetyczną kamerą i mikrofonem (`--av-sync-test`), które co 2,005 s dają błysk i ton w tej samej chwili. Strumień idzie przez prawdziwy renderer, mikser, enkoder AMF i MediaMTX. Tabela niżej.
- [x] Punkty 4 i 12 kamienia milowego bez operatora, też w `just av-check-win`:
  - `routing`: kanał bez `global` milczy na programie, gra po wejściu swojej sceny (−9,0 dB, jak w pliku) i milknie po wyjściu, do 10 ms od zmiany obrazu;
  - `ffmpeg-killed`: po zabiciu enkodera w `live` błąd przychodzi po 24 ms, mierniki idą dalej (najdłuższa przerwa 77 ms), a po wznowieniu obraz i dźwięk wracają w 1,1 s.
- [ ] Pomiar klaśnięciem z prawdziwą kamerą i mikrofonem, razem z operatorem. Wynik mówi, jaki `syncOffsetMs` ustawić dla tego zestawu.

Dźwięk względem obrazu w nagraniu ze strumienia, w milisekundach (plus: dźwięk później). Windows, 16 grudnia 2026, błysk co 2 s przez minutę. Limit średniej to ±8 ms, limit każdego błysku to jedna klatka.

| Przypadek | Przed krokiem K: średnia (zakres) | Po kroku K, przebieg 1 | Po kroku K, przebieg 2 |
| --- | --- | --- | --- |
| 30 kl./s | +44,1 (25…78) | −0,9 (−17…15) | −2,1 (−19…13) |
| 60 kl./s | +41,2 (25…57) | −0,3 (−8…7) | −0,9 (−8…7) |
| 30 kl./s, kompresor i limiter | średnia +68,8 | +0,4 (−16…16) | +1,2 (−16…16) |
| `syncOffsetMs` 200 ms | +46,2 (nie działało) | +201,0 | +199,3 |
| dźwięk nakładki ze zmianą sceny | −26 i −32 | −5,7 (−20…10) | −7,6 (−26…11) |

Zakres około ±16 ms przy 30 kl./s to sama siatka klatek: błysk może się zacząć tylko z klatką, a ton w dowolnej chwili. W żadnym przebiegu nie dopełniono ani nie wyrzucono dźwięku (`filledMs` i `droppedMs` równe 0).

#### Zmiany względem planu

- **K1. Obraz idzie za dźwiękiem, nie odwrotnie.** Stały zapas z D13 trzeba by dobierać do klatkażu, karty i łańcucha efektów. Zamiast tego każda klatka ma czas narysowania (`Frame.drawn_ns`), a `PcmBus` zna czas przechwycenia następnej próbki. Pisarz trzyma klatki z ostatnich 250 ms i wysyła tę, która pasuje do dźwięku (`avsync.rs`). Dźwięk nigdy nie jest rozciągany ani cięty, żeby dogonić obraz.
- **K2. Jedno przesunięcie przed `live`.** Zanim strumień ruszy, pisarz przesuwa dźwięk o mniej niż jedną klatkę, żeby trafić w siatkę klatek. Po starcie już go nie rusza.
- **K3. Zapas dźwięku to 40 ms.** Pierwsza wersja miała 20 ms i pod obciążeniem zdarzała się cisza. Strumień jest przez to o około 20 ms bardziej opóźniony.
- **K4. Kanały czekają na najdłuższy łańcuch.** Kompresor i limiter opóźniają swój kanał, więc pozostałe dostają linię opóźniającą tej samej długości. Wyciszony kanał z limiterem też się liczy, żeby mute nie przesuwał reszty. `syncOffsetMs` dokłada się tylko do programu, nie do odsłuchu.
- **K5. Dźwięki nakładek startują 30–80 ms po komendzie**, także w słuchawkach. Inaczej wyprzedzałyby obraz, który wywołała ta sama akcja.
- **K6. Scena czytana w chwili rysowania.** Renderer brał scenę przed snem do następnej klatki, więc zmiana mogła wejść o klatkę później.
- **K7. Gubione klatki.** Pomiar na Windows pokazał, że ginie około 7 % klatek, także przed krokiem K: gdy dwie wracały z karty naraz, renderer publikował tylko nowszą. Teraz publikuje wszystkie po kolei, a `FrameBus` pamięta 4 ostatnie. Wynik: 0 zgubionych na 2121 klatek (30 kl./s) i na 4295 (60 kl./s).
- **K8. Dokładny zegar renderera.** `Condvar` na Windows budzi się z zegarem 15,6 ms, więc klatki powstawały do 11 ms obok siatki. Ostatnie 20 ms przed klatką to teraz krótkie `thread::sleep` z zegarem wysokiej rozdzielczości. W granicy ±2 ms mieści się 100 % klatek zamiast 25 %. Ustawienia zegara całego Windows zostają bez zmian. Odrzucone: `timeBeginPeriod(1)` (działa na cały proces, bierze więcej prądu i w Windows 11 nie jest gwarantowane dla programu bez widocznego okna) oraz własny czasomierz Windows (`unsafe`, zostaje jako zapas).
- **K9. Poprawki po przeglądzie kroku (16 grudnia 2026).** (a) Kolejka klatek jest liczona w czasie, nie w sztukach. Po zmianie projektu z 30 na 60 kl./s w trakcie strumienia sięgała tylko 117 ms wstecz i przy długim łańcuchu efektów obraz wyprzedzał dźwięk. (b) Zatrzymanie grającego dźwięku nakładki czeka tak samo jak start (K5). Wcześniej ponowne wyzwolenie grającego dżingla dawało 21–47 ms ciszy. (c) `just av-check-win` uznaje każdy przyrost `filledMs` i `droppedMs` za błąd. Wcześniej tylko go wypisywał.
- **K10. Wgranie pliku, który właśnie gra.** Nowy przypadek `av-check` trafił na błąd Bridge: Windows nie podmienia pliku otwartego przez `ffmpeg`, więc ponowne wgranie tego samego pliku, na przykład z drugiej karty Studio, dawało 500. Teraz Bridge uznaje je za zrobione, bo plik na miejscu ma ten sam skrót.
- **K11. Znane ograniczenia.**
  - Opóźnienia samej kamery i mikrofonu Bridge nie zna. Do tego służy `syncOffsetMs`. Dźwięk, który jest już za późno, zostaje za późno (wartość ujemna gra jak 0).
  - Gdy komputer przytnie się tak, że zabraknie dźwięku, przesunięcie może się potem zmienić o najwyżej pół klatki i zostaje do końca strumienia.
  - Obraz dogania dźwięk opóźniony przez efekty do około 250 ms. Dłuższy łańcuch zostawia dźwięk za obrazem.
  - Zmiana lookahead w trakcie `live` przesuwa obraz stopniowo, po klatce.
  - Pisarz trzyma 8 klatek przy 30 kl./s i 15 przy 60 (przy 1080p około 8 MB każda), najwyżej dwa razy tyle, gdy renderer pracuje szybciej niż strumień.
  - Zmiana głośności grającej nakładki działa od razu, więc wyprzedza obraz o te same 30–80 ms.

### M. Kamień milowy i domknięcie (1 dzień)

- [x] Punkty kamienia milowego, które da się sprawdzić bez operatora (tabela niżej).
- [ ] Punkty z operatorem: lista niżej.
- [x] `plan.md` i sekcja „Stan”.

#### Stan (16 grudnia 2026)

Kod etapu 9 jest gotowy na Windows. Zostało sprawdzenie z prawdziwymi urządzeniami i uszami, razem z operatorem.

| Punkt kamienia milowego | Stan |
| --- | --- |
| 1. Dwa mikrofony i dźwięk systemu | Jeden mikrofon sprawdzony z operatorem 15 grudnia. Dwa naraz i dźwięk systemu: do sprawdzenia |
| 2. Fader, pan, mute, solo w `live` | Sprawdzone z operatorem 15 grudnia. Solo z odsłuchem Bridge: do sprawdzenia |
| 3. Ten sam łańcuch efektów w Studio i Bridge | Liczby zgodne w testach, na ucho sprawdzone 15 grudnia. Porównania ±1 dB na tym samym głosie nie zrobiono |
| 4. Kanał bez `global` gra tylko w swojej scenie | Sprawdzone: `just av-check-win routing` |
| 5. Wyjęcie mikrofonu w `live` | Sprawdzone z operatorem 17 grudnia 2026: `device_lost`, RTMP bez przerwy, powrót sam po 50 s, także po przeładowaniu Studio w trakcie |
| 6. `device_busy`, `permission_denied` | Mapowanie błędów w testach, na sprzęcie do sprawdzenia |
| 7. Brak echa odsłuchu w dźwięku systemu | Do sprawdzenia. W przebiegu 17 grudnia Bridge nie otworzył dźwięku systemu |
| 8. Zmiana i wyjęcie słuchawek | Do sprawdzenia. W przebiegu 17 grudnia odsłuch grał cały czas na jednym wyjściu |
| 9. Dźwięki nakładek | Sprawdzone w strumieniu (`av-check`). Słuchawki i VLC: do sprawdzenia |
| 10. Synchronizacja na początku i po 2 h | Z syntetyczną kamerą i mikrofonem: średnio −2,2 ms w środku i −2,0 ms na końcu, zmiana przez 2 h poniżej 1 ms. Prawdziwa kamera: do sprawdzenia |
| 11. 2 godziny `live` | Sprawdzone bez operatora, na obrazie i dźwięku testowym (tabela niżej). Bez prawdziwych mikrofonów, dźwięku systemu, odsłuchu i otwartego Studio: do powtórzenia razem |
| 12. Zabicie `ffmpeg` | Sprawdzone: `just av-check-win ffmpeg-killed`. Odsłuch przy tym: do sprawdzenia |
| 13. Restart sterownika karty | Do sprawdzenia |
| 14. Studio bez Bridge | Nagranie lokalne sprawdzone 15 grudnia z Bridge. Bez Bridge: do sprawdzenia |

Przebieg 2 h z 16 grudnia 2026: `just av-check-win sync-long --minutes 120 --fps 30 --size 1920x1080`, RX 9070 XT, koder AMF, 28 z 28 punktów.

| Pomiar | Wynik |
| --- | --- |
| Prędkość kodera | 1,0 od 20. minuty do końca |
| `filledMs`, `droppedMs`, pominięte klatki | 0 przez cały przebieg |
| `driftPpm` | od −2,4 do 2,8 |
| Pamięć prywatna Bridge | 591,8 MB po rozgrzewce, 592,2 MB na końcu |
| Uchwyty Bridge | 459 po rozgrzewce i na końcu |
| CPU | Bridge 0,36 rdzenia, `ffmpeg` 0,42 rdzenia |

CPU nie da się wprost porównać z etapem 8 (około 0,7 rdzenia), bo tamten przebieg miał ekran, okno i kamerę.

Przebieg z operatorem 17 grudnia 2026 (około 2,5 min `live`, jeden mikrofon, kamera, odsłuch): operator zgłosił, że wszystko działa. Log Bridge potwierdza wyjęcie i powrót mikrofonu. Nie ma w nim drugiego mikrofonu, dźwięku systemu ani zmiany wyjścia odsłuchu, więc te punkty zostają otwarte. Przesunięcie dźwięku liczone przez Bridge: od −0,5 do +0,8 ms. Klaśnięcia nie zmierzono w nagraniu.

#### Do sprawdzenia z operatorem

Na start: `just run-win`, MediaMTX, Studio w przeglądarce, VLC, dwa mikrofony (jeden USB) i słuchawki.

1. **Mikrofony.** Dwa mikrofony i dźwięk systemu naraz w VLC, mierniki ruszają się z głosem.
2. **Wyjęcie mikrofonu USB w `live`.** Obraz idzie dalej, Studio pokazuje „odłączony” (także po przeładowaniu karty), po podłączeniu dźwięk wraca sam.
3. **Słuchawki.** Zmiana wyjścia w opcjach w `live`, wyjęcie i powrót. Bez trzasków, strumień bez przerwy.
4. **Dźwięk systemu.** Film w przeglądarce i odsłuch na tym samym wyjściu: w VLC nie ma echa.
5. **Pliki i nakładki.** Dźwięk nakładki i plik na kanale słychać raz, w VLC i w słuchawkach. Fader i mute działają na plik.
6. **Studio i Bridge.** Po zamknięciu karty odsłuch milknie w 10 s. Zatrzymanie i start Bridge przełącza mierniki. Bez Bridge Studio miksuje i nagrywa samo.
7. **Klaśnięcie** przed kamerą z mikrofonem: wynik mówi, jaki `syncOffsetMs` ustawić.
8. **Restart karty** (`Win+Ctrl+Shift+B`) w `live`: dźwięk w VLC bez przerwy.
9. **Blokady mikrofonu.** Zajęty na wyłączność i wyłączony w ustawieniach prywatności: Studio podaje powód.
10. **Pomiary z cichym tonem**, po zapowiedzi: `just monitor-win 60`, `just monitor-win 600`, `just loopback-win`.

## Kamień milowy

Bridge na Windows (`just run-win`), MediaMTX w WSL, Studio w przeglądarce na hoście, VLC na Windows.

1. Dwa mikrofony na dwóch kanałach i dźwięk systemu. VLC słyszy wszystkie trzy. Mierniki w Studio idą z Bridge i ruszają się razem z głosem.
2. Fader, trim, pan, mute i solo zmienione w trakcie `live`: zmiana słyszalna w odsłuchu od razu, a w VLC z opóźnieniem odtwarzacza. Solo zmienia tylko odsłuch.
3. Ten sam łańcuch (bramka, górnoprzepustowy, EQ, kompresor, limiter) na mikrofonie w Standalone i w trybie połączonym: na ucho to samo, mierniki w tych samych miejscach ±1 dB.
4. Kanał bez `global`, którego `audioVisual` jest tylko w innej scenie: cichy na programie, gra po „Na program” na tamtą scenę.
5. Wyjęcie mikrofonu USB w `live`: obraz i RTMP trwają, kanał cichy, `device_lost` w Studio. Po podłączeniu dźwięk wraca sam.
6. Mikrofon zajęty w trybie wyłącznym przez inny program: `device_busy`. Mikrofon wyłączony w ustawieniach prywatności: `permission_denied`.
7. Film w przeglądarce jako dźwięk systemu, odsłuch na tym samym wyjściu: w VLC nie ma echa odsłuchu.
8. Odsłuch na słuchawkach USB, zmiana na głośniki w trakcie `live`: przełącza się bez przerwy w RTMP. Wyjęcie słuchawek nie rusza programu.
9. Dźwięk nakładki z listy: słychać w VLC i w odsłuchu według `monitoring` szyny.
10. Klaśnięcie przed kamerą z mikrofonem na początku i po 2 godzinach: przesunięcie obrazu i dźwięku poniżej 1 klatki i bez zmiany w czasie.
11. 2 godziny `live` 1080p30 z dwoma mikrofonami, dźwiękiem systemu, odsłuchem i otwartym Studio:
    - `speed` około 1,0;
    - `filledMs` i `droppedMs` nie rosną po starcie;
    - `driftPpm` stały;
    - pamięć i uchwyty płaskie;
    - CPU Bridge nie większe od etapu 8 o więcej niż 0,2 rdzenia.
12. Zabicie `ffmpeg.exe` w trakcie: RTMP `error`, mierniki i odsłuch działają dalej, wznowienie wraca z dźwiękiem.
13. Restart sterownika karty (`Win+Ctrl+Shift+B`) w `live`: dźwięk w VLC bez przerwy.
14. Bez Bridge Studio nadal miksuje i nagrywa lokalnie w przeglądarce.

## Poza etapem

- Dźwięk wideo i animacji był tu poza etapem. Wszedł w etapie 10 jako `visual_audio` ([stage-10-visual-audio.md](./stage-10-visual-audio.md)).
- Dźwięk pojedynczej aplikacji (loopback procesu w trybie włączenia) (D6).
- Źródło `browser` i jego dźwięk karty (`moonbase:browser-tab`), razem z silnikiem stron (plan.md, punkt 10).
- Dźwięki nakładek z adresu `https` w Bridge (alerty `playUrl` usunięto ze Studio).
- Mikrofon kamery (`CameraSource.settings.audioInputDeviceId`): Studio nie ma do niego interfejsu.
- Element `audioVisual` (widmo) rysowany na Program Output. Dane miksu będą w `bridge-audio`, ale rysowanie to praca w `bridge-render`.
- Wspólny menedżer sesji dla obrazu i dźwięku (D1).
- Ujemny `syncOffsetMs` i ręczne opóźnienie programu w dokumencie (pytania 6 i 7).
- WASAPI w trybie wyłącznym i niskie okresy (`IAudioClient3`).
- Linux: PipeWire (D17), razem z krokiem H etapu 8.
- macOS.

## Otwarte pytania

Operator przyjął zalecenia do pytania 11 włącznie 14 grudnia 2026. Pytanie 12 doszło później i operator rozstrzygnął je w kroku H. Kolejność pracy: ścieżka minimum A, B, D, E, F, potem biquady i bramka z C, jeśli zostanie czas, potem G, reszta C, H, I, J, K. Poprawka limitera w Studio idzie od razu.

1. **Termin.** Kroki A–M to około 13 dni pracy. Do 18 grudnia zostało 5 dni roboczych (14–18 grudnia). Poprzednie etapy trwały dłużej niż plan.
   **Zalecenie:** na 18 grudnia ścieżka minimum A, B, D, E, F (około 5,25 dnia): mikrofon w strumieniu z gainami, panoramą, mute, solo, trasowaniem i ciszą przy braku dźwięku. Z kroku C tylko biquady i bramka (tanie, około 0,5 dnia), jeśli zostanie czas. Efekty spoza minimum są do tego czasu pomijane z logiem, a Studio w trybie połączonym ostrzega, że łańcuch nie gra. Potem G, reszta C, H, I, J, K.
2. **Błąd limitera w Studio** (`1 + g`).
   **Zalecenie:** poprawić w Studio od razu (jedna linia i test). Bridge robi limiter poprawnie.
3. **Q filtra górnoprzepustowego w dB** (zachowanie Web Audio, garb przy domyślnym 0,707).
   **Zalecenie:** Bridge kopiuje Web Audio, żeby brzmiało tak samo. Poprawka w obu miejscach razem, później.
4. **Scena do trasowania.**
   **Zalecenie:** Program w Bridge. Studio w Standalone dalej bierze scenę edytora, bo tam nagrywa kanwę edytora.
5. **Dźwięk wideo i animacji.**
   **Zalecenie:** nie w etapie 9. Studio go nie gra, a dokument nie ma dla niego kanału. Osobne zadanie po zmianie modelu w Studio.
6. **Ujemny `syncOffsetMs`.**
   **Zalecenie:** traktować jak 0, z logiem i podpowiedzią w Studio. Alternatywą jest opóźnienie obrazu, czyli kolejka klatek, której ADR-011 celowo nie miał. Krok K dodał taką kolejkę (do 250 ms), więc ujemną wartość dałoby się dziś obsłużyć. To osobna decyzja.
7. **Opóźnienie programu w dokumencie** (`programAudioDelayMs`).
   **Zalecenie:** nie teraz. Dobieranie obrazu do dźwięku (D13) i `syncOffsetMs` kanału wystarczą. Wrócić, jeśli pomiar w K pokaże różnice między komputerami.
8. **Windows bez loopbacku procesu.**
   **Zalecenie:** pozwolić na zwykły loopback i ostrzec raz w logu i w Studio, gdy odsłuch gra na domyślnym wyjściu. Podpowiedź: słuchawki na innym urządzeniu.
9. **Transport PCM.**
   **Zalecenie:** TCP na loopbacku. Nazwany potok tylko wtedy, gdy pomiar w E pokaże problem.
10. **Kompresor.**
    **Zalecenie:** port jądra Chromium z notą BSD-3, z limitem jednego dnia. Zapas: prosty kompresor zgodny w stanie ustalonym.
11. **Mikrofony otwarte przez cały czas wczytanego dokumentu.** Windows pokazuje wtedy ikonę „mikrofon w użyciu”, a Studio otwiera mikrofon dopiero po uzbrojeniu.
    **Zalecenie:** otwierać przy wczytaniu, bo „Na program” nie może czekać na mikrofon. Zamykać 10 s po usunięciu źródła albo dokumentu.
12. **Odsłuch w przeglądarce po kroku H (rozstrzygnięte przez operatora, krok H).** D16 z planu pierwotnego mówił „brak lustra mikrofonu w przeglądarce przy `audio_mix`”, ale lustro ma innych użytkowników (G1): nagranie lokalne, widmo `audioVisual`, dźwięki nakładek, dźwięk systemu i plików, a do kroków I i J także odsłuch tych źródeł.
    **Decyzja:** przeglądarka dalej otwiera mikrofon, miksuje, nagrywa i liczy widmo, a przy `audio_monitor` milknie tylko jej odsłuch, i to **per kanał**: kanał, którego źródło gra Bridge, nie ma wysyłki odsłuchowej w przeglądarce (`monitorInBrowser`), a pliki, dźwięk karty i nakładki grają z przeglądarki, dopóki Bridge ich nie przejmie. Opóźnienie odsłuchu z Bridge to 45-60 ms (H5). Cena: mikrofon pozostaje otwarty w dwóch procesach, co działa w trybie współdzielonym, a nie w wyłącznym. Szczegóły w H1.

## Zadania w Linearze

| Zadanie | Repo | Kroki | Zależy od |
| --- | --- | --- | --- |
| Kontrakt 1.6 i dokumenty etapu 9 | Bridge, Studio (typy) | A | — |
| Plan miksu z dokumentu | Bridge | B | A |
| DSP i złote liczby ze Studio, poprawka limitera | Bridge, Studio | C | B |
| Silnik miksu i kompensacja dryfu | Bridge | D | B |
| PCM do `ffmpeg` | Bridge | E | D |
| Mikrofony na Windows | Bridge | F | D |
| Mierniki i Studio w trybie połączonym | Bridge, Studio | G | D |
| Odsłuch | Bridge, Studio | H | F |
| Dźwięk systemu | Bridge, Studio | I | F |
| Pliki audio i dźwięki nakładek | Bridge, Studio | J | E |
| Synchronizacja A/V | Bridge | K | E, F |
| Kamień milowy | Bridge, Studio | M | A–K |

C idzie równolegle z D. G, H, I i J idą równolegle po F i E. Łącznie około 13 dni pracy jednej osoby. Ścieżka minimum na 18 grudnia jest w pytaniu 1.

16 grudnia 2026: System alertów usunięty ze Studio. Dźwięki globalne gra operator ręcznie. Studio nie zapisuje już `triggers`, `enabled`, `maxInstances`, `cooldownMs` ani `zoom`; stare projekty z tymi polami parsują się tak samo, a Bridge nie czytał żadnego z nich (poza zapamiętaniem `enabled`).
