# Состояние реализации

Этот файл отражает проверяемый результат, а не список обещанных возможностей.

| Этап | Результат | Статус |
| --- | --- | --- |
| 1. Репозиторий | Workspace Rust 2024, lint policy, gitignore, CI Linux/Windows | Опубликован коммит f2d8c15; CI Linux и Windows прошёл |
| 2. Графика | winit + wgpu, CEF OSR, FrameLease, DMA-BUF/Vulkan и DXGI/DX12 consumer | Этап закрыт для стенда Linux/X11 на GTX 1650. Windows GPU и подключение CEF к основному окну остаются отдельными задачами |
| 3. Сеть / SQLite | Hickory DoH в CEF ResolveHost, профиль SQLite WAL/FTS5/vec0, приватный режим | Закрыт для профиля приложения и стенда Linux/X11. Системные правила сети не установлены |
| 4. IPC / вкладки | CEF OSR в основном окне, lease-конвейер, вкладки, навигация, UI, история/закладки/подсказки | Закрыт для Linux/X11 x86-64; Windows, Wayland и IME остаются вне проверки |
| 5. AI / RAG | Clipboard/hotkeys, popup/downloads, очистка кэша/истории, AI-стилинг через DoH HTTPS, локальный MiniLM или fallback | Реализован и проверен unit-тестами и аппаратным smoke на Linux/X11 x86-64; Windows/Wayland вне проверки |
| 6. UI / аудио | Критерии viewport и разрешений описаны | Реализация не начата |

Бинарник создаёт профиль, нативное окно и swapchain. В сборке с feature
`cef-shell` на Linux/X11 Chromium OSR встраивается в основное окно; без feature
запускаются профиль, surface smoke и графический worker без веб-контента.
Этап 5 реализован для Linux/X11 x86-64, этап 6 не начат.
Сеть описана в [network.md](network.md), БД — в [storage.md](storage.md).
Для [протокола FrameLease](cef-frame-lease.md) требуется сборка CEF с патчами
Ioncore. Аппаратная проверка стенда выполняется в
[отдельном хосте](../native/cef_probe/README.md).

## Приёмка этапа 3 на Linux/X11

`native/cef_doh_probe/run.sh` проверил `CefRequestContext::ResolveHost`
с патчем `strict_doh.patch`. При отказе обработчика запрос `example.com`
вернул `ERR_NAME_NOT_RESOLVED` (−105) и пустой список. В режиме `--live`
Hickory получил четыре адреса. В обоих запусках `printer.local` был отклонён
до вызова обработчика. В дочернем процессе подтверждены отдельное пространство
PID, `Seccomp=2` и `NoNewPrivs=1`. Ошибок `dlsym` в логах нет.
Прямое и обратное применение патча проверено на закреплённой ревизии Chromium.
Установка системных правил из `config/network/`, проверка WebRTC и захват
пакетов всех процессов остаются за пределами этой проверки.

`ioncore::Profile` открывает Hickory и SQLite WAL до запуска окна. Проверены
закладки, история, FTS5, поиск по векторам `vec0` и сохранность данных после
перезапуска процесса. В режиме `--private` профиль не открывает SQLite. На
пустом пути и поверх заполненного профиля `inotify` не зарегистрировал обращений
к файлам. `--surface-smoke --x11` прошёл в обоих режимах. Отдельный тест
проверил восстановление WAL после завершения процесса без `close` и checkpoint.

## Реализованная часть этапа 2

`ioncore-render` использует закреплённый wgpu 28.0.0. Linux выбирает Vulkan,
Windows — DX12; software adapter отвергается. Отдельный OS thread владеет
инициализацией устройства, конфигурацией swapchain, получением и представлением
кадров. Вызовы UI ограничены `try_send` и atomic shutdown. Join выполняется
после завершения native event loop. Очередь команд ограничена восемью элементами;
при Full вызывающий код должен повторить последнюю геометрию resize.

Lost/Outdated поверхности запускает configure и пересоздание pipeline.
Device lost запускает новый adapter/device; количество попыток ограничено,
есть backoff, состояние вкладок worker не хранит и не меняет. Минимизация
приостанавливает swapchain; device loss сохраняется до восстановления окна.
OOM и ошибки GPU validation завершают worker с диагностикой.

Композиционный WGSL shader читает GPU texture через `textureLoad`. Native
consumer копирует внешний кадр только средствами GPU в собственную texture,
согласованную с wgpu layout/state tracking. Основной путь не содержит CPU
readback/upload. Без feature `cef-shell` приложение показывает очистку
поверхности и `require_cef_frame_leases()` возвращает ошибку недоступной
интеграции. С feature `cef-shell` основной shell передаёт accelerated OSR
кадры через `ShellConsumer` того же worker; оболочка (вкладки, адресная строка,
подсказки) рисуется отдельными UI pipelines поверх page rect.

Consumer проверяет DRM render node / DXGI LUID, формат и размеры; Linux также
проверяет DRM modifier, число planes и общий backing allocation. GPU ждёт
readiness через sync_file semaphore / DX12 shared fence. Native completion fence
разрешает release только после последнего обращения к исходной памяти.
Неподанные кадры освобождаются как Unused; отменённая in-flight работа сохраняет
ресурсы в отдельном потоке очистки. Совместный лимит трёх импортов действует
между поколениями устройств. Device loss оставляет producer lease в Quarantined,
а не выдаёт ложное подтверждение успешного завершения. Смена capture session
и device epoch отсекает запоздавшие кадры и повторные frame IDs.
Завершённые копии освобождают исходный lease даже при нулевом размере
поверхности. Поздно опрошенный старый кадр не заменяет уже опубликованный новый.
EndFrameSession очищает показанный кадр и передаёт pending copies потоку очистки;
это не считается доказательством уничтожения consumer GPU context.

