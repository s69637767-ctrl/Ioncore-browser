# Патчи CEF и Chromium

## strict_doh.patch

Патч применяется отдельно к `chromium/src` на ревизии из
`native/cef-source-lock.json` после синхронизации исходников и до сборки.
При остановленном Ninja выполните из корня репозитория Ioncore следующие
команды для подготовленной по [инструкции](../../docs/cef-native-build.md)
компонентной сборки Linux.

```sh
export IONCORE_NATIVE=${IONCORE_NATIVE:-/home/kila/ioncore-native}
src="$IONCORE_NATIVE/chromium/src"
patch_file="$PWD/native/patches/strict_doh.patch"
git -C "$src" apply -p0 --check "$patch_file"
git -C "$src" apply -p0 "$patch_file"
git -C "$src" apply -p0 --reverse --check "$patch_file"
python3 tools/build_cef.py --root "$IONCORE_NATIVE" libcef libcef_dll_wrapper
```

Для уже пропатченного дерева достаточно обратной проверки. Сборка требует
`concurrent_links=1`, launcher запускает Ninja с `-j1 -l1`.
Порядок загрузки библиотек и проверка `ResolveHost` описаны в
[документации стенда](../../docs/network.md).

## CEF producer lease patch

`osr_producer_lease.patch` добавляет producer-side удержание accelerated OSR
кадров в закреплённый Chromium/CEF checkout. Это источник истины: CEF build
tree не переживает повторный `gclient sync`.

Проверено на закреплённых ревизиях из `native/cef-source-lock.json`:
`vim`-совместимый `patch -p0` применяет файл к чистому `chromium/src`
(включая создание трёх новых файлов) без fuzz.

## Установка

```sh
CEF_SRC=/path/to/chromium/src/cef
cp native/patches/osr_producer_lease.patch \
  "$CEF_SRC/patch/patches/osr_producer_lease.patch"
```

Затем добавить в `patches` файла `"$CEF_SRC/patch/patch.cfg"`:

```python
  {
    # Retain accelerated capture frames until the consumer proves release.
    'name': 'osr_producer_lease'
  }
```

И применить из `chromium/src`:

```sh
patch -p0 --batch --forward < cef/patch/patches/osr_producer_lease.patch
```

Обратная проверка на уже пропатченном дереве:

```sh
git apply --check -p0 --reverse cef/patch/patches/osr_producer_lease.patch
```

## Содержимое

- `FrameLeaseRegistry` (`components/viz/service/frame_sinks/video_capture/`):
  удерживает исходный `media::VideoFrame`, общая квота слотов и бюджет байт,
  состояния Retained/Submitted/Unused/Complete/Quarantined.
- `FrameSinkManagerImpl`: владение реестром, выдача сессий, реестр переживает
  capturers и уничтожается последним из связанных объектов.
- `FrameSinkVideoCapturerImpl`: удержание кадра до выдачи дескрипторов,
  отказ от доставки при исчерпании квоты, рост `generation` при смене пула.
- `DoneWithReleaseProof` в `frame_sink_video_capture.mojom`; `Done()` больше не
  доказывает завершение GPU.
- Native тесты `frame_lease_registry_unittest.cc` (8 тестов).

## Ограничения

CEF client API для release на базе `OnAcceleratedPaint` не добавлен: текущий
callback отдаёт handles только на время вызова. Поэтому CEF zero-copy interop
остаётся выключенным до появления этого API и прохождения аппаратной GPU
validation, lifetime/disconnect тестов с реальным consumer context и memory
soak.
