# SQLite worker и гибридный поиск

`ioncore-storage::Storage::open(path, dimensions)` создаёт отдельный OS thread,
который единолично владеет rusqlite connection. Cloneable handle отправляет
команды через `try_send` в очередь на 32 задания, payload ограничен по размеру
до enqueue (body 4 MiB, title/label 64 KiB, URL 8 KiB, vector 4096 float32),
ответы приходят через Tokio
oneshot. Full/Closed — явные ошибки; отмена future не отменяет уже принятую
транзакцию. Последний Drop handle закрывает очередь, worker завершает принятые
операции и закрывает БД. UI не делает join. `checkpoint()` служит barrier и
выполняет FULL WAL checkpoint; занятый reader возвращает Busy.

SQLite собран bundled с FTS5, sqlite-vec 0.1.7 статически зарегистрирован один
раз до открытия соединений; загрузка произвольных расширений не включена.
Каждое соединение проверяет `journal_mode=WAL`, устанавливает
`synchronous=NORMAL`, foreign keys, busy timeout 3 секунды и autocheckpoint 1000.
NORMAL допускает потерю последних commit при отключении питания, сохраняя
согласованность при исправной файловой системе. Нет обещания абсолютной durability.

Версия схемы — `user_version=1`, миграция выполняется транзакционно; будущие
версии и несовпадающая размерность embeddings отвергаются. Конкурентные первые
открытия сериализуют migration transaction; переход в WAL при SQLite BUSY
повторяется ограниченно на worker. Размерность 1–4096
фиксируется при создании БД. Таблицы: pages (URL, title, body), history (визиты),
bookmarks; FTS5 external-content index и vec0 float32 Euclidean index.
Триггеры поддерживают FTS5 при insert/update/delete; обновление content удаляет
старый embedding, запись нового выполняется в одной транзакции с визитом.
Удаление страницы удаляет history, bookmark и embedding. Любая ошибка откатывает
все изменения. Embeddings проверяются на размерность и finite values, передаются
как little-endian float32 blobs без SQL interpolation.

Поиск берёт до min(4 × limit, 400) кандидатов из каждого индекса; limit 1–100.
FTS5 использует bm25, vec0 — distance. Итоговый RRF score:
`sum(1 / (60 + rank))`, rank начинается с 1. Сортировка score descending, затем
page id; bm25 и distance не складываются. Пустая ветка поиска допустима.
Пользовательские FTS tokens заключаются в кавычки, операторы не исполняются.

Тесты проверяют RRF ranks, WAL reopen, schema/dimension rejection, integrity,
некорректные vectors, concurrent first-open, triggers, rollback при SQLite
ABORT и каскадное удаление.
Отдельный subprocess-тест завершает writer без Drop/close/checkpoint и проверяет
восстановление committed WAL, FTS5 и vec0 при reopen (не имитация потери питания).
Дисковая квота/eviction, backup, privacy/origin
policy и подключение к browser history ещё требуют интеграции. Модуль не
записывает страницы сам: разрешённый контент передаёт доверенный вызывающий код.