Нативные конструкторы требуют подтверждения гарантий владения и синхронизации
от доверенного producer. Сырые дескрипторы публичного `OnAcceleratedPaint`
им не удовлетворяют. На стенде эти гарантии предоставляет расширение Viz и CEF.
Требуется отдельная CEF/Chromium сборка; проверенная исходная ревизия CEF —
`dd46a3761b5389255e1824c81ae1b131459f7cd0`, совместимый Chromium — `143.0.7499.193`.
Ревизии исходников и depot_tools закреплены в `native/cef-source-lock.json`;
воспроизводимая подготовка описана в [cef-native-build.md](cef-native-build.md).

Диагностика устройства и создания pipeline без окна:

```sh
cargo run -p ioncore-render --example gpu_probe --locked
```

Проверка окна (debug build):

```sh
cargo run -p ioncore --locked -- --surface-smoke
cargo run -p ioncore --locked -- --surface-smoke --x11
```

Обе команды прошли на NVIDIA GeForce GTX 1650, драйвер 620.85.02: реальный
present, resize 1280×800 → 960×640, нулевой extent с восстановлением,
два отдельных пересоздания swapchain по внедрённым Lost и Outdated. Проверка
ждёт кадр нового поколения после каждой ошибки. Это не реальный сбой драйвера,
не системный suspend/resume и не подтверждение сворачивания окна compositor-ом.
Wayland учитывает размер, синхронно возвращённый request_inner_size(), даже
если отдельного события Resized не было.

Проверка импорта на аппаратном Vulkan (исключена из обычного headless CI):

```sh
cargo test -p ioncore-render --locked native::linux::tests -- --ignored --test-threads=1
```

Четыре теста прошли на указанной GPU. Pixel fixture проверяет GPU producer → DMA-BUF /
sync_file → native GPU copy → wgpu shader, сверяет каждый пиксель результата
и release после fence. CPU readback есть только в проверке результата теста.
Cancellation fixture отменяет 64 импорта, дожидается native completion и
освобождения lease; число открытых FD после прогрева не увеличилось. Оба fixture
выполняются отдельно для ownership `EXTERNAL` и `FOREIGN_EXT`, всего 128 отмен.
Producer и consumer используют разные `VkDevice` на том же DRM render node;
тест явно проверяет различие устройств. Дескриптор содержит `ExternalOwner`,
который определяет acquire/release queue family; layout остаётся `GENERAL`.
Это синтетический Vulkan
producer, а не CEF, и ограниченная проверка ресурсов, а не длительный memory soak.

Дополнительная проверка с Khronos validation layer 1.4.363, включая core и
synchronization validation, прошла для всех четырёх тестов без ошибок и предупреждений.
Она выявила и позволила исправить ненулевой `pPlaneLayouts[].size` при импорте
DRM modifier (`size-02267`) и недопустимые layout decorations SPIR-V (`10684`),
генерируемые Naga 28 для локальных массива и структуры в vertex shader.
Координаты fullscreen triangle теперь вычисляются из vertex index, результат
вершины возвращается конструктором структуры.

Для проверки с доступной `VK_LAYER_KHRONOS_validation`:

```sh
python3 tools/validate_linux_import.py --output /path/to/persistent/validation
```

Для локально распакованного SDK задайте `VK_LAYER_PATH` и `LD_LIBRARY_PATH`.
Скрипт запускает каждый тест в отдельном процессе с отдельным журналом, проверяет
включение core/synchronization validation и отклоняет VUID, sync hazards,
ошибки или предупреждения слоя даже при успешном exit code теста.

Windows DXGI/DX12 consumer проходит cross-check и Clippy для
x86_64-pc-windows-msvc. Аппаратный запуск на Windows, CEF под Wayland,
реальные device-loss/OOM и длительная проверка утечек пока не выполнены.

## Приёмка CEF OSR на Linux x86-64, 15 декабря 2026 года

Проверены `libcef`, `libcef_dll_wrapper` и ANGLE из одной сборки. В
`native/patches/` находятся три графических патча. `cef_osr_lease_api.patch` применяется
к `chromium/src/cef` и регистрирует `osr_producer_lease.patch` для Chromium
и `angle_osr_device_layers.patch` для `third_party/angle`. Оба файла кладутся
в `cef/patch/patches/` перед запуском CEF patcher. Для каждого патча проверены
прямое и обратное применение с `-p0`. После обновления API через CEF
`tools/version_manager.py -u` экспериментальный Linux hash в
`gen/cef/include/cef_api_versions.h` должен быть
`78c1f2f78b2ca35ef9d2824b56552a94c227b8dc`.

- `FrameLeaseRegistry` в
  `components/viz/service/frame_sinks/video_capture/frame_lease_registry.*`
  удерживает исходный `media::VideoFrame` независимо от capturer, его Mojo
  receiver и пула кадров.
- `FrameSinkManagerImpl` владеет реестром, выдаёт сессии и переживает capturers;
  общая квота слотов и бюджет байт действуют на все сессии и поколения.
- CEF передаёт `lease_token`, readiness fence (`sync_file`) и два callback
  через `cef_accelerated_paint_info_t` размером 352 байта. `release_lease`
  различает завершённую GPU-копию, неиспользованный кадр и разрыв связи.
- Обрыв callback pipe переводит запись в `Quarantined` без возврата в пул;
  смена пула увеличивает `generation`, поэтому поздний release не освобождает
  новый кадр.
- После завершения копий и уничтожения старого `VkDevice` вызов
  `confirm_lease_teardown` через отдельный `FrameLeaseTeardown` освобождает
  ровно один кадр. Другие кадры того же поколения остаются в карантине.

Прошли 11/11 целевых тестов и 2302/2302 `viz_unittests`. Три последовательных
запуска `native/cef_probe/run.sh` на GTX 1650 (620.85.02, X11) прошли Khronos
1.4.363 Core Checks и Synchronization без ошибок и предупреждений слоя в двух
экземплярах Vulkan хоста и трёх экземплярах GPU-процесса. В каждом запуске из 73 импортов
71 завершился обычным release, два кадра одного поколения пережили disconnect.
Viz сообщил карантин 2 → 1 → 0. В конце `outstanding=0`, `producer_quarantined=0`,
software `OnPaint` не вызывался.

