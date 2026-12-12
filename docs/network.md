# Сеть: реализованный модуль и граница Chromium

`ioncore-net` использует Hickory 0.26.4, HTTP/2 DoH, rustls/ring и WebPKI
корни. `DohEndpoint` принимает TLS hostname и 1–8 заранее известных IP.
Конфигурация содержит только HTTPS/443 `/dns-query`; system-config feature
отключён, hosts file и TCP fallback отключены. Нет libc-resolve для bootstrap.
До 32 одновременных запросов, timeout 3 секунды на попытку, одна попытка,
cache 256 записей. Ошибка TLS/DoH возвращается вызывающему без plaintext fallback.
Обработку IDN вызывающий выполняет до передачи endpoint hostname (ASCII).

`EgressPolicy` запрещает TCP/UDP destination 53, стандартные STUN/TURN
3478/5349 и 19302–19309 до создания сокета. UDP API отдаёт только connected
peer с приватным сокетом. Произвольный код, создающий собственные сокеты,
этим Rust API не ограничен. DNS-over-TLS и сторонние DNS APIs модуль не использует.

В `config/network/` подготовлены:

- nftables template для выделенного browser UID, IPv4 и IPv6, всех его процессов;
- Windows Firewall helper для явного списка browser/subprocess exe, обоих протоколов;
- managed Chromium policy с DoH `secure` и ограничением UDP WebRTC;
- startup resolver rule для закреплённого bootstrap IP DoH endpoint без system DNS;
- желаемая deny policy для PeerConnection/STUN/TURN, включая TCP/TLS.

Конфигурации не установлены в ОС и не загружаются текущим бинарником. Нельзя
запускать Chromium и считать его изолированным только по наличию этих файлов.
Нужны launcher, применение правил до запуска дочерних процессов, проверка
покрытия всех executable/UID и отказ от запуска при ошибке policy deployment.
`chromium-args.txt` закрепляет DoH hostname за provisioned IP, сохраняя TLS SNI
и проверку имени и не запрашивая его через plaintext system DNS. Этот startup
аргумент и managed policy ещё не подключены к CEF. CEF потребует собственного
подключения policy/preferences; поведение обычного Chrome policy loader не
предполагается.
Правила UID/exe не блокируют DNS, делегированный системному broker (например,
Windows DNS Client service). Такой обход также нужно запретить в Chromium;
проверять только пакеты, отправленные browser PID, недостаточно.

Полный запрет WebRTC должен выполняться доверенным Chromium hook при создании
PeerConnection. Пустой ICE list/JS override не защищает от страницы, а
`disable_non_proxied_udp` не запрещает TURN TCP/TLS на 443. Port filtering —
дополнительный слой. До подключения hook и packet capture в browser/network/
renderer processes полный запрет STUN/TURN не подтверждён.

Тесты проверяют отсутствие plaintext transports в конфигурации, IPv4/IPv6
socket denial, фактический TLS ClientHello на локальном DoH peer и ошибку при
оборванном TLS. Успешный запрос публичного DoH, certificate failure и packet
capture всех процессов входят в дальнейшую интеграционную приёмку.

Опциональный live smoke: `cargo run -p ioncore-net --example doh_lookup --locked`.
Сеть в обычных unit-тестах не требуется. На Linux live smoke успешно выполнил
lookup `example.com.` через TLS к `1.1.1.1:443` с проверкой `cloudflare-dns.com`.
