# Подготовка native CEF/Chromium

Закреплённые исходники перечислены в [cef-source-lock.json](../native/cef-source-lock.json):

| Компонент | Ревизия |
| --- | --- |
| CEF, ветка 7499 | `dd46a3761b5389255e1824c81ae1b131459f7cd0` |
| Chromium 143.0.7499.193 | `fc6af963edebc86a5d6779e29b94312ebe911538` |
| depot_tools | `55aa73dee33483a7624dec2bab7b6380d68c36ee` |
| Bootstrap Python | `3.11.8.chromium.35`, пакет из закреплённого CIPD manifest |

Системный Python 3.14 не запускает штатный CEF automate-git.py этой ревизии:
скрипт импортирует удалённый `urllib.request.FancyURLopener`. Подготовка использует
Python 3.11 из CIPD. Отдельная установка пакетов в системный Python не нужна.

На Linux выполните из Ioncore:

```sh
python3 tools/prepare_cef.py --root /home/kila/ioncore-native --sync
```

`--root` обязателен: это каталог вне репозитория на постоянном диске. Сам скрипт
работает с системным Python 3; инструменты Chromium запускаются с Python из CIPD.
Загрузка исходников требует минимум 100 GiB свободного места. Компиляция требует
дополнительного места; этот порог проверяет только подготовку исходников.
Не используйте `/tmp`: в текущей среде это ограниченный tmpfs, который очищается
при перезапуске. Отдельный Chromium checkout не добавляется в Git Ioncore.

Без `--sync` загружаются только три закреплённых Git-репозитория и bootstrap Python.
С `--sync` gclient загружает зависимости Chromium без истории, hooks и сборки.
Число задач sync ограничено двумя для машины с 8 GiB RAM. Прерванный fetch/sync
можно продолжить той же командой. Скрипт проверяет remote, HEAD и compatibility
CEF; существующие локальные изменения и другие ревизии требуют отдельного разбора.
Он не сбрасывает и не заменяет такие checkouts.
Параллельные запуски подготовки одного root блокируются; обнаруженный Git lock
сохраняется. Проверка Chromium допускает вложенные untracked checkouts gclient,
но отклоняет изменения tracked-файлов. Их очистка не выполняется.

Это подготовка upstream sources. Скрипт не применяет producer extension,
не собирает CEF и не делает `require_cef_frame_leases()` доступным.

## Ограничение памяти при сборке

На машине с 8 GiB RAM все запуски Ninja должны использовать `-j1 -l1`;
в GN дополнительно задаётся `concurrent_links=1`. ThinLTO отключается:
закреплённый Chromium запрещает сочетать его с явным `concurrent_links`.
Для CEF GN generation задайте следующие переменные вместе с остальными
параметрами конфигурации:

```sh
export GN_DEFINES='is_component_build=true symbol_level=0 blink_symbol_level=0 v8_symbol_level=0 concurrent_links=1 use_sysroot=true use_thin_lto=false use_siso=false'
export GN_OUT_CONFIGS=Release_GN_x64
```

Component build и отключённые debug symbols уменьшают размер отдельных задач
линковки. Это конфигурация для разработки и native tests; для выпуска CEF SDK
потребуется отдельная сборка. Ограничение числа задач не гарантирует, что одна
задача поместится в RAM, поэтому потребление памяти остаётся предметом проверки.

После завершения sync, hooks, применения patches и CEF GN generation сборка
запускается из Ioncore:

```sh
python3 tools/build_cef.py --root /home/kila/ioncore-native cefclient
```

Launcher использует закреплённый Ninja напрямую с `-j1 -l1`, проверяет
эффективные GN arguments `concurrent_links=1`, `use_sysroot=true`,
`use_thin_lto=false` и `use_siso=false`, а также HEAD исходников. Sysroot
нужен для воспроизводимого набора системных заголовков: без него новый glibc
может дать ошибку совместимости типов при компиляции SQLite. Launcher разделяет
lock с подготовкой исходников, не допускает передачи Ninja options через targets
и не меняет существующий `args.gn`. Запуск до подготовки build tree завершается
ошибкой.

## Проверенные точки расширения

