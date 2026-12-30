# Steam и идентификация в Rust

Проверена рабочая копия ветки `codex/launcher-rust` на базе `c8e70fed`, Windows x64, Rust и Cargo 1.98.1. Эталон — LANMinecraft 558. [Код и контрольные значения](../../../Rust/crates/steam/README.md) соответствуют [матрице переноса](STEAM.md).

## Результаты

| Проверка | Результат | Что проверено |
| --- | --- | --- |
| `lm-steam` | 35 из 35 | UUID, старые профили, токен, правила ника, окружение Java, состояния сеанса, публикация статуса, сетевые кадры, скины, отчёты и уведомления |
| `LANMinecraft online::` | 4 из 4 | Имена сборки на диске, в каталоге и в протоколе. Получатели диагностики, формат запроса согласия и свободный канал после Probe |
| `verify_native` | Пройдено | Загрузка настоящей DLL Steamworks 1.60 x64 без инициализации API. Проверены абсолютный путь, размер, SHA-256 и наличие используемых экспортов |
| Clippy с `-D warnings` | Пройдено | Все цели пакета `lm-steam` и цели `lanminecraft` с `--no-deps` |

Проверки соединения используют имитацию кадров и событий. Для выдачи PNG тест открывает настоящий сокет на 127.0.0.1. Для уведомлений проверены служебные файлы, время запуска процесса, повторное использование PID и доступность обработчика Java. Тесты проверяют передачу уведомления обработчику, без оценки отрисовки внутри игры.

## Что проверять при изменениях

- В `native.rs`, `client.rs` и `online.rs` один поток владеет SDK. При смене аккаунта старые каналы закрываются. Публикация с UUID прежнего игрока отклоняется. Проблема локального HTTP-сервера скинов больше не прерывает подключение Steam.
- В `identity.rs` и `presence.rs` сверены UUID Minecraft и e4steam, три исторических профиля, имя legacy, контрольная сумма токена и 322-байтовый кадр 558. В контроллере статус и метаданные мира берут сохранённое имя. При первом нажатии «Играть» без ника запуск сохраняет пригодное имя из Steam.
- В `transport.rs` и `protocol.rs` соединение требует проверки дружбы и SteamID. Входящие сообщения сверяются с отправителем SDK. Hello и Skin обрабатывает сервис. [Контроллер](../../../Rust/crates/launcher/src/online.rs) направляет миры и метки в `lm-worlds`, личные сборки в `lm-packs`, отчёты в `lm-steam`. Закрытие окна отменяет запросы и будит ожидающие операции.
- В `reports.rs` и `report_logs.rs` проверены фильтрация чата и секретов, ограничения архива, отказ при чужом ID, опасном пути или повреждении и проверка подтверждений. Успех отправки требует ответа Stored с тем же идентификатором.
- Отдельная сверка кода запуска показала, что `RunningGame` оставляет Java работающей при закрытии окна. При повторном запуске контроллер читает действующие сеансы и возобновляет учёт времени. Этот вывод основан на чтении `app/launch.rs` и `runtime/src/process.rs`.

## Повтор из корня проекта

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'artifacts/agent-runs/rust-migration/target'
cargo test --locked --manifest-path Rust/Cargo.toml -p lm-steam
cargo test --locked --manifest-path Rust/Cargo.toml -p lanminecraft --bin LANMinecraft online::
cargo clippy --locked --manifest-path Rust/Cargo.toml -p lm-steam --all-targets -- -D warnings
cargo clippy --locked --manifest-path Rust/Cargo.toml -p lanminecraft --all-targets --no-deps -- -D warnings
cargo run --locked --manifest-path Rust/Cargo.toml -p lm-steam --example verify_native -- "$(Resolve-Path 'LocalSources/LANMinecraft Components/Program/Native/steam_api64.dll')"
```
