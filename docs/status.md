# Состояние реализации

Этот файл отражает проверяемый результат, а не список обещанных возможностей.

| Этап | Результат | Статус |
| --- | --- | --- |
| 1. Репозиторий | Workspace Rust 2024, lint policy, gitignore, CI Linux/Windows | Опубликован коммит f2d8c15; CI Linux и Windows прошёл |
| 2. Графика | winit + wgpu, CEF OSR, FrameLease, DMA-BUF/Vulkan и DXGI/DX12 consumer | Этап закрыт для стенда Linux/X11 на GTX 1650. Windows GPU и подключение CEF к основному окну остаются отдельными задачами |
| 3. Сеть / SQLite | Независимые ioncore-net и ioncore-storage: DoH, socket policy, WAL/FTS5/vec0/RRF | Реализованы модули; Chromium/OS enforcement и browser integration ещё не подключены |
| 4. IPC / вкладки | Критерии изоляции описаны | Реализация не начата |
| 5. AI / RAG | Критерии памяти и kill-switch описаны | Реализация не начата |
| 6. UI / аудио | Критерии viewport и разрешений описаны | Реализация не начата |

Бинарник создаёт нативное окно и swapchain, но не запускает Chromium. Безопасность
сетевого стека, sandbox, изоляция моделей и zero-copy им не обеспечиваются.
Следующий этап подключает сетевой слой и хранилище к приложению. Этапы 4–6 не начаты.
Сеть описана в [network.md](network.md), БД — в [storage.md](storage.md).
Для [протокола FrameLease](cef-frame-lease.md) требуется сборка CEF с патчами
Ioncore. Аппаратная проверка выполняется в [отдельном хосте](../native/cef_probe/README.md).

## Независимые модули этапа 3

`ioncore-net`: Hickory DoH-only с bootstrap IP/TLS name, без system resolver
и plaintext fallback; Rust socket policy блокирует TCP/UDP 53 и стандартные
STUN/TURN ports. `config/network/` содержит deployment templates для Linux/
Windows и требуемую WebRTC deny policy, но не активное OS/Chromium enforcement.
Live DoH smoke на Linux прошёл. Полный запрет TURN TCP/TLS на произвольном порту
ещё требует доверенного Chromium hook и packet capture.

`ioncore-storage`: отдельный bounded worker, bundled SQLite WAL/NORMAL,
history/bookmarks, транзакционные FTS5/vec0 indexes и RRF. Проверены rollback,
reopen, integrity, каскадное удаление и восстановление WAL после process exit
без close/checkpoint. Пройдены девять тестов новых модулей (3 net, 5 storage
unit, 1 subprocess recovery), а также workspace check/fmt/Clippy/tests на Linux.
Browser integration, disk quota/privacy и проверки Windows ещё не завершены.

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
readback/upload. Контент CEF пока не подключён: приложение показывает очистку
поверхности. `require_cef_frame_leases()` возвращает ошибку недоступной интеграции.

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
`native/patches/` находятся три патча. `cef_osr_lease_api.patch` применяется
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
