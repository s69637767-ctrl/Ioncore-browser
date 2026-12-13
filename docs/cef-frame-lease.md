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

Реестр удерживает оригинальный `VideoFrame` независимо от capturer и его
callback receiver. В закреплённом Chromium
`FrameSinkManagerImpl::OnCapturerConnectionLost()` удаляет capturer, а
деструктор `InFlightFrameDelivery` вызывает `Done()`. Поэтому закрытие pipe
должно менять состояние записи реестра, сохраняя ссылку на кадр и доступ к
backing. Размещение реестра у менеджера продлевает жизнь записи относительно
capturer; уничтожение самого менеджера также требует отдельного протокола
завершения. Его деструктор не является подтверждением остановки внешнего GPU.

Лимит применяется совместно к активным и quarantined leases между capturers,
сессиями и поколениями. Quarantine использует уже зарезервированный слот;
disconnect не освобождает квоту. При исчерпании квоты новая доставка
отклоняется до передачи consumer дескрипторов. Ограничение числа кадров
дополняется пределами allocation/extent и общим бюджетом удерживаемой памяти:
одно число слотов не ограничивает VRAM при произвольном размере кадра.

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

Обязательные сценарии native lifetime/disconnect tests:

| Сценарий | Проверяемый результат |
| --- | --- |
| Возврат CEF callback, Stop и уничтожение capturer | Оригинальный кадр и слот остаются удержанными до подтверждения завершения |
| Разрыв callback pipe и управляющего канала | Запись переходит в quarantine без `Done()` и без возврата backing в пул |
| Несколько capturers, повторный Start, новое поколение | Общая квота включает старые quarantined кадры; новая сессия не обходит лимит |
| Повторный release или старый ключ | Актуальная запись не освобождается; повторное подтверждение не уменьшает квоту |
| Пустой, ошибочный или ещё не завершённый release fence | Кадр сохраняется; timeout не разрешает reuse |
| Успешный release fence после disconnect | На producer sequence освобождается только соответствующий кадр, один раз |
| Подтверждённое уничтожение consumer context | Освобождаются только leases соответствующей сессии/поколения |
| Failed flush/submit, недействительный readiness export | Consumer не получает пригодный к импорту lease |
| Уничтожение менеджера при активных leases | Отсутствует освобождение backing до проверенного завершения внешних обращений |

Тесты должны наблюдать фактическое время уничтожения исходного `VideoFrame`
и возможность повторного использования слота, а не только значения enum.
Mock fence проверяет переходы реестра; аппаратная проверка отдельно
подтверждает native export/import, layout и завершение очередей GPU.

До прохождения этих проверок интеграция считается недоступной и не включает
software fallback. Остальные подсистемы не заменяют этот обязательный этап.
