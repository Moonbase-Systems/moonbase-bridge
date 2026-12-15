# Etap 9: Miks programu

Rozpisanie etapu 9 z [plan.md](./plan.md) (STU-29). Cel: Bridge sam miksuje dźwięk programu według dokumentu i wysyła go do `ffmpeg` razem z obrazem, zamiast `anullsrc`. Kanały mają głośność, mute i balans jak w mikserze Studio. Efekty (EQ, filtr górnoprzepustowy, kompresor, bramka, limiter) brzmią take samo jak w Studio. Studio w trybie połączonym pokazuje mierniki z Bridge, a odsłuch gra Bridge. Utrata mikrofonu nie zatrzymuje obrazu ani RTMP. Najpierw Windows. Linux idzie na sam koniec, razem z [linux-plan.md](./linux-plan.md).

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

Stan `moonbase-studio-web` na `feature/program-audio` z 14 grudnia 2026. Bridge ma brzmieć take samo. Każda liczba niżej pochodzi z kodu Studio albo ze specyfikacji Web Audio, którą Studio wykonuje.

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
- Wyzwalacze, limity instancji, cooldown, kolejka i polityka zmiany sceny są w Studio (`application/overlay-playback-session.ts`). Port do silnika to `OverlayAudioPort` (`overlay-playback-session.ts:36-42`): `loadBuffer`, `start`, `stop`, `setGain`, `retain`.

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
  - dekoder plików audio przez `ffmpeg` (D7), take jak `VideoSessions` opakowuje sesje systemu;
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
- Do `ffmpeg` idzie 48 kHz stereo. `ffmpeg` przelicza na `settings.audio.sampleRate` i `channels` (`-ar`, `-ac` już są w `args.rs:140-143`). Mikser nie startuje więc od nowa przy zmianie tych pól. Zmiana w trakcie transmisji i take czeka do `stream.stop`, bo ustawienia strumienia są zamrożone.
- Studio też liczy w częstotliwości urządzenia, zwykle 48 kHz. Złote liczby (D9) są liczone w 48 kHz.

### D3. Zegar i dryf

- **Zegar główny to `MediaClock` (QPC).** Na nim stoją pisarz klatek (tokio `Instant` na Windows to QPC), znaczniki WASAPI (`GetBuffer` oddaje pozycję QPC) i znaczniki klatek WGC.
- **Mikser liczy, ile bloków należy się do teraz.** Wątek budzi się co około 10 ms. Robi tyle bloków, ile wynika z `(now − start)·48000/480`. Spóźnione wybudzenie nie zmienia liczby próbek, tylko chwilę ich powstania. Wątek ma priorytet MMCSS „Pro Audio” (`AvSetMmThreadCharacteristicsW`).
- **Dryf urządzeń.**
  - Zegar karty dźwiękowej różni się od QPC o ±50–200 ppm. Przy 100 ppm to 360 ms na godzinę.
  - Każde źródło ma pierścień z docelowym zapasem 30 ms.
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

**Wybór: `windows` wprost**, take jak `IMFSourceReader` zamiast `nokhwa` w etapie 8. ADR-002 dostaje nowy wiersz: „Audio I/O: `windows` (WASAPI) / `pipewire`”.

- **Otwarcie.**
  1. `IMMDeviceEnumerator::GetDevice(endpoint)`, potem `Activate::<IAudioClient>`.
  2. `GetMixFormat`.
  3. `Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 20 ms)`.
  4. `SetEventHandle`, `GetService::<IAudioCaptureClient>`.
- **Wątek urządzenia** z MMCSS czeka na zdarzenie (najwyżej 100 ms). W pętli robi `GetNextPacketSize` → `GetBuffer`, kopiuje do pierścienia, a znacznik QPC przelicza na `MediaClock`. Flagi:
  - `SILENT`: zera;
  - `DATA_DISCONTINUITY`: licznik i ponowne ustawienie zapasu;
  - `TIMESTAMP_ERROR`: pakiet bez znacznika.