В закреплённом CEF `libcef/browser/osr/video_consumer_osr.cc` создаёт
`ScopedVideoFrameDone` при входе в `OnFrameCaptured()`. Его деструктор отправляет
`FrameSinkVideoConsumerFrameCallbacks::Done()`. Borrowed DMA-BUF / DXGI handles
передаются callback до этого деструктора.

В закреплённом Chromium:

- `components/viz/service/frame_sinks/video_capture/frame_sink_video_capturer_impl.cc`
  связывает оригинальный `media::VideoFrame` с self-owned Mojo receiver
  `InFlightFrameDelivery`. Именно этот объект удерживает capture buffer.
- `components/viz/service/frame_sinks/video_capture/in_flight_frame_delivery.cc`
  вызывает `Done()` также из деструктора. Закрытие Mojo remote не является
  безопасным способом карантина: оно способно вернуть буфер в пул, пока внешний
  consumer GPU ещё работает. Протокол должен удерживать receiver/frame независимо
  от разрыва канала до проверенного завершения или уничтожения consumer context.
- `gpu/command_buffer/service/shared_image/shared_image_representation.h`
  предоставляет `OverlayImageRepresentation::ScopedReadAccess`, acquire/release
  fences. Доступ удерживается на GPU sequence, а не в UI callback.
- `gpu/command_buffer/service/shared_image/ozone_image_backing.cc` получает
  write fence при `BeginAccess(kOverlay)` и блокирует конфликтующие записи,
  пока активен read access. Пустой acquire fence сам по себе не доказывает
  выполнение требований consumer к готовности и Vulkan ownership/layout.
- `gpu/command_buffer/service/shared_image/d3d_image_representation.cc`
  реализует overlay через D3D11 access и ожидает пустой release fence.
  Этот API не выдаёт требуемый DX12 shared fence. Нужен отдельный экспорт
  fence/value и подтверждение resource state на том же LUID.

Поэтому producer patch должен объединить удержание `VideoFrame`, scoped access,
экспорт readiness и проверяемый release/disconnect. Сохранить только CEF callback
или дублировать handle недостаточно. Критерии приёмки заданы в
[cef-frame-lease.md](cef-frame-lease.md).

## Уточнения по backing и экспорту

`media/video/renderable_gpu_memory_buffer_video_frame_pool.cc` возвращает
`FrameResources` в пул через release callback при уничтожении `VideoFrame`.
`FrameResources` владеет `ClientSharedImage` и ссылкой на внутренний пул;
удержание оригинального `VideoFrame` продлевает жизнь обоих. Registry leases
должен владеть этой ссылкой независимо от capturer, view и Mojo receiver.
Destroy/Stop capturer не подтверждает завершение внешнего GPU consumer.

На Linux `SkiaVkOzoneImageRepresentation::GetEndAccessState()` возвращает
внешний queue family исходного импортированного `VulkanImage`. Закреплённые
`ui/ozone/platform/wayland/gpu/vulkan_implementation_wayland.cc` и
`ui/ozone/platform/drm/gpu/vulkan_implementation_gbm.cc` используют
`VK_QUEUE_FAMILY_FOREIGN_EXT`; `ui/ozone/platform/x11/vulkan_implementation_x11.cc`
использует `VK_QUEUE_FAMILY_EXTERNAL`. Дескриптор consumer явно задаёт
`ExternalOwner::External` либо `ExternalOwner::Foreign`; acquire/release barriers
используют именно это значение. Layout остаётся `GENERAL`. Producer должен
сообщать фактический ownership, а не выводить его только из оконной системы.
Нельзя включать CEF producer по одному факту получения DMA-BUF и sync_file:
нужно также подтвердить layout после записи capture.

Проверен и закреплённый Chromium DEPS commit Skia
`da51f0d60ea2b14e845a823dc11b405dbeef42d8`:
`src/gpu/ganesh/vk/GrVkGpu.cpp::set_layout_and_queue_from_mutable_state()`
трактует `VK_IMAGE_LAYOUT_UNDEFINED` в requested end state как сохранение
текущего layout, а не переход в `GENERAL`.
`GrVkImage::setImageLayoutAndQueueIndex()` записывает этот layout в реальный
release barrier. Поэтому текущий end state Chromium не доказывает требуемый
`GENERAL`: расширение должно явно задавать его для retained capture до
сигнализации readiness. Подмена enum только в передаваемом дескрипторе некорректна.

