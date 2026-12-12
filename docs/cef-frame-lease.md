# Требуемый протокол владения accelerated OSR кадром

Статус: проект расширения CEF; upstream CEF этого протокола не предоставляет.
Этот документ не является реализованным zero-copy adapter.

Реализована consumer-часть в `ioncore-render`: состояния FrameLease,
ограничение in-flight imports, native fences и GPU copy. Linux-путь проверен
с синтетическим Vulkan producer. Это не продлевает время жизни буфера CEF:
producer extension и перечисленные ниже критерии приёмки остаются обязательны.
Текущие результаты и команды проверок: [status.md](status.md).

## Причина

Callback `OnAcceleratedPaint` на CEF UI thread получает поверхность из пула.
После возврата CEF вправе переиспользовать поверхность. Дублирование
нативного дескриптора не обеспечивает неизменность содержимого. Vulkan/DX12
consumer и Chromium producer могут работать на разных GPU queues.

Подтверждение в реализации CEF: `CefVideoConsumerOSR::OnFrameCaptured`
создаёт `ScopedVideoFrameDone`; его деструктор вызывает
`FrameSinkVideoConsumerFrameCallbacks::Done()` при выходе из функции.
Перед этим `view_->OnAcceleratedPaint(...)` получает заимствованные handles
из `VideoBufferHandle`. Значит, продлевать нужно не только OS handle, но и
сам capture buffer / callback completion. Проверены исходники CEF commit
`dd46a3761b5389255e1824c81ae1b131459f7cd0`:
https://github.com/chromiumembedded/cef/blob/dd46a3761b5389255e1824c81ae1b131459f7cd0/libcef/browser/osr/video_consumer_osr.cc

## Расширение CEF / Chromium

1. Producer выдаёт непрозрачный frame lease вместе с дескрипторами plane,
   extent, format, modifier, adapter identity, color space, damage rects,
   generation и readiness fence.
2. Lease удерживает исходный Chromium SharedImage/mailbox и слот пула.
   Все необходимые acquire/release операции backing выполняются в
   соответствующей Chromium sequence. CEF UI callback только передаёт
   bounded notification; ожиданий GPU нет.
3. Consumer проверяет совпадение adapter (DRM render node / DXGI LUID),
   поддерживаемые format/modifier и native external memory capabilities.
   Межпроцессные handles передаются доверенным каналом; данные страницы
   не могут определять raw FD, HANDLE или размер GPU allocation.
4. GPU worker импортирует memory и readiness fence. Очередь GPU ожидает
   fence без CPU ожидания. Lease остаётся активным до завершения последнего
   sampling/copy использования кадра. При необходимости выполняется только
   GPU-to-GPU copy в собственную текстуру браузера.
5. Consumer отправляет release с completion fence либо подтверждением
   завершения GPU. Producer переиспользует backing только после release.
6. При переполнении ограниченного пула новый кадр пропускается; UI не ждёт.
   Непоказанные leases освобождаются тем же протоколом.
7. При device loss поколение импорта инвалидируется. Producer отдельно
   освобождает leases после подтверждения уничтожения consumer context;
   зависший/отключённый driver fence не ожидается на UI thread.

## Защита от сбоев

Frame lease имеет единственного владельца. Release идемпотентен по
`(session, generation, frame_id)`. Старое поколение не может освободить
актуальный слот. Disconnect потребителя запускает reclamation в producer
sequence, не оставляет кадры в бесконечном ожидании и не снимает владение
с живого GPU. Число in-flight leases и импортов ограничено.

Linux: нужен импорт DMA-BUF с DRM modifiers и подтверждённой синхронизацией
producer/consumer через sync_file или external semaphore. Список extensions
проверяется при создании Vulkan device; сам FD не является fence.
Дескриптор сообщает фактический внешний queue family (`EXTERNAL` либо
`FOREIGN_EXT`); consumer возвращает ownership тому же family после копирования.
Producer обязан экспортировать изображение в layout `GENERAL` и сигналить
readiness только после записей и release barrier.

Windows: нужен NT shared resource, совместимый с D3D12 и тем же адаптером,
и shared fence. D3D11 keyed mutex нельзя считать D3D12 fence. Ресурс
открывается через native D3D12 device, принадлежащий wgpu; в wgpu-hal он
передаётся с согласованным ownership и initial resource state.

## Приёмка

- Native CEF/Chromium unit tests на удержание/release и disconnect.
- GPU validation на DMA-BUF/Vulkan и DXGI/DX12, включая разные adapters.
- Stress с задержанным consumer: producer не меняет retained frame.
- Уничтожение вкладки, смена размера, OOM и device loss при in-flight frames.
- Проверка отсутствия RAM readback/upload и CPU fence waits в UI callback.
- Memory soak: после завершения потоков/процессов нет оставшихся leases,
  импортированных memory objects, handles и DMA-BUF FD.

До прохождения этих проверок интеграция считается недоступной и не включает
software fallback. Остальные подсистемы не заменяют этот обязательный этап.