После запуска профиля и восьми кадров прогрева на пересозданном устройстве
стенд измерял FD и RSS хоста на каждом из 60 кадров. Во всех трёх прогонах
FD остались 793 → 793, пиковый прирост RSS составил 72, 68 и 68 КиБ при лимите
16 МиБ. За весь срок от входа в хост до возврата из `CefShutdown` счётчик
FD изменился с 3 до 612. Эта диагностическая пара включает инициализацию CEF.
Замеры за 60 кадров не доказывают освобождение всех ресурсов при выходе.
Стенд загружает локальную `data:`-страницу с отключённым sandbox и сетевой
службой внутри хоста. Эти параметры не применяются в основном приложении.

## Приёмка этапа 4 на Linux/X11, 15 декабря 2026 года

Сборка `cargo build -p ioncore --locked --offline --features cef-shell`
скомпилировала `native/cef_shell/cef_shell.cc` закреплённым Chromium clang++
и слинковала `ioncore` с `libcef`, `libcef_dll_wrapper` и `libnet` из
`Release_GN_x64`. CEF запускается с `external_message_pump=1`,
`windowless_rendering_enabled=1` и ozone X11; `CefDoMessageLoopWork()`
вызывается из `about_to_wait` winit, а `OnScheduleMessagePumpWork` будит
event loop. До `CefInitialize` устанавливается `ioncore_install_doh_v1`
через `ioncore_net::install_doh_hook`; отказ установки или инициализации
прерывает запуск.

Callbacks C ABI доставляют создание/закрытие browser, адрес, заголовок,
loading/canGoBack/canGoForward, accelerated paint и software paint. Мышь,
колесо, клавиатура и view size передаются в `CefBrowserHost` в логических
координатах страницы с scale factor. Ввод с клавиатуры ограничен ASCII и
Windows VK-кодом (IME/не-ASCII символы не пробрасываются); всплывающие окна
игнорируются.

`ShellConsumer` принимает только lease-backed accelerated paint: при epoch=0,
невалидном lease или ошибке callback кадр освобождается как `UNUSED` и не
показывается; software `OnPaint`, ошибка `skip`/`paint` или отказ worker
завершают работу fail-closed. После возврата frame lease в worker вызывается
`Command::Frame`, а completion fence через `poll()` освобождает lease как
`GPU_COMPLETE`. `confirm_retired(epoch)` подтверждает карантин кадров старого
device epoch. Закрытие вкладки или окна вызывает `CloseBrowser(force)`,
доигрывает pump до `OnBeforeClose` с ограниченным таймаутом, затем
`CefShutdown`, закрытие профиля в storage-потоке и join GPU worker. Для
каждого закрытого browser CEF уничтожает consumer, а `PendingLeases` через
деструктор освобождают teardown remote, что приводит к
`OnConsumerContextDestroyed` в Viz.

UI-оболочка рисует вкладки (создать/закрыть/переключить), Назад/Вперёд/Обновить,
индикатор загрузки, адресную строку и до шести подсказок. Нормализация ввода
превращает URL или host с точкой/localhost в навигацию, иначе — в поиск
DuckDuckGo. `Ctrl+L/T/W/D/R`, `F5`, `Escape`, стрелки/Enter в omnibox
обрабатываются shell; клики по chrome и странице маршрутизируются через
`hit_test` в логических координатах. Шрифтовый атлас генерируется
`tools/make_font_atlas.py` из DejaVuSans и встраивается в бинарник.

`StorageService` владеет `Profile` в отдельном потоке с current-thread Tokio:
поиск подсказок (FTS5 + vec0), запись визитов завершённых HTTP(S) страниц вне
`--private`, закладка по `page_id` через `Ctrl+D` и закрытие профиля идут
через ограниченные каналы. Временный эмбеддер подсказок — детерминированный
trigram-hash на 384 измерения в `shell::embed`; он заменяется моделью этапа 5.
В `--private` не выполняются поиск подсказок, запись истории и закладки.

Аппаратный smoke выполнен на X11 (GTX 1650):

```sh
DISPLAY=:0 ./target/debug/ioncore \
  --profile /tmp/opencode/ioncore-smoke-profile \
  --browser-smoke https://example.com/ --x11
```

Он штатно завершился с кодом 0 и сообщением:

```text
Browser smoke passed: https://example.com/ loaded, paints 2, leases completed 2, unused 0, quarantined 0.
```

`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked
-- -D warnings`, `cargo clippy -p ioncore --features cef-shell --all-targets
--locked -- -D warnings` и `cargo test --workspace --locked` прошли; для
`ioncore --features cef-shell` прошли 12 shell unit-тестов и profile-тесты.
Unit-тесты покрывают вкладки, нормализацию omnibox, подсказки FTS5+vec0
(включая fail-closed для private), storage-сервис, layout/hit-test UI, атлас
шрифта и эмбеддер. Аппаратный smoke не заменяет длительный memory soak,
проверку device-loss с живым CEF, Wayland и Windows/DX12.

Последнее замечание к стенду и основному приложению: на стенде загружается
локальная `data:`-страница и отключена сетевая служба, тогда как основной shell
загружает сетевые URL через strict DoH и `NetworkServiceInProcess2`. В обоих
текущих dev-запусках CEF включён `no_sandbox=1`; sandbox-процессы CEF остаются
отдельной задачей.

## Реализованная часть этапа 5

В `shell::clipboard` отдельный OS-поток X11 обслуживает `CLIPBOARD` через
bounded-каналы, отвечает на `SelectionRequest` (`UTF8_STRING`/`STRING`/`TEXT`/
`TARGETS`) и асинхронно забирает чужой текст с таймаутом; при отсутствии
X11-дисплея сервис деградирует без паники. `Ctrl+C/X/V/A` работают в адресной
строке, AI-промпте и на странице через `CefFrame::Copy/Cut/Paste/SelectAll`.
Добавлены `Ctrl+Tab/Shift+Tab`, `Alt+Left/Right`, `Ctrl+J` (Downloads),
`Ctrl+G` (AI-панель), `Ctrl+Shift+Delete` (очистка).

