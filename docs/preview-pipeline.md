# Podgląd źródeł w Studio

Program Output i podgląd edytora oglądają ten sam monitor przez jedną sesję `SourceManager`. Podgląd nie otwiera drugiej sesji Windows Graphics Capture i nie trzyma slotu tekstury, z której rysuje Program.

## Konsumenci

`SessionKey::Display { id, cursor }` jest kluczem sesji. Kursor jest wtopiony w klatkę, więc dwa różne ustawienia kursora nadal oznaczają dwie sesje. Podgląd woła `SourceManager::display_key` i dołącza do sesji, którą Program już otworzył dla tego monitora. Gdy Programu nie ma, otwiera jedną sesję z kursorem elementu na scenie programu albo z kursorem włączonym. Okno działa tak samo: klucz to `SessionKey::Window { id, title, cursor }`, a podgląd dołącza do sesji Programu przez `SourceManager::window_key`.

Subskrypcja jest uchwytem RAII. Ostatni konsument uruchamia odliczanie 10 s, tak jak dotychczas. Nowy konsument w tym czasie anuluje zamknięcie.

Każdy klient HTTP trzyma `PreviewLease`. Sesja bierze najszerszą szerokość i najwyższy FPS spośród lease. Pusty zbiór lease oznacza, że sesja nie przygotowuje obrazu podglądu. Program o tym nie wie.

## Ścieżka GPU

Gdy renderer udostępnia `GpuShare` i monitor jest na tej samej karcie:

1. Capture kopiuje klatkę WGC do współdzielonego slotu Direct3D 11, jak dla Programu.
2. Zanim zasygnalizuje fence programu, nagrywa przejście shaderem do małej tekstury (domyślnie 960 px szerokości, wysokość z proporcji). Trójkąt pełnoekranowy ma UV 0..1 na całym obrazie; shader bierze cztery próbki dwuliniowe w obrębie piksela wyjściowego, żeby text nie migotał.
3. Mały obraz trafia do tekstury staging. Fence podglądu mówi, kiedy kopia się skończyła.
4. Staging jest mapowany dopiero, gdy fence już doszedł: przy następnej klatce albo przez wątek `preview-flush`, który co 4 ms zagląda bez czekania (nieruchomy ekran nie daje kolejnych klatek, a ostatni obraz nie może czekać na następną zmianę). Gdy kopia jeszcze trwa, nowy resize jest pomijany (`skippedReadbacks`). Wątek capture nie czeka na GPU.
5. Do klientów idzie JPEG tej małej klatki. Pełna klatka nie jest czytana do pamięci.

Program czeka na swój fence, a ten jest sygnalizowany po nagraniu resize, więc nie czyta tekstury w trakcie zapisu. Sam odczyt małego obrazu dzieje się później i nie przedłuża slotu.

## Po resecie GPU

Renderer buduje się od nowa na nowym urządzeniu. Sesje ekranu i okna zamykają się i otwierają ponownie z nowym `GpuShare`, a ścieżka (`gpu` albo `cpu`) jest wybierana od nowa. Do czasu nowego urządzenia renderera sesja się nie otwiera (`device_lost`). Program trzyma ostatnią klatkę.

## Ścieżka CPU

Gdy współdzielenia nie ma (inny adapter, brak Direct3D 12, flaga, Linux), sesja publikuje klatkę w pamięci jak dotychczas. Podgląd pomniejsza ją na CPU w wątku blokującym serwera HTTP, nie w wątku capture, żeby skalowanie 4K nie opóźniało Programu. Stary mały obraz z GPU nigdy nie zastępuje nowszych klatek z pamięci.

Gdy shader podglądu się nie skompiluje albo import się nie uda, podgląd przechodzi na pełny odczyt ograniczony do swojego FPS. Program zostaje na współdzielonej teksturze. `runtime.stats.previews.capturePath` mówi `gpu` albo `cpu`.

## Transport

Zostaje `GET /sources/{sourceId}.mjpeg`. JPEG jest kodowany poza wątkiem Programu. Klienci o tym samym numerze klatki i szerokości dostają jeden wynik kodowania. Strumień nie powtarza klatki, żeby podbić FPS.

Nagłówki części:

- `X-Moonbase-Seq`
- `X-Moonbase-Captured-Ns` — czas ujęcia na `MediaClock`
- `X-Moonbase-Ready-Ns` — czas gotowości małego obrazu na tym samym zegarze
- `X-Moonbase-Path` — `gpu` albo `cpu`

Studio liczy wiek klatki jako `(ready − captured)` plus czas od otrzymania bajtów do wgrania tekstury.

### Surowe RGBA

`GET /sources/{sourceId}.rgba` to ten sam strumień, ale część to mały obraz prosto z odczytu GPU: `application/x-moonbase-rgba`, ciasne wiersze RGBA, rozmiar w `X-Moonbase-Width/Height`. Bridge nic nie koduje (piksele przechodzą do części bez kopii), Studio nic nie dekoduje: bufor trafia do `BufferImageSource` PixiJS (`rgba8unorm`) i jest wgrywany na GPU przy rysowaniu. 960×540 to ok. 2 MB na klatkę, przy 60 FPS ok. 125 MB/s, co na loopbacku nie jest problemem, ale przez sieć już tak.

