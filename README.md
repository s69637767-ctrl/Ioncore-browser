# Ioncore Browser

Нативный браузер для Windows 11 и Linux Wayland/X11: Rust, CEF OSR,
wgpu (Vulkan / DirectX 12), tokio, rayon и изолированный mistral.rs.

На Linux/X11 сборка с feature `cef-shell` встраивает CEF OSR в основное окно:
accelerated paint проходит через lease-конвейер в wgpu, а вкладки, адресная
строка, подсказки истории и закладки используют SQLite. Обычная сборка без
этой feature не запускает Chromium и оставляет профиль, surface smoke и
графический worker. Требования к подготовленной сборке CEF описаны в
[docs/cef-native-build.md](docs/cef-native-build.md).

## Проверка

```sh
cargo check --workspace --all-targets --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Для shell с Chromium дополнительно:

```sh
cargo clippy -p ioncore --features cef-shell --all-targets --locked -- -D warnings
cargo test -p ioncore --features cef-shell --locked
```

Версия Rust закреплена в `rust-toolchain.toml`. `Cargo.lock` хранится в Git.
CEF SDK, модели и личные данные в репозиторий не попадают.

Порядок реализации и критерии приёмки: [docs/architecture.md](docs/architecture.md).
Фактическая готовность подсистем: [docs/status.md](docs/status.md).

## Профиль и сеть

`--profile DIR` выбирает каталог для [истории и закладок](docs/storage.md).
`--private` полностью отключает доступ к SQLite, даже если профиль уже существует,
а также запись истории и закладок и подсказки в адресной строке.
`--profile-check` проверяет профиль без окна и выводит только признаки наличия
истории, закладок и векторов. В обычном режиме он создаёт БД, если её ещё нет.
В `--private` также отключены правила стилинга, AI-запросы, очистка истории и
подсказки истории.

```sh
cargo run -p ioncore --locked -- --profile-check --profile ./profiles/demo
cargo run -p ioncore --locked -- --profile-check --profile ./profiles/demo --private
cargo test -p ioncore --locked --test profile
cargo test -p ioncore-net --locked --features cef-doh
```

[Проверка DoH в CEF](docs/network.md) требует [патча Chromium](native/patches/strict_doh.patch).
Основное окно с feature `cef-shell` устанавливает DoH-хук до `CefInitialize` и
прерывает запуск, если Chromium net отверг обработчик. Системные правила сети
автоматически не устанавливаются.

## Графика

Реализован отдельный графический worker wgpu с GPU-композитором и политикой
восстановления поверхности/устройства. Проверка инициализации реального GPU:

```sh
cargo run -p ioncore-render --example gpu_probe --locked
```

Проверка native surface, resize и восстановления Lost/Outdated в debug build:

```sh
cargo run -p ioncore --locked -- --surface-smoke
cargo run -p ioncore --locked -- --surface-smoke --x11
```

## Браузерный shell

Сборка и аппаратный smoke на Linux/X11 требуют Chromium/CEF, собранный с
[патчами Ioncore](native/patches/README.md), а также `python3` с Pillow и
шрифтом DejaVuSans для атласа оболочки; пути задаются `IONCORE_NATIVE` и
`IONCORE_CEF_OUT`. Native glue собирается `build.rs` из `native/cef_shell/`.

```sh
cargo build -p ioncore --release --locked --features cef-shell
cargo run -p ioncore --locked --features cef-shell -- \
  --browser-smoke https://example.com/ --x11
```

`--browser-smoke [URL]` (по умолчанию `https://example.com/`) открывает окно,
ждёт завершения загрузки активной вкладки с HTTP(S) URL, принятого
lease-защищённого accelerated paint и подтверждённого lease completion, печатает
результат и штатно закрывает CEF, профиль и GPU worker. Без feature
`cef-shell` команда завершается ошибкой. Окно использует X11; вкладки
переключаются мышью, адресная строка нормализует URL или поисковый запрос,
доступны Назад/Вперёд/Обновить, `Ctrl+L/T/W/D/R`, `Alt+Left/Right`,
`Ctrl+Tab/Shift+Tab`, `F5` и клавиши редактирования адресной строки. Страницы и
оболочка показывают только lease-backed accelerated paint; software paint и
нарушение lease завершают работу fail-closed.

Этап 5 добавил в shell:

- X11 clipboard для редакторов и страницы: `Ctrl+C/X/V/A`; выбор `CLIPBOARD`
  обслуживает отдельный поток через bounded-каналы и не блокирует UI;
- popup-ссылки открываются новой вкладкой, кнопка Downloads (`Ctrl+J`) и
  панель показывают прогресс и итог загрузок в `~/Downloads`
  (`IONCORE_DOWNLOAD_DIR` задаёт каталог);
- кнопка Clear (`Ctrl+Shift+Delete`) сбрасывает историю (вне `--private`) и
  асинхронно очищает кэш/куки CEF с безопасными cache-подкаталогами;
- панель AI (`Ctrl+G`) создаёт доменное CSS/JS-правило через
  OpenAI-совместимый `/chat/completions` поверх строгого DoH `HttpsClient`.
  Нужны `IONCORE_AI_ENDPOINT`, необязательные `IONCORE_AI_MODEL`
  (по умолчанию `gpt-4o-mini`) и `IONCORE_AI_API_KEY`; модель должна вернуть
  JSON `{"css":"...","js":"..."}`. Правила хранятся в SQLite вне `--private`,
  наследуются по суффиксу домена, включаются/удаляются из панели и
  инъецируются как `<style id="ioncore-rule-style">` и
  `<script id="ioncore-rule-script">` после загрузки страницы;
- подсказки истории используют локальную модель `all-MiniLM-L6-v2` из
  `IONCORE_EMBEDDING_MODEL_DIR` (или `$XDG_DATA_HOME/ioncore/models/all-MiniLM-L6-v2`)
  с файлами `model.safetensors` и `vocab.txt`; инференс выполняется в
  отдельном потоке с bounded-очередью. Если модель не установлена,
  используется прежний детерминированный trigram-hash fallback на 384
  измерения. Файлы модели в репозиторий не входят.

Ограничения текущего shell: поддерживается только Linux x86-64, X11 и
ASCII-ввод с клавиатуры (IME/не-ASCII не пробрасываются), Windows/DX12-путь и
Wayland не проверены. Подробности и результаты аппаратной проверки — в
[docs/status.md](docs/status.md).