Popup-ссылки из `CefLifeSpanHandler::OnBeforePopup` открывают новую вкладку.
`CefDownloadHandler` сохраняет файлы в `~/Downloads` (`IONCORE_DOWNLOAD_DIR`
задаёт каталог), панель показывает до четырёх последних загрузок и прогресс.
Очистка вызывает `CloseAllConnections` и `DeleteCookies`, затем фоновый поток
удаляет только известные cache-подкаталоги; результат приходит через
`on_cache_cleared` и опрашивается в `CefDoMessageLoopWork`. `clear_history`
удаляет историю и незакладки, сохраняя закладки и правила.

Схема SQLite v2 хранит `site_rules`, Profile предоставляет upsert/выбор по
суффиксу домена/toggle/delete/clear_history, а StorageService маршрутизирует
эти запросы и генерацию AI-правила. Вне `--private` OpenAI-совместимый запрос
уходит через строгий `ioncore_net::https::HttpsClient` (DoH + rustls,
без редиректов и plaintext fallback); ответ `{"css":"...","js":"..."}`
превращается в доменное правило и инъецируется в активную вкладку как
`<style>`/`<script>` с JSON-экранированием. В `--private` правила, AI,
история и подсказки отключены.

Эмбеддер `shell::embed` получил pure-Rust загрузчик safetensors, WordPiece и
MiniLM (6 слоёв, 12 голов, 384 измерения) в отдельном потоке с bounded-очередью;
при отсутствии `model.safetensors`/`vocab.txt` используется trigram-hash
fallback. Проверка на внешней модели `all-MiniLM-L6-v2` (файлы модели не
входят в репозиторий) подтвердила детерминированные нормализованные векторы и
большую близость связанного текста; в `--private` embedder не запускается.

`cargo test --workspace --offline --locked` и
`cargo test -p ioncore --features cef-shell --offline --locked` прошли
(23 shell unit-теста с feature и 1 ignored-тест MiniLM с внешней моделью,
включая правила/AI/панели/clipboard-операции/fallback эмбеддера), clippy с `-D warnings` для workspace и `cef-shell` чист,
`cargo fmt --all -- --check` чист. Аппаратный smoke выполнен на X11:

```sh
DISPLAY=:0 ./target/debug/ioncore --profile /tmp/opencode/ioncore-smoke-profile \
  --browser-smoke https://example.com/ --x11
```

Результат:

```text
Browser smoke passed: https://example.com/ loaded, paints 2, leases completed 2, unused 0, quarantined 0.
```

Ограничения этапа 5: проверка clipboard и панелей выполнена unit-тестами и
сборкой, но не отдельным ручным X11-сценарием копирования между приложениями;
реальная генерация AI-правила требует внешнего OpenAI-совместимого endpoint,
в автотестах проверены парсинг/экранирование и маршрутизация storage-сервиса;
модель эмбеддингов устанавливается пользователем отдельно.

## Этап 6 — Unicode/IME, hotkeys, HiDPI, DevTools, разрешения, сессия, релиз

Этап 6 завершён. Ввод:IME-коммит идёт в CEF как UTF-16 (`ioncore_cef_ime_commit`),
системные hotkeys (F5, F12, Ctrl+Shift+I) обрабатываются оболочкой независимо от
раскладки; DevTools открывается как новая вкладка: `remote_debugging_port`
выбирается свободным bind-сокетом, `Target.getTargetInfo` через
`ExecuteDevToolsMethod` + `CefDevToolsMessageObserver` даёт `targetId`, затем
`CefURLRequest` GET `/json/list` возвращает `devtoolsFrontendUrl`; при недоступности
в строке статуса появляется сообщение. HiDPI: `sync_size` пересчитывает логический
размер по `device_scale_factor`, а смена capture-сессии в `Consumer::paint` сначала
отправляет `EndFrameSession` для старой `(session, epoch)`, что устраняет утечку
lease-сессий.

Разрешения: `CefMediaAccessCallback`/`CefPermissionPromptCallback` пробрасываются
через `on_permission_request` (kind 0/1), компактный баннер с Allow/Deny
поверх страницы; в `--private` решение всегда deny без сохранения, в обычном
режиме выбор сохраняется по origin+kind в SQLite (схема v3, таблица
`permissions`) и применяется молча при повторных запросах. JS-диалоги
(alert/confirm/prompt/beforeunload) рисуются как баннер с кнопками и вводом,
Esc/Enter работают, диалоги фоновых вкладок автоматически отменяются.

Сессия: вкладки (url/title/active, до 64) сохраняются в SQLite при каждом
изменении (fingerprint-трекинг), восстанавливаются при запуске до создания
браузеров; в `--private` и в browser-smoke сохранение/восстановление отключены.
`Tabs::restore` возвращает placeholder-вкладки до первой навигации.

Модель MiniLM опционально загружается через `Profile::ensure_embedding_model`
из Hugging Face по строгому DoH-клиенту: новые `HttpsClient::get_stream`/
`get_bytes` следуют до трём HTTPS-редиректам (301/302/307/308), отвергают
plaintext-редиректы, стримят в `sink` с лимитом 512 MiB и таймаутом 300 c.
Файлы проверяются по точному размеру и SHA-256 (FIPS 180-4, pure Rust —
поправлен паддинг `finish()`, найден тестом на эталонных векторах) и
записываются атомарно (`.part` → rename) в кэш профиля.

Релиз: `--release [DIR]` собирает самодостаточный каталог — бинарник с
переписанным на `$ORIGIN` ELF-runpath (patchelf не нужен), `libcef.so`, полная
transitive-замыкание Chromium-компонентных `.so` через `ldd`, ANGLE/Vulkan
библиотеки, `icudtl.dat`, `resources.pak`, `chrome_*_percent.pak`, snapshot-блобы,
`locales/`, SwiftShader с ICD и `ioncore.desktop`. Бандл проверен аппаратным
browser-smoke из каталога.

Проверки: `cargo fmt --all -- --check` чист; clippy `-D warnings` чист для
workspace и `--features cef-shell`; `cargo test --workspace --offline --locked`
(включая новые тесты redirect/streaming `get_stream`, `Tabs::restore`,
overlay hit-test) и `cargo test -p ioncore --features cef-shell` проходят;
аппаратный smoke и smoke из релизного бандла пройдены.

