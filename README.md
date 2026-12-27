<div align="center">

# Пресетер — аппаратный ускоритель для Windows

**Бесплатный open-source фоновый ускоритель на Rust для локального запуска нейросетей (DirectML GPU / CPU) без лимитов браузера**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Rust-stable%20x64-000000.svg)]()
[![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011%20%C2%B7%20DirectML%20%26%20CPU-0078D6.svg)]()
[![Download Setup](https://img.shields.io/badge/%D0%A1%D0%BA%D0%B0%D1%87%D0%B0%D1%82%D1%8C-.exe%20v1.0.0-5B4BFF.svg)](https://preseter.ru/downloads/PreseterAcceleratorSetup.exe)

[Сайт Пресетер](https://preseter.ru) · [Раздел в Студии](https://preseter.ru/app/accelerator) · [Скачать установщик .exe](https://preseter.ru/downloads/PreseterAcceleratorSetup.exe) · [Релизы и SHA-256](https://github.com/preseter-ru/preseter-accelerator/releases) · [Безопасность](./SECURITY.md)

</div>

---

## Зачем нужен Ускоритель Пресетер

При пакетной обработке сотен фотографий в браузере (удаление фона, ИИ-увеличение ×2/×4) возникают системные ограничения WebAssembly и WebGPU: лимит памяти вкладки, нехватка VRAM и отсутствие аппаратного ускорения на части видеокарт.

**Ускоритель Пресетер (`Preseter Accelerator`)** работает в фоне в трее Windows и подключается к Студии **[Пресетер (preseter.ru)](https://preseter.ru)**:
- Переносит тяжёлые нейросетевые шаги напрямую на вашу видеокарту (**DirectML**: NVIDIA, AMD, Intel) или многопоточный процессор — в **2–30× быстрее** браузера на больших пачках.
- Написан на чистом **Rust** (`ort 2.0` + `DirectML.dll`), полностью открыт под лицензией **MIT** (без обфускации и скрытой телеметрии) и собирается воспроизводимо в GitHub Actions.
- В простое автоматически выгружает ONNX-воркер через **15 секунд**, освобождая **100% VRAM** и оставляя около **1–2 МБ** Working Set в памяти.

---

## Что поддерживается

| Возможность | Детали | Поддержка |
|---|---|---|
| **Видеокарты (DirectML)** | NVIDIA GeForce / RTX, AMD Radeon, встроенная графика Intel UHD / Iris Xe / Arc | Автовыбор дискретной GPU на ноутбуках с 2 GPU |
| **Процессор (CPU)** | Многопоточный ONNX Runtime CPU (автоматический резерв при отсутствии GPU) | Полная поддержка |
| **Нейросетевые задачи** | Удаление фона (`alpha-mask-png`) и ИИ-увеличение ×2/×4 (lossless `24-bit BMP` с zero-copy склейкой тайлов) | Все 10 моделей каталога Пресетер |
| **Самовосстановление** | 2-ступенчатый откат `DirectML → directml-safe → CPU` при сбое драйвера или TDR | Запоминание стабильного режима по видеокарте |
| **Синхронизация кэша** | Двусторонний обмен весами с браузером строго по `127.0.0.1` | 0 лишнего интернет-трафика |
| **Память в простое** | Автовыгрузка дочернего воркера через 15 с + `SetProcessWorkingSetSizeEx` | ~1–2 МБ WS / 0% VRAM |

> Изображения обрабатываются строго на вашем компьютере и никуда не отправляются. На публичных страницах `preseter.ru/tools` всегда работает только браузер — Ускоритель подключается исключительно к Студии (`/app/*`).

---

## Быстрая установка

### Способ 1 — Готовый установщик `.exe` (Windows 10 / 11 x64)
1. Скачайте актуальный установщик: **[PreseterAcceleratorSetup.exe](https://preseter.ru/downloads/PreseterAcceleratorSetup.exe)** (или из раздела [Releases](https://github.com/preseter-ru/preseter-accelerator/releases) вместе с контрольной суммой `SHA256SUMS.txt`).
2. Запустите установщик. Если Windows SmartScreen покажет предупреждение — нажмите **«Подробнее» → «Выполнить»**.
3. После установки откроется [раздел «Ускоритель» в Студии Пресетер](https://preseter.ru/app/accelerator) — нажмите **«Разрешить»** в запросе браузера на доступ к локальной сети.
4. Привязка выполнится автоматически. Далее программа тихо живёт в трее Windows и включается только во время обработки.

> **Code Signing:** Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/) (application in progress; see our [Code Signing Policy](./SECURITY.md#code-signing-policy)).

### Способ 2 — Сборка из исходного кода
Требования: [Rust (`rustup`)](https://rustup.rs/) (`stable-x86_64-pc-windows-msvc`), Visual Studio 2022 C++ Build Tools, и опционально [Inno Setup 6](https://jrsoftware.org/isinfo.php) + Node.js 20+ для сборки установщика:

```powershell
# Юнит-тесты (15 тестов)
cargo test --locked

# Release-сборка бинарника
cargo build --release --locked

# Сборка установщика (dist/PreseterAcceleratorSetup.exe + SHA256SUMS.txt)
node scripts/build-installer.mjs --standalone
```

---

## Безопасность и архитектура

```text
Браузер (https://preseter.ru/app/*)
        │  HTTP + SSE (строго 127.0.0.1:17845..17849)
        │  Origin allowlist + X-Preseter-Agent-Token + X-Preseter-Lease (Ed25519)
        ▼
Ускоритель Пресетер (Rust host, Win32 tray, ~1–2 МБ WS в простое)
        │  self-reexec (--worker --runtime onnx)
        ▼
Изолированный ONNX-воркер (ort 2.0 + DirectML.dll + CPU)
```

- **Только loopback `127.0.0.1`:** локальный сервер никогда не слушает `0.0.0.0` и недоступен из внешней сети.
- **Белый список Origin и CORS/PNA:** принимаются запросы только с `https://preseter.ru` (и локального dev-стенда `localhost:5173`); любые сторонние сайты получают `403 Forbidden`.
- **Авторизация до парсинга тела:** каждый защищённый маршрут проверяет 256-битный `X-Preseter-Agent-Token` timing-safe сравнением до чтения JSON/бинарного тела.
- **Подписанный серверный допуск (`Ed25519`):** запуск инференса (`POST /v1/jobs`) проверяет короткоживущий токен `X-Preseter-Lease` по встроенному публичному ключу.
- **Защита файловой системы:** строгая валидация ключей моделей, путей и `modelsDir` (запрещены `C:\Windows`, `Program Files` и path traversal), а скачивание весов разрешено только по HTTPS с доверенных доменов (`preseter.ru`, `huggingface.co`, `*.hf.co`, `hf-mirror.com`).

Подробнее см. в [SECURITY.md](./SECURITY.md).

---

## Тестирование и флаги запуска

```powershell
# 1. Встроенные юнит-тесты Rust
cargo test --locked

# 2. Комплексный стресс-стенд против запущенного агента (25 кейсов: безопасность,
#    Ed25519, крайние геометрии, все 10 моделей, конкурентность/отмены, кэш, soak + idle unload)
node scripts/stress-test.mjs --suite all
```

Флаги запуска для разработки и отладки:
- `--dev` — открывать `http://localhost:5173` вместо `https://preseter.ru` при привязке.
- `--no-tray` — консольный режим без иконки в трее (`Ctrl+C` для выхода).
- `--no-open` — не открывать браузер автоматически при первом старте.
- `--autostart` — тихий запуск вместе с Windows.

Ротируемые логи (до 2 МБ): `%LOCALAPPDATA%\PreseterAccelerator\logs\engine.log`.

---

## Лицензия

[MIT](./LICENSE) © [Пресетер (preseter.ru)](https://preseter.ru)
