# Ioncore Browser

Нативный браузер для Windows 11 и Linux Wayland/X11: Rust, CEF OSR,
wgpu (Vulkan / DirectX 12), tokio, rayon и изолированный mistral.rs.

Проект находится на этапе реализации. Текущий бинарник — bootstrap,
не готовый браузер. Наличие интерфейса или policy-типа само по себе не
означает, что соответствующая системная изоляция уже действует.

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