- **Kanały urządzenia.** Mono zostaje mono, stereo zostaje stereo, take jak w Studio. Więcej niż 2 kanały: pierwsze dwa i ostrzeżenie w logu raz.
- **Błędy** (mapowane z HRESULT, test mapowania jako czysta funkcja):
  - `E_NOTFOUND` z `GetDevice`, urządzenie nieaktywne albo `AUDCLNT_E_DEVICE_INVALIDATED` w trakcie: `device_lost`;
  - `AUDCLNT_E_DEVICE_IN_USE` (inny program w trybie wyłącznym): `device_busy`;
  - `E_ACCESSDENIED` przy `Activate` (Ustawienia → Prywatność → Mikrofon → aplikacje klasyczne): `permission_denied`;
  - inne: `device_lost` z HRESULT w `message`.
- **Ponowne próby** co 2 s (`RETRY`), take jak kamera. Wyjęty mikrofon USB wraca pod tym samym identyfikatorem punktu końcowego i sesja otwiera się sama.
- Identyfikator przeglądarki zostaje w dokumencie, gdy mikrofon wybrano w Standalone i nie było dopasowania (krok F etapu 8). Bridge zgłasza wtedy `device_lost`, take jak przy kamerze.
- Zgoda na mikrofon, take jak na kamerę, zależy od ścieżki programu. `just run-win` już kopiuje `.exe` do `%LOCALAPPDATA%` (krok E etapu 8).

### D5. Sesje audio i odbiorcy

- Klucz sesji to `AudioKey`. Dwa źródła z tym samym `deviceId` czytają jedną sesję. Mikser czyta każdą sesję raz na blok i rozdaje próbki źródłom.
- **Otwarte są wszystkie źródła z kanałów wczytanego dokumentu, nie tylko te, które grają w scenie programu.** Mierniki w Studio pokazują każdy kanał (miernik jest przed wysyłkami), a otwieranie mikrofonu przy „Na program” dawałoby przerwę. Kanał spoza sceny jest cichy przez trasowanie (D8).
- Zamknięcie: 10 s po zniknięciu źródła z dokumentu albo po zamknięciu dokumentu, take jak w etapie 8.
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
- **Dźwięk pojedynczej aplikacji:** document nie ma takiego źródła, Studio też nie. Loopback procesu w trybie włączenia to ten sam kod, więc to później tanie. Idzie do „Poza etapem”.

### D7. Pliki audio, wideo i animacje, dźwięki nakładek

- **Źródło `audio` z `assetId`.** `ffmpeg` dekoduje plik z cache (`-stream_loop -1 -i … -vn -f f32le -ar 48000 -ac 2 pipe:1`) w tempie miksera. Gra w pętli od wczytania dokumentu, jak `<audio loop>` w Studio po uzbrojeniu. Błędy jak przy wideo: brak pliku `asset_missing`, zły plik `decode_failed`, brak `ffmpeg` `unsupported`. Po 2 s Bridge otwiera dekoder ponownie.
- **Dźwięk wideo i animacji nie wchodzi do miksu w etapie 9.** Studio go nie gra (wideo jest wyciszone), a document nie ma kanału na dźwięk wideo: tylko źródła `audio` wchodzą do kanałów. Bridge zostawia `-an`. Dołożenie tego to zmiana dokumentu w Studio (kanał dla źródła wideo) i osobne zadanie (pytanie 5).
- **Dźwięki nakładek.**
  - Wyzwalacze, kolejki, limity i cooldown zostają w Studio (`OverlayPlaybackController`). Bridge gra głosy na komendy z D15.
  - W trybie połączonym Studio dostaje adapter portu `OverlayAudioPort`, który wysyła komendy zamiast grać w WebAudio. Bridge zgłasza koniec głosu zdarzeniem.
  - Pliki nakładek już są w cache Bridge, bo Studio wysyła wszystkie assety z `sha256` (`application/bridge-asset-upload.ts:30-45`).
  - Bridge dekoduje plik raz do pamięci (f32 48 kHz) i trzyma go w cache w pamięci do 256 MB (LRU).
  - Głos: gain `dbToGain(volumeDb)` z rampą 20 ms przy zmianie, `playbackRate` przez interpolację, `loop`, `startTimeSec` i `endTimeSec` jak w `overlay-voice.ts`. Wchodzi na szynę nakładek (D8).
  - Alerty z adresu `https` (`playUrl`) w etapie 9 nie grają w Bridge.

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
- Nieznany typ efektu: pominięty, ostrzeżenie w logu raz. Nieznane `monitoring`: take, jak `off`.
- **Odsłuch** to suma wysyłek odsłuchowych kanałów i szyny nakładek, bez efektów mastera.