Ограничения этапа 6: DevTools frontend без bundled-ресурсов грузится с
`chrome-devtools-frontend.appspot.com` (без сети доступен только статус
ошибки); сохранение решений о разрешениях привязано к origin, а не к точному
permission-запросу; восстановление сессии создаёт placeholder-вкладки без
истории навигации.

## Этап 7 — поиск по странице, зум, панели истории/закладок, управление вкладками

Этап 7 завершён. Поиск по странице: `Ctrl+F` открывает компактную панель над
страницей с живым поиском через `CefBrowserHost::Find` (счётчик `active/count`
из `OnFindResult`), `Enter`/`Shift+Enter` листают совпадения, `Esc` и кнопка
«×» закрывают с `StopFinding(clearSelection)`; текст сохраняется при
переключении фокуса, обнуляется при навигации и закрытии вкладки.

Зум: `Ctrl++`/`Ctrl+-`/`Ctrl+0` меняют `SetZoomLevel` шагом 0.5 (25–500%),
процент отображается у адресной строки; в обычном режиме уровень сохраняется на
домен в SQLite (схема v4, таблица `zoom`, предел |level| ≤ 9) и применяется при
навигации по host, в `--private` зум работает без сохранения.

Панели: `Ctrl+H` — история, `Ctrl+Shift+O` — закладки (списки через новые
`Profile::list_history`/`list_bookmarks`, отсортированы по свежести; строки
кликабельны и открывают страницу). Загрузки: клик по завершённой строке
открывает файл через `xdg-open`.

Вкладки: перетаскивание мышью переупорядочивает вкладки (`Tabs::move_to`),
`Ctrl+Shift+P` закрепляет/открепляет (pinned всегда в начале), `Ctrl+Shift+T`
восстанавливает последнюю закрытую вкладку (стек до 16, отключён в
`--private`).

Проверки: fmt, clippy `-D warnings` (workspace и `cef-shell`) чисты;
`cargo test --workspace` и `-p ioncore --features cef-shell` проходят
(новые тесты: zoom round-trip и порядок списков, reorder/pin вкладок);
аппаратный smoke и smoke из `--release` бандла пройдены.

Ограничения этапа 7: поиск не поддерживает учёт регистра (match case выключен),
зум сохраняется на хост целиком (без под-root), панели истории/закладок не
имеют текстового фильтра внутри панели — семантический поиск доступен через
адресную строку.

## Этап 8 — контекстное меню, блокировка трекеров, звук, полноэкранный режим

Этап 8 завершён. Контекстное меню: `CefContextMenuHandler::OnBeforeContextMenu`
подавляет нативное меню и пробрасывает контекст (link URL, source URL для
изображений `CM_MEDIATYPE_IMAGE`, выделенный текст до 512 байт, editable) в
оболочку, которая рисует собственное меню композитора: для ссылок — открыть в
новой вкладке и скопировать адрес, для изображений — открыть и сохранить
(скачивание через JS-`<a download>`, URL предварительно проверяется на
инъекцию), для выделения — копировать и поиск в DuckDuckGo в новой вкладке
(percent-encoding RFC 3986), плюс Назад/Вперёд/Обновить/Inspect element
(DevTools). Меню позиционируется по курсору, закрывается по Esc, клику по
пункту и клику вне.

Блокировка трекеров: встроенный suffix-набор (~75 рекламных/трекинговых
доменов) с HashMap-индексом по последнему лейблу; решение принимается в Rust
(`shell::filter::decide`) синхронно на IO-потоке CEF через
`on_filter_check`, `CefRequestHandler::OnBeforeResourceLoad` отменяет запрос
(`RV_CANCEL`) и наращивает счётчик вкладки. Исключения по домену (с
поддоменами) хранятся в SQLite (схема v5, таблица `filter_allow`) и
зеркалируются в process-global RwLock-set; клик по чипу у адресной строки
(«blocked N»/«off») переключает фильтр для текущего сайта; в `--private`
исключения не сохраняются.

Звук: `CefAudioHandler` (PCM-пакеты отбрасываются — оболочка ничего не
воспроизводит) даёт `OnAudioStreamStarted/Stopped`; индикатор «a»/«x» на
вкладке, клик переключает `SetAudioMuted`. Полноэкранный: `OnFullscreenModeChange`
и `F11` скрывают chrome (страница занимает всё окно), winit-окно переводится в
`Fullscreen::Borderless` через запрос из Shell, OSR-поверхность
переприложается через тот же `sync_view` без утечки lease-слотов.

Проверки: fmt, clippy `-D warnings` (workspace и `cef-shell`) чисты; новые
тесты: suffix/allow/exempt-логика фильтра (4), round-trip `filter_allow` и
отказ открывать схему v4 (v5-миграция), percent-encode и защита URL,
hit-test контекстного меню через `Overlays`; `cargo test --workspace` и
cef-shell тесты проходят; аппаратный smoke и smoke из `--release` бандла
пройдены.

Ограничения этапа 8: список блокировки зашит в бинарник (без автообновления),
mute-состояние синхронизируется только по событиям CEF, сохранение изображения
полагается на download-пайплайн страницы.

## Этап 9 — AI-панель страницы, PDF/PNG-экспорт, данные сайта