W Studio ustawienie **Transport podglądu** (na tym komputerze, w `localStorage`): Auto (surowe dla Bridge pod `localhost`/`127.x`/`::1`, inaczej JPEG), Surowe RGBA albo JPEG. Starszy Bridge odpowiada na `.rgba` kodem 404 i odbiornik od razu przechodzi na `.mjpeg`; odczyt w ustawieniach to pokazuje. Odbiornik składa części przyrostowo (`MultipartReader`): treść części jest zapisywana raz do bufora o długości `Content-Length`, bez sklejania całego bufora przy każdym kawałku.

## Studio

Dekoder czyta strumień przez `fetch`, składa części i woła `createImageBitmap`. W kolejce czeka co najwyżej jedna część: nowsza zastępuje starszą. Tekstura Pixi jest aktualizowana w miejscu, gdy rozmiar się nie zmienia. `requestAnimationFrame` tylko rysuje gotową klatkę. Odbiór i dekodowanie od niego nie zależą.

Każde źródło, które Bridge umie pokazać, ma swój podgląd, ale strumień czytają tylko te, których element widać na kanwie aktywnej sceny. Naraz najwyżej 8 (`--max-previews`), od największej widocznej powierzchni. Element w grupie liczy się zawsze. Wybór jest czystą funkcją w `application/bridge-preview-demand.ts`.

Gdy karta jest w tle albo układ monitora chowa edytor, podglądy pauzują. Lokalne nagrywanie je podtrzymuje. Pauza przerywa `fetch`, więc Bridge zwalnia miejsce przy następnym zapisie. Ostatnia klatka i tekstura Pixi zostają, więc po powrocie nie ma mrugnięcia.

Ponowienia liczy `application/bridge-preview-retry.ts`:

- strumień, który pokazał obraz i się skończył: po 0,5 s;
- `503`: tyle, ile mówi `Retry-After` (sekundy albo data, najwyżej 30 s), bez nagłówka 1 s, plus do 0,5 s losowo;
- `404` i strumień bez obrazu: 1, 2, 5, potem co 10 s;
- inna odmowa, np. `403`: 10 s.

`404` na `.rgba` daje od razu próbę `.mjpeg`. Dopiero obraz z `.mjpeg` znaczy starszy Bridge bez surowego strumienia. `404` na obu to brak źródła, a następna próba znów prosi o `.rgba`. Dopóki nie ma obrazu, element na kanwie mówi, na co czeka.

Kamera w trybie połączonym ma ten sam podgląd. Studio nie otwiera jej wtedy w przeglądarce. Lustro elementu robi Pixi. Bez Bridge ekran dalej idzie przez `getDisplayMedia` i element `<video>`. Podłączenie Bridge nie zatrzymuje tego strumienia. Odłączenie zamyka tylko podgląd z Bridge.

## Tempo

Klatki przychodzą w rytmie ekranu, nie podglądu. Test „minął pełny interwał od poprzedniej” odrzucał co drugą klatkę, gdy oba zegary miały ten sam FPS (podgląd 30 ze źródła 30 dawał 15). Resize na GPU, pełny odczyt awaryjny i wysyłka MJPEG używają stałego harmonogramu slotów: klatka do ćwierć interwału wcześniej zajmuje slot, a po długiej przerwie harmonogram startuje od nowa zamiast wysłać serię. Średnia to żądany FPS albo FPS źródła, gdy jest niższy.

## Ustawienia

W Studio są trzy zegary:

- **Program Output** (30/60) — renderer Bridge, nagrywanie i stream.
- **Podgląd źródeł** (Auto/15/30/60) — FPS ekranów i kamer w kreatorze; idzie jako `fps` w żądaniu MJPEG. Auto daje 30 (15 przy programie poniżej 23 fps). Ręczny wybór ma pierwszeństwo. Bez Bridge przechwytywanie przeglądarki (`getDisplayMedia`, kamery) dostaje max(podgląd, program), najwyżej 60.
- **Kreator** (60/120/144) — jak często odświeża się płótno edytora na tym komputerze.

`settings.capture.frameRate` zostaje w formacie projektu dla zgodności, ale Studio go już nie pokazuje ani nie używa; Bridge nigdy go nie czytał. Bridge nie dubluje klatek, gdy źródło jest wolniejsze niż prośba.

## Pomiary

`runtime.stats.previews` dodaje `gpuResizeMs`, `readbackMs`, `skippedReadbacks`, `previewHeight` i `capturePath`. `encodeMs` jest czasem JPEG, nie czasem pomniejszania. Studio w odczycie pokazuje FPS zdekodowanych klatek, wiek i rozdzielczość.

Czas GPU jest różnicą znaczników czasu Direct3D wokół resize. Czas readbacku jest czasem `Map` i kopii wierszy już po sygnale fence.