### D9. DSP: własny kod, zgodny z Web Audio

ADR-002 już to rozstrzyga: `fundsp` odpadł. Bridge ma własny kod, mały i testowany na buforach.

- **Biquad** w f64 (stan i współczynniki), postać Direct Form I. Wzory z „Spisu”, w tym Q w dB dla górnoprzepustowego i shelfy bez Q. Bridge kopiuje zachowanie Web Audio, a nie poprawia go (pytanie 3).
- **Bramka** to port workleta 1:1, z `hold` jako liczbą próbek bez zaokrąglania (take gra worklet; `stepGate` w TS zaokrągla).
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

- Mikser liczy miernik take jak `AnalyserNode` i `measureTimeDomain`: sygnał za mute, zmiksowany do mono `(L+R)/2`. RMS z ostatnich 2048 próbek. Szczyt to maksimum od poprzedniego wysłania, żeby krótki szczyt między wysłaniami nie zginął. Wynik w dB z podłogą −60.
- Dochodzą redukcja każdego kompresora (dB) i master oraz szyna nakładek.
- Zdarzenie `audio.levels` (D15) idzie 15 razy na sekundę, gdy wczytany jest document i jest co najmniej jedno gniazdo po `hello`.
- **Wysyłka stratna.** Kolejka gniazda ma 64 ramki, a pełna kolejka zamyka gniazdo (`publisher.rs:14`). Przy 15 Hz karta z zajętym wątkiem zapełniłaby ją w 4 s. `Publisher::publish_lossy` wstawia ramkę tylko wtedy, gdy w kolejce gniazda jest wolna co najmniej połowa miejsc (`Sender::capacity()`). W przeciwnym razie pomija ją bez oznaczania gniazda jako opóźnione. Ważne zdarzenia (`rtmp.state`, `source.error`) zawsze mają miejsce.
- Balistyka (zbocza RMS, trzymanie szczytu) zostaje w Studio, przeniesiona do `application/` jako czysta funkcja wspólna dla obu trybów.

### D11. Odsłuch przez Bridge

- Wyjście to `settings.audio.monitorDeviceId`, a bez pola domyślne wyjście systemu, śledzone przez listę urządzeń. `bridge-project` dostaje pole w kroku A, bez zmiany `formatVersion`.
- WASAPI do odtwarzania, tryb współdzielony sterowany zdarzeniami, MMCSS, pierścień z kompensacją dryfu (D3). Docelowe opóźnienie odsłuchu to około 40 ms: blok miksera, zapas 20 ms i okres urządzenia.
- Odsłuch **nie** jest opóźniany dla synchronizacji z obrazem (D13). Operator słyszy na żywo.
- Utrata wyjścia: ponowna próba co 2 s, log i brak `source.error`, bo odsłuch nie jest źródłem. Program i RTMP grają dalej. Zmiana urządzenia w dokumencie przełącza odsłuch w trakcie.
- W trybie połączonym Studio nie gra odsłuchu w przeglądarce (D16).

### D12. PCM do `ffmpeg`: drugie wejście przez gniazdo TCP na loopbacku

Kandydaci:

| Droga | Za | Przeciw |
| --- | --- | --- |
| Drugi deskryptor (`pipe:3`) | proste na Linuksie | na Windows `std::process` nie przekazuje dodatkowych uchwytów, a `ffmpeg` nie wie, który to |
| Nazwany potok (`\\.\pipe\…`) | bez portu, `tokio::net::windows::named_pipe` | inny kod na Linuksie (FIFO), trudniej podmienić w atrapie |
| Jeden strumień na stdin (NUT) | jeden potok, jawne znaczniki | własny muxer kontenera (CRC, varinty) przed terminem |
| **TCP na `127.0.0.1`** | jeden kod dla Windows i Linuksa, atrapa `ffmpeg` łatwo się łączy, `tokio::net` | jeden port więcej na loopbacku |

