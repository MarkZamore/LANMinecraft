# Steam, идентификация игроков и уведомления

Сверка выполнена с LANMinecraft 558. Контрольная сумма SHA-256 эталонного `LANMinecraft.dll` равна `12C95A99774A32B86B987EB42DDB6CA5A425F3D472E1857C46BE10288C8D8C15`. Для получения контрольных значений вызваны чистые функции 558 с искусственными входными данными. Вход в Steam и отправка друзьям для этого не нужны.

## Эталон

Для SteamID64 `76561198000000001` и ника `Bridge_test` зафиксированы следующие результаты.

| Функция из версии 558 | Ожидаемый результат |
| --- | --- |
| SteamIdentityDerivation.DeriveMinecraftUuid | `6ed27e4a-4a65-58a0-86d5-7e1c41f1701c` |
| E4steamIdentity.ProfileUuid | `ba089697-3518-39be-975e-9b80d0248411` |
| LegacyPlayerIdentity.NativeName | `s00kxuogt5na4h` |
| SHA-256 от UTF-8 результата SteamIdentityService.CreateSessionToken | `B5E6439070B930BC80D1EABCEB8959FD1DD733BC55EE72A24D570F2C5F86FE43` |
| SteamPresenceCodec.Encode и PortableProtocol.WriteJsonAsync | 322 байта. SHA-256 всего кадра равна `54DC9DE3AD567180BA86A2BA5980E9C2D2685ABCA1D1C72FBEA0B53C4205B0E7` |

В последней строке задано состояние `hosting`, имя сборки `" Тестовый мир "`, хеш `DD01`, выпуск 558, протокол диагностики 12. Оставлены стандартные значения остальных полей. Для сериализации использованы веб-настройки System.Text.Json. В длину кадра входят четыре байта заголовка в сетевом порядке. В Rust соответствующие проверки находятся в `identity.rs` и `presence.rs`.

## Границы ответственности

- `Online` владеет циклом обработки Steam, публикацией статуса и каталогом друзей. Разрыв с серверами, закрытие клиента и смена пользователя обрабатываются отдельно. Игровой туннель обслуживает Java-компонент e4steam.
- `native.rs` загружает Steamworks 1.60 x64 только по абсолютному пути. Размер DLL составляет 300392 байта, SHA-256 равна `1add7f151fa644870a735ae86e68d1f019f296130d8e7c0a7ed3ecc7482dccbc`. Изменение поставки требует повторной сверки размеров и смещений структур, сигнатур и списка экспортов. Код привязан к этой версии SDK.
- Входящее подключение требует действительного SteamID64 и дружбы на этапе приёма и после соединения. Отправитель каждого сообщения проверяется по метаданным SDK. Поля заголовка и имя игрока сами по себе не предоставляют доступ.
- `transport.rs` обрабатывает порт 35656, двусторонний поток и маршрутизацию первого кадра. Протоколы Hello и Skin обрабатываются сервисом. Передачи миров, сборок, меток и отчётов направляются контроллеру. Запросы на приём мира и сборки требуют подтверждения игрока.
- `reports` готовит архив по запросу игрока. Он содержит очищенные логи, диагностическую информацию о сборке, модах, мирах и сокетах процесса лаунчера. Проверка версии Java использует проверенный дескриптор и локальную квитанцию. Содержимое отправляется после подтверждения `Accepted`, успешная установка подтверждается `Stored`.
- `notices` обслуживает Java-рендерер через `Launcher/NoticeOverlay/Sessions`. Обязательны точное время старта процесса, совпадающий PID, полноэкранное окно на переднем плане, свежий heartbeat, шрифт Roboto и поддерживаемый backend. В остальных случаях уведомление возвращается интерфейсу. Временные данные не выносятся из дерева Minecraft.
- Сервис скинов обслуживает PNG на IPv4 loopback. Реестры Java читаются и обновляются в Personal. Старым клиентам адрес выдаётся после готовности PNG.

## Проверки из корня рабочей копии

Для рабочей сессии используется единый каталог сборки, подготовленный владельцем стенда.

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'artifacts/agent-runs/rust-migration/target'
cargo test --locked --manifest-path Rust/Cargo.toml -p lm-steam
cargo clippy --locked --manifest-path Rust/Cargo.toml -p lm-steam --all-targets -- -D warnings
cargo run --locked --manifest-path Rust/Cargo.toml -p lm-steam --example verify_native -- "$(Resolve-Path 'LocalSources/LANMinecraft Components/Program/Native/steam_api64.dll')"
cargo test --locked --manifest-path Rust/Cargo.toml -p lanminecraft --bin LANMinecraft maintenance::
cargo test --locked --manifest-path Rust/Cargo.toml -p lanminecraft --bin LANMinecraft online::
```

Пример `verify_native` проверяет файл и разрешает экспорты без инициализации Steam API. Тесты используют локальное TCP-соединение для PNG, служебные файлы внутри отдельного каталога теста, имитацию кадров и подтверждений. Результаты и границы проверок приведены в [сводке](../../../Program/Docs/RustMigration/STEAM-CHECKS.md).
