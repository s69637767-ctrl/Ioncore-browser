# Состояние реализации

Этот файл отражает проверяемый результат, а не список обещанных возможностей.

| Этап | Результат | Статус |
| --- | --- | --- |
| 1. Репозиторий | Workspace Rust 2024, lint policy, gitignore, CI Linux/Windows | Опубликован коммит f2d8c15; CI Linux и Windows прошёл |
| 2. Графика | winit + Surface, GPU worker/compositor, FrameLease state machine, DMA-BUF/Vulkan и DXGI/DX12 consumer | Частичная реализация; Linux native import проверен на GPU, расширение producer CEF ещё отсутствует |
| 3. Сеть / SQLite | Независимые ioncore-net и ioncore-storage: DoH, socket policy, WAL/FTS5/vec0/RRF | Реализованы модули; Chromium/OS enforcement и browser integration ещё не подключены |
| 4. IPC / вкладки | Критерии изоляции описаны | Реализация не начата |
| 5. AI / RAG | Критерии памяти и kill-switch описаны | Реализация не начата |
| 6. UI / аудио | Критерии viewport и разрешений описаны | Реализация не начата |

Бинарник создаёт нативное окно и swapchain, но не запускает Chromium. Безопасность
сетевого стека, sandbox, изоляция моделей и zero-copy им не обеспечиваются.
По согласованному изменению порядка независимые модули этапа 3 реализуются
параллельно с native-подготовкой этапа 2. Этапы 4–6 не начаты.
Сеть описана в [network.md](network.md), БД — в [storage.md](storage.md).
Публичный CEF не поддерживает описанный в
[cef-frame-lease.md](cef-frame-lease.md) протокол; требуется расширение CEF /
Chromium и отдельная проверка native interop на обеих платформах.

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

Это consumer-протокол, а не реализованное удержание Chromium capture buffer.
Нет CEF dependency/runtime, producer extension, экспорта Chromium readiness
fence или безопасного reclamation после разрыва связи с настоящим CEF.
Нативные конструкторы требуют unsafe-подтверждения этих гарантий от доверенного
producer. Сырые дескрипторы публичного OnAcceleratedPaint им не удовлетворяют.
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
x86_64-pc-windows-msvc. Запуск на Windows GPU, Windows Vulkan import, реальные
device-loss/OOM, CEF lifetime/disconnect и длительная проверка утечек пока
не выполнены. До их завершения этап 2 не принят. Независимые модули этапа 3
реализованы, как описано выше; browser integration остаётся отдельной работой.

## Producer lease patch (CEF/Chromium)

Сервисный путь producer-lease реализован и проверен native-тестами Chromium,
но CEF interop по-прежнему недоступен:

- `FrameLeaseRegistry` в
  `components/viz/service/frame_sinks/video_capture/frame_lease_registry.*`
  удерживает исходный `media::VideoFrame` независимо от capturer, его Mojo
  receiver и пула кадров.
- `FrameSinkManagerImpl` владеет реестром, выдаёт сессии и переживает capturers;
  общая квота слотов и бюджет байт действуют на все сессии и поколения.
- `Done()` больше не освобождает backing. Освобождение выполняется только
  `DoneWithReleaseProof` с подтверждённым завершением GPU либо
  `OnConsumerContextDestroyed` для quarantined записей.
- Обрыв callback pipe переводит запись в `Quarantined` без возврата в пул;
  смена пула увеличивает `generation`, поэтому поздний release не освобождает
  новый кадр.

Патч оформлен воспроизводимо: `cef/patch/patches/osr_producer_lease.patch`
зарегистрирован в `cef/patch/patch.cfg` и применяется `patch -p0` на чистом
checkout закреплённых ревизий (проверено dry-run против `HEAD`). Сборка
`viz_unittests` и полный прогон 2299 тестов проходят, включая 8 новых lease
тестов.

Не выполнены и остаются обязательными для включения interop: CEF client
release API на базе `OnAcceleratedPaint`, аппаратная GPU validation DMA-BUF и
DXGI/DX12, lifetime/disconnect тесты с реальным consumer context, memory soak
и Windows GPU прогон.