**Wybór: TCP.**

- Bridge słucha na `127.0.0.1:0`, a `ffmpeg` łączy się jako klient: `-thread_queue_size 1024 -probesize 32 -f f32le -ar 48000 -ac 2 -i tcp://127.0.0.1:{port}`. To zastępuje `-re -f lavfi -i anullsrc` w `args.rs:108-113`. Wejście obrazu też dostaje `-thread_queue_size 1024`.
- Bridge przyjmuje dokładnie jedno połączenie, w ciągu 5 s od startu procesu (dłużej to `spawn_failed`), i zamyka gniazdo nasłuchujące. `TCP_NODELAY`.
- Nasłuch na loopbacku nie wywołuje zapory Windows, take jak port 9473.
- Nazwany potok zostaje zapasem, gdy pomiar w kroku E pokaże problem.

**Pisarz.** `FrameWriter` (`process.rs:296`) dostaje subskrypcję `PcmBus` i gniazdo.

- Na tik `n` liczba próbek to `s(n+1) − s(n)`, gdzie `s(n) = ⌊n·48000·den/num⌋` z ułamka `Rate`. Przy 29,97 obraz i dźwięk nie rozjeżdżają się ani o próbkę.
- **Najpierw dźwięk, potem obraz.** Paczka dźwięku jest mała (12,8 KB na tik przy 30 kl./s), a `ffmpeg` ma od wersji 7 osobny wątek na każde wejście, więc dźwięk nigdy nie czeka za obrazem.
- **Znaczniki.** `ffmpeg` liczy czas obrazu z numeru klatki, a dźwięku z liczby próbek. Oba wejścia zaczynają od 0, a pisarz trzyma je w kroku, więc są zgodne z założenia.
- **Pominięty tik** (`ffmpeg` nie nadąża) pomija też jego dźwięk. Synchronizacja zostaje, a przerwa słyszalna jest tylko tam, gdzie i take widać zacięcie.
- **Przed `live`** zegar przesuwa się dla obu naraz (`process.rs:343-348`).
- **Brak próbek w `PcmBus`** (mikser się spóźnił albo nie działa): pisarz dopełnia ciszą i liczy `audioFilledMs`. RTMP nigdy nie stoi z powodu dźwięku.
- **Za dużo próbek** (powyżej docelowego zapasu z D13 plus 2 bloki): nadmiar jest wyrzucany i liczony.
- **Zatrzymanie:** zamknięcie gniazda razem ze stdin.
- `--test-pattern` zostaje przy `sine`.

### D13. Synchronizacja obrazu z dźwiękiem

- Obraz w strumieniu jest starszy od chwili tiku o dwa tiki odczytu (`RING = 3`) i o czas przechwycenia źródła. Dźwięk mikrofonu jest starszy o około 20–40 ms (okres WASAPI i zapas).
- **Opóźnienie programu.** `PcmBus` dla enkodera trzyma docelowy zapas `D = 2·okres klatki − opóźnienie toru audio`, czyli około 30–50 ms przy 30 kl./s, najmniej 2 bloki. Ten sam zapas wchłania drgania między blokami 10 ms a tikami 33 ms.
- **`syncOffsetMs` kanału** jest stosowany: dodatnia wartość to linia opóźniająca kanału (przydzielona na 1 s). Ujemna oznacza „dźwięk wcześniej”. Tego nie da się zrobić bez opóźnienia obrazu, więc Bridge przyjmuje 0 i loguje raz (pytanie 6). Opóźnienie dotyczy tylko programu, nie odsłuchu.
- Stała zostaje sprawdzona pomiarem w kroku K: klaśnięcie przed kamerą i mikrofonem, nagranie z RTMP, przesunięcie klatka po klatce. Cel to |Δ| < 1 klatki.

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
- `contract.md`: now sekcje, a `Device` audio bez zmian.

### D16. Studio w trybie połączonym

Przy `audio_mix` i gotowej sesji:

