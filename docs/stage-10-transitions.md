# Etap 10, część 1: przejścia między scenami

Rozpisanie punktu (b) etapu 10. Cel: Bridge płynnie przenika (`fade`) między scenami na Program Output według `project.transitions[]` i `scene.settings.defaultTransitionId`. Reszta typów przejść dalej jest cięciem, jak w odtwarzaczu Studio. Najpierw Windows.

## Stan wyjściowy

- **Dokument.** Format v4 ma `project.transitions[]` i `scene.settings.defaultTransitionId`. `bridge-project` czyta je (`transition.rs`), a nieznany identyfikator to ostrzeżenie. Fixtura: `tests/fixtures/studio/transitions.json`.
- **Studio.** Podgląd edytora gra tylko `fade` (`infrastructure/pixi/transition-playback.ts`). Interfejsu do wyboru przejścia nie ma, a `setSceneDefaultTransition` jest wołane tylko z fixtur.
- **Bridge.** `program.setScene` zawsze tnie (ADR-011, `contract.md`). Renderer rysuje jedną scenę na tik zegara Program.
- **Kontrakt 1.7.** Funkcji `scene_transitions` nie ma.

## Decyzje

### D1. Kiedy jest przenikanie

`program.setScene` się nie zmienia. Renderer zaczyna przenikanie, gdy scena Program zmienia się na inną scenę tego samego projektu, scena opuszczana jest jeszcze w dokumencie, a `defaultTransitionId` nowej sceny wskazuje `fade` ze skończonym czasem dłuższym niż jeden okres klatki. Wszystko inne to cięcie: brak przejścia, `cut`, `dissolve`, `slide`, `zoom`, nieznany typ, inny projekt, usunięta scena, pierwsza klatka po uśpieniu renderera.

### D2. Zatrzymana klatka

Obraz wychodzący to ostatnia klatka Program, skopiowana raz na GPU. Scena wchodząca jest rysowana na żywo. Każda klatka to `held·(1−p) + new·p`.

- To dokładne przenikanie, bez spadku jasności, który ma przenikanie w edytorze Studio (mnoży przezroczystości warstw bez izolowania scen).
- Koszt: jedna kopia tekstury i jeden prostokąt. Nie trzeba drugiego zestawu żywych źródeł, a ścieżka rysowania zwykłej klatki zostaje bez zmian.
- Ograniczenie: obraz wychodzący stoi w miejscu.

### D3. Czas

Postęp liczy się z numeru klatki zegara Program, nie z liczby narysowanych klatek, więc spóźniona klatka nie wydłuża przejścia. Klatka k po zmianie (k od 1) ma `p = krzywa(k·okres / czas)`. Pierwsza klatka z `p ≥ 1` jest rysowana zwykle i kończy przejście.

### D4. Krzywa

Port `fadeProgress` ze Studio: `linear`, `ease-in`, `ease-out`, `ease-in-out`. Brak albo nieznana krzywa to `linear`. `easing` jest ignorowane, jak w Studio. Czas jest ograniczony do 10 000 ms.

### D5. Dźwięk

Bez zmian. Miks idzie za sceną Program od komendy, z dotychczasowymi rampami 10 ms. `bridge-audio` nie jest ruszany.

### D6. Kontrakt 1.8

Funkcja `scene_transitions`, ogłaszana, gdy jest renderer. `ProgramView` się nie zmienia.

### D7. Studio

Jedna komenda ustawia przejście wejściowe sceny w jednym kroku historii. Interfejs to podmenu w menu kontekstowym sceny. Bez funkcji `scene_transitions` podmenu pokazuje uwagę, że ten Bridge tnie.

## Kroki

Bridge:

- [x] 0. Ten dokument.
- [x] 1. Kontrakt 1.8: `FEATURE_SCENE_TRANSITIONS`, wersja, przykłady, schemat, `contract.md`.
- [x] 2. `bridge-render/src/transition.rs`: czysta decyzja (`fade_progress`, `Mix`, `TransitionTracker`) z testami.
- [x] 3. Mieszanie na GPU: `FadeLayer`, `Gpu::submit_mixed`, testy pikseli.
- [x] 4. Pętla Program: tracker w `Loop`, `ProgramStats::transitions()`, testy.
- [x] 5. Utrata urządzenia w środku przejścia.
- [x] 6. Ogłoszenie funkcji w `main.rs`.
- [x] 7. Test e2e przez strumień (`bridge-encoder/tests/e2e.rs`, napisany, jeszcze niewykonany).
- [x] 7b. Przypadek `fade` w `tools/av-check.mjs`. Sprawdzony na Linuksie z własnym Bridge i MediaMTX; na Windows (AMF) jeszcze nie uruchomiony.
- [x] 8. Przykład `bridge-render/examples/transition.rs`.
- [x] 8b. Przepis `transition-win` w `justfile`. Wyniki w sekcji „Stan”.