На Windows уже есть `gfx::D3DSharedFence` в `ui/gfx/win/d3d_shared_fence.*`:
он создаёт `ID3D11Fence` с `D3D11_FENCE_FLAG_SHARED`, экспортирует NT handle/value
и посылает GPU Signal через D3D11 immediate context. Такой fence — возможная
основа экспорта для D3D12 consumer; это не keyed mutex. Но обычный overlay access
его не экспортирует. `D3DImageBacking::BeginAccessD3D11()` ожидает предыдущие
записи на GPU и регистрирует read access; расширение должно сигналить и
экспортировать fence после этих зависимостей, сохраняя read access. При этом
необходимо проверить NT texture handle, совместимость с D3D12, LUID и initial
resource state. Keyed-mutex-only backing не удовлетворяет этому пути.

Для Linux/X11 доступны [патчи расширения](../native/patches/README.md) и
[аппаратный стенд](../native/cef_probe/README.md). Windows producer требует
отдельной реализации.

## Уточнённая точка готовности кадра

Для GMB capture путь записи проходит через
`SkiaOutputSurfaceImplOnGpu::CopyOutputRGBAInTexture()`: `BlitRequest` пишет в
`VideoFrame` SharedImage, а запрос `populates_gpu_memory_buffer` удерживает
результат до `ReadbackContextTexture::OnMailboxReady()`. Этот callback вызывается
после завершения GPU work и только затем посылает `CopyOutputResult`; после него
`DidCopyFrame()` допускает кадр к доставке. Ожидание асинхронное, но внешний
consumer не получает сам readiness fence. Эту границу можно использовать для
проверки/создания producer lease, однако она не заменяет exportable fence,
нужный межпроцессному GPU worker.
При этом Skia вызывает finished callback немедленно, если flush завершился
ошибкой до отправки work на GPU; callback сам по себе поэтому не должен
авторизовать выдачу lease. Producer-патч обязан связать lease с успешным submit
и валидным exported fence, а также иметь regression test на failed flush.

В патче Viz запрашивает end-state `GENERAL` в release barrier и проверяет
flush, submit и завершение работы GPU до доставки. CEF экспортирует `sync_file`
для чтения каждой плоскости через `DMA_BUF_IOCTL_EXPORT_SYNC_FILE`, при
необходимости объединяет их через `SYNC_IOC_MERGE` и передаёт заимствованный
FD в callback. Ошибка экспорта исключает выдачу кадра. На Windows доступный
`gfx::D3DSharedFence` умеет выдавать NT shared handle и value; его создание и
signal должны быть привязаны к тому же adapter/LUID, что и capture texture.

Lease должен удерживать исходный `scoped_refptr<media::VideoFrame>` вне
`CefVideoConsumerOSR::OnFrameCaptured()` до подтверждённого GPU completion.
CEF callback API передаёт только opaque lease token и fence metadata; обычный
возврат из `OnAcceleratedPaint` не освобождает backing. Разрыв callback pipe
переводит lease в bounded quarantine; освобождение разрешается только по release
fence либо после подтверждённого уничтожения consumer context. Реализация должна
добавить к этому контракту native lifetime/disconnect tests до включения пути.

## Срок жизни реестра и порядок shutdown

`FrameSinkManagerImpl::OnCapturerConnectionLost()` удаляет capturer из
`video_capturers_`; `Start()` также заменяет его `frame_pool_`. Поэтому lease
registry должен владеть исходным `VideoFrame` независимо от этих объектов,
с общей квотой для активных и quarantined записей всех capturers и поколений.
Квота не возвращается при закрытии Mojo pipe. Нужен также бюджет памяти:
лимит количества кадров без ограничения размера allocation не ограничивает VRAM.

Менеджер тоже не является окончательной границей времени жизни:
`VizCompositorThreadRunnerImpl::TearDownOnCompositorThread()` удаляет
`frame_sink_manager_`, затем output surface и GMB context provider.
`VizMainImpl` останавливает compositor thread перед уничтожением GPU service.
При этом удержанный `VideoFrame` сохраняет `InternalRefCountedPool` и его
`GmbVideoFramePoolContext`; context содержит `raw_ptr<GpuServiceImpl>`,
`SchedulerSequence` и `SharedImageInterfaceInProcess`. Его деструктор
планирует работу на GPU и синхронно ждёт её выполнения.