- Studio **nie otwiera mikrofonów** w przeglądarce. Lustro z kroku F znika (`useStudioAudioDevices.ts:245-266`). Stan mikrofonu bierze z `source.error` i `source.recovered`.
- `levels` (`useStudioAudioEngine.ts`) karmi `audio.levels` z Bridge przez czystą funkcję w `application/` z balistyką. Komponenty mierników się nie zmieniają (`ScenePreviewFrame.vue:284-307`, `InspectorAudioChain.vue:321`).
- Odsłuch w przeglądarce milczy. Wybór wyjścia zapisuje `monitorDeviceId` (już działa od kroku F), a gra Bridge.
- Dźwięki nakładek idą przez adapter `OverlayAudioPort` do Bridge (D7). `loadBuffer` nie dekoduje w przeglądarce, tylko sprawdza, że asset ma `sha256`.
- „Dźwięk systemowy” (`OverlaySoundList.vue:200-224`) przy `system_audio` dodaje źródło `system` bez `getDisplayMedia`.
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
- **C10. Opóźnienie łańcucha.** Kompresor dodaje 6 ms, a limiter do 20 ms (lookahead), więc dźwięk jest później niż obraz. Krok K musi mierzyć przesunięcie z włączonymi efektami.
- **C11. Zmiana kształtu filtra EQ to zmiana łańcucha.** Studio przełącza `type` na żywym węźle, co może kliknąć. W Bridge inny kształt filtra to inny rodzaj efektu, więc łańcuch przenika 20 ms, a zmiana częstotliwości, wzmocnienia i Q nie.
- **C12. Licencja BSD-3, punkt 2.** Nagłówek `effects/compressor.rs` zawiera pełną notę, co wystarcza dla źródeł. Dla binarnych wydań nota musi trafić też do materiałów, które z nimi idą, a w repozytorium nie ma jeszcze pliku z notami. To zadanie pakowania, do zrobienia przed pierwszym wydaniem.
- **C13. Test „dodanie kompresora nie robi skoku panoramy” sprawdza pierwsze 280 próbek, nie cały blok.** Nowy kompresor ma pustą linię opóźniającą 6 ms, więc przez 288 próbek jego wyjście to cisza, a potem nagle sygnał. W przenikaniu 20 ms ten skok ma wagę około 0,3 i wynosi mniej więcej 0,15 przy sygnale 0,5. Chrome i Studio robią to samo, a Bridge kopiuje kompresor 1:1, więc zostaje. Skok panoramy, którego dotyczył test, jest sprawdzony na próbkach przed nim.
- **C14. Drobne różnice w kodzie.** `ReductionCell` i `upmix` leżą w `effects/compressor.rs`, nie w `effects/mod.rs`. Wielomian zwolnienia liczy się z `y1…y4` jak w Chromium, a nie jako suma współczynników razy `release_frames`: te same liczby. Przy kompresorze stan kopiuje `Run::copy_from`, bo `clone_from` z derive alokuje pierścień. Pierścień limitera zapisuje mono po obu stronach, więc przejście mono→stereo nie wymaga kopii. `db(0)` to −1000, jak w Chromium.

### D. Silnik miksu (1,5 dnia)

