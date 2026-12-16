# Сеть и интеграция с Chromium

## Резолвер профиля

`ioncore-net` использует Hickory 0.26.4, HTTP/2 DoH, rustls/ring и WebPKI
корни. `DohEndpoint` принимает TLS hostname и 1–8 заранее известных IP.
Профиль использует `1.1.1.1:443` с проверкой имени `cloudflare-dns.com`.
`HttpsOnly` перед созданием соединения сверяет IP, HTTPS, порт, TLS-имя и
`/dns-query`. Функции system-config и чтения hosts отключены. При ошибке
TLS/DoH нет повторного запроса через TCP, UDP или системный резолвер.
Ограничения составляют 32 одновременных запроса, одну попытку с таймаутом
3 секунды, до 5 секунд на поиск адресов и 256 записей в общем кэше клонов.
IP-литералы возвращаются сразу. Доменные имена проходят IDNA-проверку.
Однокомпонентные имена, `.local`, `.localhost` и `.onion` отклоняются.

`EgressPolicy` запрещает TCP/UDP destination 53, 5353, 5355, стандартные STUN/TURN
3478/5349 и 19302–19309 до создания сокета. UDP API отдаёт только connected
peer с приватным сокетом. Произвольный код, создающий собственные сокеты,
этим Rust API не ограничен. DNS-over-TLS и сторонние DNS APIs модуль не использует.

## Проверка `ResolveHost` в Linux/X11

На закреплённой версии Chromium [патч](../native/patches/strict_doh.patch)
добавляет `ioncore_install_doh_v1` в `libnet.so`. Стенд устанавливает обработчик
перед `CefExecuteProcess` и `CefInitialize` и проверяет отказ при передаче
нулевого указателя или повторной установке. Без установки хука патч сохраняет
поведение Chromium по умолчанию. Сетевая служба стенда работает внутри хоста.

Для адресных запросов `HostResolverManager` оставляет только задачу
`SECURE_DNS`. Поток из `base::ThreadPool` вызывает обработчик через структуру
размером 799 байт. Он получает до 32 адресов IPv4/IPv6. Пустой или некорректный
ответ завершает запрос с `ERR_NAME_NOT_RESOLVED`. Для этого пути отключены
системные задачи, встроенные DNS-транзакции, hosts, mDNS и NAT64. Результат
возвращается через `WeakPtr` на исходную последовательность Chromium.

После [установки патча и сборки CEF](../native/patches/README.md#strict_dohpatch)
запустите из корня репозитория следующие команды.

```sh
native/cef_doh_probe/run.sh
native/cef_doh_probe/run.sh --live
```

Скрипт собирает Rust cdylib с `cef-doh` и C++ хост. В обоих запусках
`printer.local` должен завершиться ошибкой до вызова обработчика. Для
`example.com` первый запуск принудительно возвращает ноль адресов, второй
вызывает `ioncore_doh_lookup_v1` через Hickory и требует хотя бы один адрес.
Только второй запуск требует доступа к публичному DoH-серверу.
Песочница Linux включена. `libsandbox_linux_sandbox_services.so` загружается
до `libc` для работы `dlsym(RTLD_NEXT)`. Скрипт отклоняет ошибки `dlsym` в
логах и сохраняет результаты в `$IONCORE_NATIVE/validation/cef-doh-*`.

## Основное окно с CEF OSR

В сборке `ioncore` с feature `cef-shell` до `CefInitialize` вызывается
`ioncore_net::install_doh_hook()`, а Chromium запускается с
`NetworkServiceInProcess2`; если обработчик не установлен, приложение
завершает запуск до создания окна. CEF helper-процессы используют тот же
исполняемый файл (`browser_subprocess_path`), а кэш CEF по умолчанию лежит
в `$XDG_CACHE_HOME/ioncore/cef` или `$HOME/.cache/ioncore/cef`
(`IONCORE_CEF_CACHE` задаёт явный путь; в `--private` используется временный
каталог процесса). Кэш Chrome-контента отключён флагом
`UsePersistentCacheForCodeCache`.

Команда `--browser-smoke https://example.com/` проверяет загрузку страницы в
живом окне и проходит только после lease-backed accelerated paint и штатного
закрытия CEF; сеть для этого smoke должна быть доступна. Проверка smoke не
является packet capture и не устанавливает системные правила сети из
`config/network/`, поэтому границы раздела «Границы проверки» остаются в силе.
Отдельный DoH-хук не запрещает WebRTC/STUN/TURN и не ограничивает произвольные
сокеты renderer/GPU-процессов.

## AI-клиент поверх строгого DoH

`ioncore_net::https::HttpsClient` использует `DohResolver`, rustls/ring,
WebPKI-корни и SNI, запрещает редиректы, plaintext fallback и небезопасные
схемы, ограничивает размеры тела/заголовков и таймауты. `shell::ai` строит
OpenAI-совместимый запрос `POST {IONCORE_AI_ENDPOINT}/chat/completions` с
`IONCORE_AI_MODEL` (default `gpt-4o-mini`) и необязательным
`Authorization: Bearer $IONCORE_AI_API_KEY`; endpoint обязателен и должен быть
HTTPS. Ответ ограничен 512 KiB, извлечённое CSS/JS-правило — 200 KiB, промпт —
4096 символов. Ожидается JSON-содержимое `{"css":"...","js":"..."}` (допускаются
markdown fences). Запросы выполняются в storage-потоке через отдельный
current-thread Tokio runtime, не на UI-потоке. В `--private` AI-запросы
отключены. Сетевой доступ нужен только при явной генерации правила; unit-тесты
используют локальные TLS/DoH фикстуры и внешнюю сеть не требуют.

## Границы проверки

Каталог `config/network/` содержит шаблоны развёртывания.

- nftables template для выделенного browser UID, IPv4 и IPv6, всех его процессов;
- Windows Firewall helper для явного списка browser/subprocess exe, обоих протоколов;
- managed Chromium policy с DoH `secure` и ограничением UDP WebRTC;
- startup resolver rule для закреплённого bootstrap IP DoH endpoint без system DNS;
- желаемая deny policy для PeerConnection/STUN/TURN, включая TCP/TLS.

Конфигурации не установлены в ОС и не загружаются текущим бинарником или
стендом. Для развёртывания нужны применение правил до запуска дочерних
процессов, проверка покрытия всех executable/UID и отказ от запуска при ошибке.
Правила UID/exe не блокируют DNS, делегированный системному broker (например,
Windows DNS Client service). Такой обход также нужно запретить в Chromium;
проверять только пакеты, отправленные browser PID, недостаточно.

Полный запрет WebRTC должен выполняться доверенным Chromium hook при создании
PeerConnection. Пустой ICE list/JS override не защищает от страницы, а
`disable_non_proxied_udp` не запрещает TURN TCP/TLS на 443. Port filtering —
дополнительный слой. До подключения hook и packet capture в browser/network/
renderer processes полный запрет STUN/TURN не подтверждён.

`cargo test -p ioncore-net --features cef-doh --locked` проверяет выбор
транспорта, запрет портов IPv4/IPv6, ABI, TLS ClientHello, обрыв TLS и отказ
при несовпадении имени сертификата. Локальный сервер HTTP/2 проверяет SNI,
путь и тип запроса, возвращает A и AAAA. После остановки сервера повторный
запрос через клон резолвера использует кэш.

Опциональный live smoke: `cargo run -p ioncore-net --example doh_lookup --locked`.
Сеть в обычных unit-тестах не требуется. На Linux live smoke успешно выполнил
lookup `example.com.` через TLS к `1.1.1.1:443` с проверкой `cloudflare-dns.com`.
