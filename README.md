# Ioncore Browser

Нативный браузер для Windows 11 и Linux Wayland/X11: Rust, CEF OSR,
wgpu (Vulkan / DirectX 12), tokio, rayon и изолированный mistral.rs.

Проект находится на этапе реализации. Текущий бинарник открывает нативное
окно с wgpu surface; Chromium ещё не подключён. Наличие интерфейса или policy-типа
само по себе не означает, что соответствующая системная изоляция уже действует.

## Проверка

```sh
cargo check --workspace --all-targets --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Версия Rust закреплена в `rust-toolchain.toml`. `Cargo.lock` хранится в Git.
CEF SDK, модели и личные данные в репозиторий не попадают.

Порядок реализации и критерии приёмки: [docs/architecture.md](docs/architecture.md).
Фактическая готовность подсистем: [docs/status.md](docs/status.md).

Независимые модули этапа 3: [DoH и сетевая policy](docs/network.md),
[SQLite WAL, FTS5 и vector/RRF search](docs/storage.md). Они пока не подключены
к Chromium; системные ограничения сети не устанавливаются автоматически.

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

Consumer DMA-BUF/Vulkan и DXGI/DX12 реализован. Linux import проверен с
синтетическим GPU producer; настоящий CEF требует расширения удержания буфера
и readiness fence по [контракту FrameLease](docs/cef-frame-lease.md).
Закреплённые исходники и подготовка native build:
[docs/cef-native-build.md](docs/cef-native-build.md).