- [x] Wątek miksera: blok 10 ms, liczenie należnych bloków z `MediaClock`, MMCSS na Windows (D3). MMCSS to na razie punkt zaczepienia `pro_audio_thread()`, który nic nie robi. Krok F go wypełnia.
- [x] `AudioKey`, `AudioLive`, menedżer sesji audio w `bridge-platform` (D1, D5). Atrapa sesji: sinus, cisza, przerwa, dryf.
- [x] Kompensator dryfu: pierścień, regulator PI, `rubato` asynchroniczny. `just deny` po dodaniu przechodzi bez wyjątków.
- [x] `PcmBus` z subskrypcją. Nie budzi miksera: mikser działa zawsze (sesje są otwarte, a mierniki i odsłuch potrzebują miksu), a pisarz kroku E czyta magistralę na własnym ticku. Zapas docelowy z D13 (`program_reserve_frames`).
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
- [x] Test e2e w WSL (`publishes_program_audio_with_the_picture`, prawdziwy `ffmpeg`, lavapipe): dwa błyski w obrazie i dwa tony w tych samych chwilach `MediaClock`. `ffprobe` widzi AAC, 48 kHz, 2 kanały. Dźwięk jest 22 ms i 12 ms za obrazem. Granice testu to 100 ms i 50 ms. Cel < 1 klatki zostaje przy kroku K.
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
- **E7. Test e2e „przesunięcie < 1 klatki” jest nierealny w WSL.** Renderer podejmuje zmianę sceny w następnym ticku (0–33 ms), odczyt ma 3 bufory (2 tiki), pisarz ma fazę (0–33 ms), blok ma 10 ms, kompensator dokłada 10 ms po przerwie, a AAC dodaje 1024 próbki (21 ms). Test ma granice 100 ms i 50 ms i drukuje oba przesunięcia jako punkt wyjścia dla kroku K.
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
  - Zostało: fader, pan i mute na słuch, wyjęcie mikrofonu w `live` i jego powrót. Solo czeka na krok H.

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

- [ ] Bridge: `audio.levels` 15 Hz, `Publisher::publish_lossy` (D10). Test: gniazdo, które nie czyta, nie zostaje zamknięte z powodu mierników, a `rtmp.state` dochodzi.
- [ ] Studio: `levels` z Bridge przy `audio_mix`, balistyka przeniesiona z `audio-engine.ts:603-615` do `application/`, bez lustra mikrofonu w przeglądarce (D16). Testy w `application/`.
- [ ] Studio: redukcja kompresora i napisy o mikrofonie z `source.error`.

### H. Odsłuch (0,75 dnia, po F)

- [ ] WASAPI do odtwarzania na `monitorDeviceId` albo domyślnym wyjściu, kompensator dryfu, zmiana urządzenia w trakcie, utrata bez wpływu na program (D11).
- [ ] Studio: przy `audio_monitor` przeglądarka nie gra odsłuchu.

### I. Dźwięk systemu (0,75 dnia, po F)

- [ ] Loopback procesu z wykluczeniem drzewa Bridge, zapas na zwykły loopback (D6). Cisza bez pakietów to nie błąd.
- [ ] `moonbase:browser-tab`: `unsupported` raz.
- [ ] Studio: „Dźwięk systemowy” bez `getDisplayMedia` przy `system_audio`.

### J. Pliki audio i dźwięki nakładek (1,5 dnia, po E)

- [ ] `bridge-encoder`: dekoder plików audio jako sesja `AudioKey::File` (D7), pętla, błędy jak przy wideo.
- [ ] Głosy nakładek: cache w pamięci, rampy 20 ms, `playbackRate`, pętla między `startTimeSec` i `endTimeSec`, szyna nakładek. Komendy i `overlay.voice.ended` (D15).
- [ ] Studio: adapter `OverlayAudioPort` przy `overlay_sounds`. Testy adaptera i komend.

### K. Synchronizacja A/V i `syncOffsetMs` (0,5 dnia, po E i F)

- [ ] Zapas programu `D` z D13, linia opóźniająca kanału dla dodatniego `syncOffsetMs`, ujemny jako 0 z logiem.
- [ ] Pomiar klaśnięciem na Windows (kamera i mikrofon). Wynik i ewentualna korekta stałej w tym dokumencie.

### M. Kamień milowy i domknięcie (1 dzień)

- [ ] Sprawdzenie na Windows według listy niżej.
- [ ] `plan.md`: punkty etapu 9 odhaczone, sekcja „Stan” w tym dokumencie.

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
9. Dźwięk nakładki z listy i z wyzwalacza: słychać w VLC i w odsłuchu według `monitoring` szyny. Limit instancji działa jak w Standalone.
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