Studio:

- [x] 9. Typy kontraktu 1.8 i `playsTransitions`.
- [x] 10. Komenda `setSceneEntryTransition` i podmenu „Przejście”.
- [x] 11. Dokumenty: `plan.md`, ADR-011, `architecture.md`, sekcja „Stan” tutaj.

## Stan (16 grudnia 2026)

Przejście `fade` działa na Windows (RX 9070 XT) od renderera po strumień i plik nagrania. Zostało obejrzenie go z operatorem.

| Pomiar | Wynik |
| --- | --- |
| `just transition-win 60 1080p 60` | 59 przejść po 29 klatek mieszanych, 0 spóźnionych klatek, błąd piksela 1, 99,97 % odstępów w granicach ±2 ms |
| `transition 30 1080p 30` | 29 przejść po 14 klatek mieszanych, 0 spóźnionych klatek, błąd piksela 1 |
| `just av-check-win fade` (AMF, MediaMTX) | wszystkie punkty przeszły; przy 60 kl./s każde przejście ma 29 klatek i 500 ms, a w dźwięku nie ma przerw |
| `just test-win`, `just e2e-rtmp` | bez błędów, test dźwięku z obrazem powtórzony osobno |

Uwagi:

- Pomiar `transition-win` działa w wersji `release`. W wersji `debug` program mierzący nie nadążał z porównywaniem pikseli i gubił klatki, które renderer narysował.
- Warunek „tyle samo uchwytów” był za ostry. Liczba waha się sama: 239 i 240 po 59 przejściach, 239 i 236 po 149. Limit to teraz 3 więcej, więc wyciek jednego uchwytu na przejście wychodzi po czterech przejściach.
- `publishes_program_audio_with_the_picture` padł raz, gdy komputer kompilował, a uruchomiony osobno przeszedł, razem z wersją 60 kl./s.

## Kamień milowy

Windows (RX 9070 XT, D3D12), bez dźwięku, mikrofonu i przechwytywania ekranu.

1. `just test` i `just test-win` na zielono, bez zmiany istniejącego testu i tolerancji.
2. `just transition-win 60 1080p 60`, 59 przejść:
   - 0 spóźnionych klatek;
   - każde przejście ma dokładnie 29 klatek mieszanych;
   - błąd piksela najwyżej 1 poziom na każdej klatce mieszanej;
   - co najmniej 99 % odstępów między klatkami w granicach ±2 ms od 16,67 ms;
   - pamięć prywatna na końcu w granicach 2 MB od wartości przy przejściu 5, uchwytów najwyżej 3 więcej.

   To samo przy 30 fps: 14 klatek mieszanych.
3. `just av-check-win fade`, 10 przejść po 500 ms przy 30 fps przez AMF i MediaMTX:
   - 12–16 klatek pośrednich w każdym;
   - luma nigdy nie spada o więcej niż 2 poziomy;
   - długość rampy 500 ± 67 ms;
   - `renderLateFrames`, `encoderSkippedFrames`, `filledMs` i `droppedMs` nie rosną;
   - RTMP zostaje `live`.
4. `just av-check-win` z domyślnymi przypadkami dalej przechodzi 24 z 24, ze średnimi synchronizacji w ±8 ms.

## Poza etapem

- Obie sceny żywe w czasie przejścia.
- `slide`, `zoom` i `dissolve`.
- Jawne cięcie w `program.setScene`.
- Przenikanie dźwięku dla kanałów związanych ze sceną.
- Edytor przejść w Studio.

## Otwarte pytania

1. **Zatrzymany obraz wychodzący.** Jak wygląda przy prawdziwych kamerach? Do oceny z operatorem.
2. **Dźwięk.** Czy kanały związane ze sceną mają przenikać razem z obrazem?