Следовательно, просто вынести запись за время жизни менеджера недостаточно:
очистка не должна обращаться к уже уничтоженным GPU service/scheduler или
остановленному task runner. Патч должен задать порядок остановки доставки,
подтверждения завершения consumer, освобождения retained frames/scoped access
на соответствующих sequences и лишь затем teardown этих сервисов.
Закрытие канала, уничтожение producer context или остановка compositor thread
не доказывают завершение внешнего consumer GPU. Этот порядок требует native
shutdown test наряду с обычными capturer-disconnect tests.

## Возобновление сборки native tests

На текущем CachyOS host сборка `viz_unittests` остановилась при генерации
`gen/third_party/blink/renderer/platform/color_data.cc`: в PATH отсутствовал
`gperf`. Для продолжения локально распакован только `usr/bin/gperf` из пакета
Arch `gperf-3.3-2-x86_64.pkg.tar.zst` в
`/home/kila/ioncore-native/host-tools/gperf-3.3-2/`.
Detached signature проверена через `pacman-key --verify`; SHA-256 архива:
`87c8fb6323a2609b77767d2820f26b4c0d3337367a753d0b84180a983a6a1aa3`.
Это зависимость build host, отдельно от закреплённых CEF/Chromium sources.

Возобновление на существующем build tree с постоянным журналом:

```sh
PATH="/home/kila/ioncore-native/host-tools/gperf-3.3-2/usr/bin:$PATH" \
  python3 tools/build_cef.py --root /home/kila/ioncore-native viz_unittests \
  >> /home/kila/ioncore-native/viz_unittests-build.log 2>&1
```

Успех этой команды подтверждает сборку test binary. Выполнение native tests
и приёмка producer extension требуют отдельных запусков и результатов.

## Сборка основного окна с CEF

После сборки `libcef.so`, `libcef_dll_wrapper.a` и заголовков CEF из
`Release_GN_x64` основной бинарник собирается feature `cef-shell`:

```sh
cargo build -p ioncore --locked --features cef-shell
```

`crates/ioncore/build.rs` находит Chromium по `IONCORE_NATIVE` (по умолчанию
`/home/kila/ioncore-native`) и `IONCORE_CEF_OUT` (по умолчанию
`$IONCORE_NATIVE/chromium/src/out/Release_GN_x64`), компилирует
`native/cef_shell/cef_shell.cc` закреплённым clang++ с sysroot/libc++ и
линкует thin C ABI glue с `libcef_dll_wrapper`, `libnet` и `libcef`. Перед
сборкой glue скрипт `tools/make_font_atlas.py` генерирует шрифтовый атлас
оболочки; нужны `python3`, Pillow и DejaVuSans (`IONCORE_FONT` переопределяет
путь к шрифту). Аппаратный smoke после сборки:

```sh
cargo run -p ioncore --locked --features cef-shell -- \
  --browser-smoke https://example.com/ --x11
```

Обычный `cargo build --workspace` без feature `cef-shell` не требует CEF и
Python-зависимостей. Сборка CEF по-прежнему выполняется только через
`tools/build_cef.py` с `-j1 -l1` и `concurrent_links=1`.

## Пересборка producer lease patch

[Инструкция по установке](../native/patches/README.md) описывает все три
патча. Для проверки уже установленного патча Chromium выполните

```sh
cd /home/kila/ioncore-native/chromium/src
git apply --check -p0 --reverse cef/patch/patches/osr_producer_lease.patch
```

После изменения затронутых файлов патч нужно перегенерировать из дерева
командой `git diff --no-prefix -- <files>` (без pre-existing hunks других
изменений checkout) и повторить проверку. Новые lease-тесты запускаются как:

```sh
./out/Release_GN_x64/viz_unittests \
  --gtest_filter="FrameLeaseRegistryTest.*:FrameLeaseStateTest.*:InFlightFrameDeliveryTest.*"
```