- Dźwięk wideo i animacji (D7, pytanie 5). Wymaga zmiany dokumentu w Studio.
- Dźwięk pojedynczej aplikacji (loopback procesu w trybie włączenia) (D6).
- Źródło `browser` i jego dźwięk karty (`moonbase:browser-tab`), razem z silnikiem stron (plan.md, punkt 10).
- Alerty nakładek z adresu `https` (`playUrl`) w Bridge.
- Mikrofon kamery (`CameraSource.settings.audioInputDeviceId`): Studio nie ma do niego interfejsu.
- Element `audioVisual` (widmo) rysowany na Program Output. Dane miksu będą w `bridge-audio`, ale rysowanie to praca w `bridge-render`.
- Wspólny menedżer sesji dla obrazu i dźwięku (D1).
- Ujemny `syncOffsetMs` i ręczne opóźnienie programu w dokumencie (pytania 6 i 7).
- WASAPI w trybie wyłącznym i niskie okresy (`IAudioClient3`).
- Linux: PipeWire (D17), razem z krokiem H etapu 8.
- macOS.

## Otwarte pytania

Operator przyjął wszystkie zalecenia 14 grudnia 2026. Kolejność pracy: ścieżka minimum A, B, D, E, F, potem biquady i bramka z C, jeśli zostanie czas, potem G, reszta C, H, I, J, K. Poprawka limitera w Studio idzie od razu.

1. **Termin.** Kroki A–M to około 13 dni pracy. Do 18 grudnia zostało 5 dni roboczych (14–18 grudnia). Poprzednie etapy trwały dłużej niż plan.
   **Zalecenie:** na 18 grudnia ścieżka minimum A, B, D, E, F (około 5,25 dnia): mikrofon w strumieniu z gainami, panoramą, mute, solo, trasowaniem i ciszą przy braku dźwięku. Z kroku C tylko biquady i bramka (tanie, około 0,5 dnia), jeśli zostanie czas. Efekty spoza minimum są do tego czasu pomijane z logiem, a Studio w trybie połączonym ostrzega, że łańcuch nie gra. Potem G, reszta C, H, I, J, K.
2. **Błąd limitera w Studio** (`1 + g`).
   **Zalecenie:** poprawić w Studio od razu (jedna linia i test). Bridge robi limiter poprawnie.
3. **Q filtra górnoprzepustowego w dB** (zachowanie Web Audio, garb przy domyślnym 0,707).
   **Zalecenie:** Bridge kopiuje Web Audio, żeby brzmiało take samo. Poprawka w obu miejscach razem, później.
4. **Scena do trasowania.**
   **Zalecenie:** Program w Bridge. Studio w Standalone dalej bierze scenę edytora, bo tam nagrywa kanwę edytora.
5. **Dźwięk wideo i animacji.**
   **Zalecenie:** nie w etapie 9. Studio go nie gra, a document nie ma dla niego kanału. Osobne zadanie po zmianie modelu w Studio.
6. **Ujemny `syncOffsetMs`.**
   **Zalecenie:** traktować jak 0, z logiem i podpowiedzią w Studio. Alternatywą jest opóźnienie obrazu, czyli kolejka klatek, której ADR-011 celowo nie ma.
7. **Opóźnienie programu w dokumencie** (`programAudioDelayMs`).
   **Zalecenie:** nie teraz. Stałe `D` (D13) i `syncOffsetMs` kanału wystarczą. Wrócić, jeśli pomiar w K pokaże różnice między komputerami.
8. **Windows bez loopbacku procesu.**
   **Zalecenie:** pozwolić na zwykły loopback i ostrzec raz w logu i w Studio, gdy odsłuch gra na domyślnym wyjściu. Podpowiedź: słuchawki na innym urządzeniu.
9. **Transport PCM.**
   **Zalecenie:** TCP na loopbacku. Nazwany potok tylko wtedy, gdy pomiar w E pokaże problem.
10. **Kompresor.**
    **Zalecenie:** port jądra Chromium z notą BSD-3, z limitem jednego dnia. Zapas: prosty kompresor zgodny w stanie ustalonym.
11. **Mikrofony otwarte przez cały czas wczytanego dokumentu.** Windows pokazuje wtedy ikonę „mikrofon w użyciu”, a Studio otwiera mikrofon dopiero po uzbrojeniu.
    **Zalecenie:** otwierać przy wczytaniu, bo „Na program” nie może czekać na mikrofon. Zamykać 10 s po usunięciu źródła albo dokumentu.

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