Этап 9 завершён. Боковая AI-панель (`Alt+A`, правый док): текст активной
страницы извлекается через `CefFrame::GetText` (`CefStringVisitor`, обрезка до
64 КиБ в C++), режимы Summarize/Translate/Ask собирают chat-completions запрос
(`shell::ai::build_page_request` — системный промпт по режиму, контекст
обрезается по границе символа, максимум 12 000 символов * 4 байта) и идут
через строгий DoH HTTPS-клиент в storage-потоке. Настройки эндпоинта/модели/
токена хранятся в профиле (SQLite, схема v6, таблица `ai_settings`; `resolve`
даёт приоритет профилю, затем `IONCORE_AI_*`, только https://); в `--private`
настройки не читаются и не сохраняются. Ответ модели показывается в панели.

Печать в PDF (`Ctrl+P`): `CefBrowserHost::PrintToPDF` c `ShellPrintHandler`
(A4, фон включён) и `ShellPdfCallback` -> `on_pdf_result`; PNG-скриншот
(`Ctrl+Shift+S`): render-воркер копирует активный OSR-кадр в staging-буфер
(`copy_texture_to_buffer` + readback), собственный зависимый-free PNG-энкодер
(`ioncore-render::png`, zlib stored-блоки, CRC32/Adler32) пишет файл в
`~/Downloads`; оба попадают в список загрузок.

Данные сайта: чип «clear» рядом со счётчиком блокировщика удаляет cookies
домена активной вкладки (`CefCookieManager::DeleteCookies` на IO-потоке через
`CefTask` + `FlushStore`); `--private` продолжает использовать временный
in-memory cache-каталог (`ioncore-cef-private-PID`), ничего не пишется на диск.

Проверки: fmt, clippy `-D warnings` (workspace и cef-shell) чисты; новые
тесты: `ai_settings` round-trip и v6-миграция, обрезка/схлопывание текста
страницы, сборка запросов по режимам, парсинг строк настроек и `resolve`,
восстановление настроек из строк БД, PNG round-trip (stored-zlib), отклонение
плохих буферов, BGRA->RGB; `cargo test --workspace` и cef-shell тесты
проходят; аппаратный smoke и smoke из `--release` бандла пройдены
(paints 2, leases completed 2, unused 0, quarantined 0).

Ограничения этапа 9: ответ AI рендерится по словам без переноса строк,
скриншот захватывает только текущий кадр страницы (без chrome), PDF/скачивание
зависят от download-пайплайна CEF.

## Этап 10 — превью ссылок, crash recovery, закладки, диагностика

Этап 10 завершён. Превью ссылок: `CefDisplayHandler::OnStatusMessage` пробрасывает
статусную строку (целевой URL при наведении) через `on_status`; оболочка рисует
компактную плашку в левом нижнем углу страницы (пустая строка очищает).
Drag-and-drop: `WindowEvent::DroppedFile` открывает локальный файл (file:// с
percent-encoding) или http(s) URL в новой вкладке.

Crash recovery: SQLite (схема v7, таблица `session_flag`) — флаг активной
сессии ставится при старте вне `--private` и снимается при штатном выходе
(`prepare_exit` перед закрытием CEF); если при старте обнаружен незакрытый
флаг, автосession-restore блокируется и показывается баннер «Previous session
was not closed / Restore last session?» с кнопками Restore (открывает
сохранённые session_tabs) и Dismiss.

Закладки: `shell::bookmarks_html` — генератор и толерантный парсер Netscape
HTML (экранирование `&amp;/&lt;/&gt;/&quot;`, только http(s) ссылки, разбор
`href` с апострофами и без кавычек); кнопки Export/Import в заголовке панели
закладок; импорт идёт через storage-поток (`import_bookmark` — upsert страницы
и закладки, до 2048 байт URL) с отчётом о количестве.

Диагностика (`Ctrl+Shift+M`): оверлей композитора с fps/временем кадра
(скользящее окно 120 presented-кадров), счётчиками lease (completed/unused/
quarantined через `cef::counts`), статистикой DoH-резолвера (новые
process-global атомики в `ioncore-net::DohResolver::lookup` — queries/answers/
failures) и числом заблокированных трекеров активной вкладки.

Проверки: fmt, clippy `-D warnings` (workspace и cef-shell) чисты; новые
тесты: round-trip Netscape HTML (включая Firefox-стиль с папками и
не-http пропуск), экранирование опасных меток, v7-миграция и round-trip
флага сессии, импорт закладок с upsert и валидацией, форматирование
`DiagView`; `cargo test --workspace` и cef-shell тесты проходят; аппаратный
smoke и smoke из `--release` бандла пройдены.

Ограничения этапа 10: импорт берёт файл `~/Downloads/ioncore-bookmarks.html`
(без диалога выбора), DoH-счётчики видят только запросы, выполнявшиеся в
процессе браузера, превью ссылок зависит от OnStatusMessage страницы.

## Этап 11 — фикс чёрного экрана OSR, стартовая страница, панель настроек

Этап 11 завершён. Чёрный экран OSR: на X11/NVIDIA (GTX 1650) ANGLE Vulkan
экспортирует пустые DMA-BUF (кадры приходят, содержимое нулевое — подтверждено
захватом и разбором пикселей), а OnPaint при shared-textures не вызывается.
Реализованы: автоматическая проверка видимых пикселей первого загруженного
кадра (однократный PNG-захват в render-воркере + разбор stored-zlib IDAT без
полного декодера, `png_has_visible_pixels`), и CPU paint fallback —
`IONCORE_CPU_PAINT=1` (env на старте) или авто-fallback: `cef::set_cpu_paint`
(C++ глобальный флаг, без set_var в рантайме), пересоздание вкладок,
`OnPaint` → `on_cpu_paint` → `BridgeEvent::CpuPaint` → `Command::CpuFrame`
(выравненная на 256 загрузка BGRA в wgpu-текстуру, usage COPY_SRC).
Верификация после fallback — cooldown 2 c и до 3 попыток; события закрытия
старых вкладок больше не перезапускают проверку. Добавлены COPY_SRC у
import-текстуры (честный PNG-захват работал только со staging-копией).

Стартовая страница: новая вкладка открывает `ioncore://newtab`, отображаемый
как self-contained data URL (`newtab_html`) с поисковой формой выбранного
движка (DuckDuckGo/Google/Bing, циклический выбор в настройках), быстрыми
закладками и подсказкой горячих клавиш; адресная строка показывает плейсхолдер
вместо `about:blank`.

Панель настроек: четвёртая кнопка тулбара (Menu) открывает компактную панель —
выбор поисковика, редактирование AI endpoint/model/key (Enter сохраняет,
Escape отменяет, значения читаются из/пишутся в `ai_settings` v6), быстрый
переход к закладкам/загрузкам/диагностике. Тулбар: подписи кнопок заменены
(`DL/AI/CLR` → `Files/AI/Data/Menu`), плейсхолдер адресной строки, пустой
адрес на новой вкладке.

Проверки: fmt, clippy `-D warnings` (workspace и cef-shell) чисты; новые
тесты — `newtab_html` (форма, экранирование закладок, выбор движка),
`png_has_visible_pixels` (чёрный/яркий/битый PNG), `display_url` новой
вкладки, форматирование `DiagView` с CPU paint. `cargo test --workspace` и
cef-shell проходят; smoke из debug и `--release` бандла — «visible pixels
verified (CPU paint fallback)»; живой запуск подтверждён: детект чёрного
кадра → fallback → 35% ярких пикселей на стартовой странице.

Ограничения этапа 11: fallback пересоздаёт вкладки (история назад теряется),
CPU-путь копирует кадры через UI-поток (для слайдшоу достаточно), авто-проверка
только одна на запуск (дальше пользователь может принудительно задать
IONCORE_CPU_PAINT=1).

## Этап 12 — рефакторинг UI, подсказки newtab, выделение текста, группы вкладок

Этап 12 завершён. Newtab-страница переработана: логотип `Ioncore` крупнее
(30px) и поднят над поиском, центральное поле поиска, сетка закладок
(до 8 плиток) и блок горячих клавиш ниже. Адресная строка на новой вкладке
остаётся пустой: `on_address` игнорирует служебный `data:`-URL, пока вкладка
имеет внутренний адрес `ioncore://newtab`.

Подсказки поиска: добавлена CEF-схема `ioncore`,
зарегистрированная в `ShellApp::OnRegisterCustomSchemes` как
`STANDARD | SECURE | CORS_ENABLED | FETCH_ENABLED` во всех процессах (исправлен
`ioncore_cef_execute_process`: раньше подпроцессы получали null CefApp и схема
не регистрировалась в renderer). `ioncore://suggest?engine=…&q=…` обслуживается
асинхронным `SuggestResourceHandler` (`CefURLRequest` создаётся на UI-потоке,
ответ отдаётся через `CefCallback::Continue` и `Read` с `ACAO: *`) и
проксирует автодополнение DuckDuckGo/Google/Bing. В newtab подсказки
объединяют recent-запросы из истории (извлечение `q` из URL поисковиков) с
ответом движка; при смене поисковика плейсхолдер обновляется, а открытые
newtab-вкладки перерисовываются. Верхняя адресная строка не менялась.

Выделение текста мышью во всех полях ввода (адрес, Find, AI prompt,
настройки, Page AI): `Editor` хранит `anchor` и поддерживает drag, клик по
позиции курсора, double-click по слову, стрелки/Home/End с Shift,
копирование/вырезание/вставку. Фокус полей подсвечивается затемнением и
рамкой. Все панели (настройки, Find, AI, диагностика, баннеры) центрированы,
а SDF-скругления сделаны в композиторе: solid-вершины расширены до 12 float
(позиция, цвет, rect=center+half, radius, pad), `fs_solid` рисует round-box
со smoothstep-AA.

Тултип вкладки: после 5 с наведения показываются заголовок/URL и метрики из
DevTools `Performance.getMetrics` (JS heap, DOM nodes) через новую FFI
`ioncore_cef_tab_metrics(tag, seq)` и колбэк `on_tab_metrics` в конце
`ioncore_cef_callbacks`/`Callbacks`; per-tab CPU CEF не предоставляет —
тултип честно пишет «Per-tab CPU is not exposed by CEF». Мультивыбор вкладок:
ПКМ переключает выделение, Ctrl+клик/групповые операции, создание и
расформирование групп, закрытие группы одной кнопкой. Drag-анимации вкладок
не добавлялись.

Проверки: `cargo fmt --all --check`; `cargo clippy --workspace -- -D warnings`;
`cargo clippy -p ioncore --features cef-shell -- -D warnings`; `cargo test
--workspace` и `--features cef-shell` (57 тестов ioncore) проходят; smoke из
release-бандла — «visible pixels verified (CPU paint fallback)»; живой запуск:
newtab с пустой адресной строкой, дропдаун подсказок DuckDuckGo/Google/Bing
через `ioncore://suggest` подтверждён через DevTools evaluation.

Ограничения этапа 12: per-tab CPU/память процесса CEF наружу не отдаются
(доступны только JS-метрики через DevTools); подсказки требуют сетевой доступ
к автодополнению поисковика (при ошибке — fallback на recent); newtab
по-прежнему рендерится как `data:`-URL; изменение `MODEL_BASE_URL` в
`embed.rs` было посторонним и откачено (резервная копия в
`/tmp/opencode/embed.rs.suspicious-backup`).

## Этап 13 — персистентность настроек и закладок, newtab CRUD, CPU вкладок, drag-and-drop и анимации

Этап 13 завершён. Настройки и закладки сохраняются в
`~/.config/ioncore/config` (`XDG_CONFIG_HOME` или `~/.config`, права 0700/0600,
атомарная запись temp+rename): выбранный поисковик, AI (`endpoint`, `model`,
`key`) и список закладок `(url, label)` в пользовательском порядке. Формат —
строковый `key=value` с percent-encoding; загрузка без создания файлов,
`--private` не читает и не пишет конфиг. Конфиг — источник правды для UI:
при старте поисковик, AI и закладки подгружаются сразу, значения зеркалируются
в legacy-таблицы SQLite для AI-запросов; при первом запуске без конфига
существующие AI-настройки и закладки из SQLite мигрируют в конфиг. Изменения
AI, поисковика, добавление закладки (`Ctrl+D`) и импорт Netscape HTML
синхронизируют конфиг; после импорта список закладок перечитывается из БД.

Newtab CRUD закладок: сетка показывает все закладки (до лимита 200), у каждой
плитки кнопки редактирования/удаления, карточка «+» открывает форму
название/URL. Запросы идут через CEF custom scheme `ioncore://bookmarks?action=
add|edit|delete&...` (`BookmarksSchemeFactory`/`BookmarkCommandHandler` на
IO-потоке, уведомление UI через новый колбэк `on_newtab_command` в конце
`ioncore_cef_callbacks`/`Callbacks`); shell валидирует URL (`omnibox::normalize`,
только http(s), ≤2048 байт), экранирует HTML/JS в новой вкладке, обновляет
`bookmark_rows` и зеркало SQLite (`import_bookmarks`/`delete_bookmark`), а в
`--private` меняет только состояние сессии.

CPU в тултипе вкладки: `ShellRenderProcessHandler` в renderer-процессе отвечает
`getpid()` на process message `ioncore_get_pid`, `ShellClient` принимает ответ и
вызывает новый колбэк `on_tab_pid`; `ioncore_cef_request_pid(tag)` запрашивается
при создании вкладки и при наведении. Shell читает `/proc/<pid>/stat`
(`utime+stime`, поля 14/15 после последнего `)` в comm), хранит базовый замер и
считает дельту CPU-времени за ≥0.35 с; показ обновляется при hover, при
недоступности процесса остаются JS/DOM-метрики DevTools.

Drag-and-drop вкладок: порог 4 px, плавное следование вкладки за курсором,
перестановка по позиции левого края, eased-анимация соседних плиток
через `tab_positions`/`tab_offsets`; перетаскивание на чип группы добавляет или
переносит вкладку в группу, сброс ниже tab strip убирает из группы. Панели
(Downloads/AI/Page AI/Settings/History/Bookmarks) получают лёгкую анимацию
появления/скрытия (eased opacity, ~130 мс, рендер каждого тика 16 мс, hit-test
по логическому состоянию), выпадающий список подсказок `#sug` — CSS-transition
opacity/transform/visibility.

Проверки: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets
-- -D warnings`; `cargo clippy -p ioncore --features cef-shell --all-targets
-- -D warnings`; `cargo test --workspace` и `cargo test -p ioncore --features
cef-shell` (64 passed, 1 ignored) проходят. Новые тесты: config round-trip/
экранирование/права файлов и парсер, HTML/JS-экранирование и CRUD-разметка
newtab, разбор query/валидация URL закладок, парсер `/proc/<pid>/stat`
(включая comm со скобками), форматирование тултипа без устаревшей строки про
CPU, правила перестановки и drop в/из группы. Живой UI-прогон на этом этапе
отложен.

Ограничения этапа 13: закладки в панели и newtab берутся из конфига, а SQLite
остаётся зеркалом (ручная правка конфига может расходиться с БД до следующей
операции); CPU-процесс рендерера общий для вкладок одного renderer-процесса
CEF, поэтому значение может включать несколько вкладок; анимации панелей —
fade без sliding/scale; drag-группы ограничены чипами первой пары групп.

## Этап 14 — живой AI, история и загрузки, поиск и навигационные шорткаты

Этап 14 завершён. AI: панель AI и Page AI используют сохранённые
`AI endpoint`/`AI model`/`AI key` (или `IONCORE_AI_*` как fallback, модель по
умолчанию `gpt-4o-mini`); `ioncore-net` разрешает OpenAI-compatible
`/v1/chat/completions` по HTTPS через строгий DoH-транспорт и plaintext HTTP
только для loopback (`localhost`, `127.0.0.1`, `[::1]`, например локальная
Ollama), произвольный HTTP и HTTP для загрузок по-прежнему запрещены.
Page AI извлекает текст активной вкладки (лимит 64 KiB в CEF, затем сжатие
пробелов и обрезка до 12 000 символов), показывает состояния загрузки текста/
ответа, окрашивает ошибки (`AI error: ...`) и получил кнопку очистки диалога;
сетевые ошибки, таймауты и HTTP 401/403/404/429/5xx переводятся в понятные
сообщения.

История (`Ctrl+H`): по завершении загрузки активной вкладки HTTP(S)-адрес,
заголовок и время пишутся в SQLite; `--private` не читает и не пишет историю.
Панель History получила поле поиска по URL и заголовку (SQLite `LIKE` с
экранированием `%`/`_`), кнопку Clear, открытие строки в новой вкладке и
пустое состояние при отсутствии совпадений.

Загрузки (`Ctrl+J`): `CefDownloadHandler` сохраняет файлы в стандартную папку
загрузок; панель показывает имя, процент, скорость или статус, отменяет
активную загрузку через новый FFI `ioncore_cef_cancel_download`
(`CefDownloadItemCallback::Cancel`, хранится по id до завершения) и открывает
файл или папку после завершения.

Поиск по странице: `Ctrl+F`/`Esc`, поле запроса, счётчик совпадений, кнопки
Next/Previous и `Enter`/`Shift+Enter`. Навигационные шорткаты: `Ctrl+Tab`/
`Ctrl+Shift+Tab`, `Ctrl+1..8`, `Ctrl+9` (последняя вкладка), масштаб
`Ctrl++`/`Ctrl+-`/`Ctrl+0` (включая Numpad).

Проверки: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets
--offline --locked -- -D warnings`; `cargo clippy -p ioncore --features
cef-shell --all-targets --offline --locked -- -D warnings`;
`cargo test --workspace --offline --locked`; `cargo test -p ioncore --features
cef-shell --offline --locked` (70 passed, 1 ignored); browser smoke
`--browser-smoke https://example.com/ --x11` — «visible pixels verified (CPU
paint fallback)». Добавлены unit-тесты на loopback HTTP/запрет публичного
HTTP, ошибки AI и обрезку текста, фильтр истории с литеральными `%`/`_`,
форматирование прогресса/скорости загрузок, hit-test панелей History/Downloads
и кнопок Page AI/Clear/Find, а также отображение слотов вкладок `Ctrl+1..9`.

Ограничения этапа 14: живой ручной UI-прогон не выполнялся (только unit-тесты
и браузерный smoke); отмена загрузки опирается на `CefDownloadItemCallback`
текущей CEF-сессии; plaintext HTTP для AI разрешён только на loopback-адреса.
