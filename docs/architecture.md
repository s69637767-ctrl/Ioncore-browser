# Архитектура и критерии приёмки

## Границы процессов и потоков

Основной поток владеет нативным event loop и CEF UI callbacks. Вычисления,
блокирующий I/O, ожидание GPU fence и загрузка моделей на нём запрещены.
Отдельный tokio runtime обслуживает сеть и управление процессами. SQLite
принадлежит отдельному worker. Инференс и эмбеддинги выполняются в отдельных
процессах с выделенными низкоприоритетными CPU пулами.

UI передаёт команды ограниченными очередями без ожидания свободного места.
Закрытие очереди, переполнение и отказ устройства обрабатываются как ошибки.
Безграничные очереди токенов, кадров и DOM snapshots не допускаются.

Chrome-layer владеет чатом и валидированными обратимыми изменениями UI.
Открытие чата не меняет content viewport. Геометрия веб-контента изменяется
только по resize окна / явной смене режима пользователем. AI не получает
доступ к DOM записи, системным API или хранилищу MCP credentials.

## Порядок реализации

1. Workspace, инструменты проверки, GitHub, исключения приватных файлов.
2. CEF OSR, импорт DMA-BUF / DXGI, синхронизация GPU и восстановление.
3. Hickory DoH, ОС-политика сети для Chromium, WAL SQLite, sqlite-vec / FTS5.
4. Shared Memory / FlatBuffers, аутентификация IPC, lifecycle вкладок,
   cgroups v2 / Job Objects.
5. Изолированный mistral.rs, hardware probe, pre-flight, speculative decoding,
   streaming, kill-switch и приватная RAG-память.
6. Нативный Chrome-layer, адаптивная геометрия, WASAPI / PipeWire / PulseAudio
   и SPSC audio.

После каждого завершённого этапа: cargo check, fmt, clippy, релевантные тесты,
атомарный Conventional Commit и push. Незавершённые интеграции не должны
объявляться рабочими в сообщениях коммитов и документации.

## Критические ограничения интеграций

### CEF accelerated paint

Upstream `CefRenderHandler::OnAcceleratedPaint` разрешает обращаться к кадру
только внутри callback. После возврата поверхность возвращается в пул CEF;
dup FD / DuplicateHandle продлевает жизнь объекта, но не запрещает Chromium
перезаписать его содержимое. Очередь сырых дескрипторов создаёт GPU race.

Для асинхронного представления кадра требуется либо подтверждённый протокол
release fence / удержания буфера в закреплённой сборке CEF, либо завершение
GPU-to-GPU копирования в собственную текстуру до возврата callback. Второй
вариант не допускает CPU blit, но ожидание fence в UI callback нарушает
требование неблокирующего UI. Нельзя заменять это ожидание необоснованным
предположением о порядке разных GPU queues.

Источники для проверки закреплённой версии CEF:

- https://github.com/chromiumembedded/cef/blob/master/include/cef_render_handler.h
- https://github.com/chromiumembedded/cef/blob/master/include/internal/cef_types_linux.h
- https://github.com/chromiumembedded/cef/blob/master/include/internal/cef_types_win.h

Контракт также проверен в ветке CEF `7499`:
https://github.com/chromiumembedded/cef/blob/7499/include/cef_render_handler.h
SHA-256 прочитанного файла:
`42d437b327413609e188b7a0ee3cd54a13ad9e6a91faf7ac47c3f6df786a2003`.
Для воспроизводимой сборки нужна привязка SDK и исходников к commit SHA;
имя ветки и `latest` такой привязкой не являются.

До проверки этого контракта браузер должен отказываться от запуска контента.
Software OnPaint, RAM staging и `--no-sandbox` не являются fallback.

### Потеря графического контекста

Surface Lost / Outdated означает переинициализацию поверхности; устройство
может оставаться рабочим. Device lost требует нового adapter/device, затем
пересоздания всех GPU ресурсов и импорта новых кадров. CEF browser instances
при этом не пересоздаются. Размер 0×0 означает suspended, Timeout — пропуск
кадра. Out of memory требует управляемой остановки/освобождения ресурсов.

### DNS и WebRTC

Hickory resolver регулирует только обращения Rust. Chromium использует свой
network service: для принудительного DoH требуется отдельно настроенный
Chromium transport и ограничение исходящих сокетов его процессов средствами
ОС. Один resolver в Rust и список command-line switches этого не обеспечивают.
`disable_non_proxied_udp` ограничивает UDP, но не является полным запретом
STUN/TURN, включая TCP/TLS. Проверка — packet capture во всех процессах.

### Вкладки и квоты

CEF/Chromium может объединять страницы и frames в renderer processes.
Квота PID не равна квоте вкладки. Изоляция по вкладке требует подтверждённой
топологии процессов (включая OOPIF) или отдельного CEF host на вкладку.
Закрытие browser и завершение renderer подтверждаются событиями, а не
сменой enum. RAM не считается освобождённой до завершения процессов.
Активность WebSocket/WebRTC должна поступать из доверенного Chromium hook,
не из подменяемой JavaScript monkey patch. При неизвестной активности
discard запрещён. Восстановление URL и scroll не восстанавливает V8 heap,
формы и динамическое состояние сайта. Точный scroll требует подтверждения
после layout и не может гарантироваться для изменившегося документа.

### SQLite и RAG

WAL + synchronous=NORMAL защищает согласованность транзакций при исправном
диске/файловой системе, но последняя подтверждённая транзакция может быть
утрачена при отключении питания. Гарантия абсолютной сохранности неверна.
Векторный индекс ограничивается логическим размером; WAL, free pages и
bookmarks учитываются отдельно. Банковский blacklist не бывает полным;
сбор должен учитывать явную privacy policy, разрешения и DNS/IP результаты.

### AI и аудио

Pre-flight учитывает веса обеих моделей, KV cache, runtime overhead,
эмбеддинги и резерв браузера/GPU. Прогноз 15 токенов/с требует локального
benchmark; по объёму памяти скорость достоверно не выводится.
Kill-switch завершает всё дерево AI-процессов и ожидает подтверждение в
worker, затем очищает очереди токенов и Chrome-layer. Завершение процесса
инициирует освобождение памяти драйвером, не гарантирует его мгновенность.
Захват аудио подчиняется разрешениям ОС; обход системного consent запрещён.

## Матрица проверки

Linux Wayland/Vulkan, Linux X11/Vulkan и Windows 11/DX12 проверяются отдельно.
Нужны: GPU validation, suspend/resume, resize/minimize, forced device loss,
VA-API/DXVA diagnostics, packet capture DNS/WebRTC, OOM одного renderer,
IPC fuzzing, недоверенные origins, kill-switch во время генерации,
нулевое изменение viewport при открытии AI и длительный memory soak.
Успешный cargo check не подтверждает эти свойства.
