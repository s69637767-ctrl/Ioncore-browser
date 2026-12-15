# Ioncore Browser

Нативный браузер для Windows 11 и Linux Wayland/X11: Rust, CEF OSR,
wgpu (Vulkan / DirectX 12), tokio, rayon и изолированный mistral.rs.

Бинарник открывает профиль с Hickory DoH и SQLite, затем нативное окно с wgpu.
Интеграция с Chromium проверяется в отдельных стендах CEF для Linux/X11.
В основном окне пока нет навигации по сайтам.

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

## Профиль и сеть

`--profile DIR` выбирает каталог для [истории и закладок](docs/storage.md).
`--private` полностью отключает доступ к SQLite, даже если профиль уже существует.
`--profile-check` проверяет профиль без окна и выводит только признаки наличия
истории, закладок и векторов. В обычном режиме он создаёт БД, если её ещё нет.

```sh
cargo run -p ioncore --locked -- --profile-check --profile ./profiles/demo
cargo run -p ioncore --locked -- --profile-check --profile ./profiles/demo --private
cargo test -p ioncore --locked --test profile
cargo test -p ioncore-net --locked --features cef-doh
```

[Проверка DoH в CEF](docs/network.md) требует [патча Chromium](native/patches/strict_doh.patch).
Системные правила сети автоматически не устанавливаются.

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

Consumer DMA-BUF/Vulkan и DXGI/DX12 реализован. Linux import проверен с
синтетическим GPU producer; настоящий CEF требует расширения удержания буфера
и readiness fence по [контракту FrameLease](docs/cef-frame-lease.md).
Закреплённые исходники и подготовка native build:
[docs/cef-native-build.md](docs/cef-native-build.md).
