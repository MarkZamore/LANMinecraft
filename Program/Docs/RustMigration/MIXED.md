# B08. Совместимость уборки с версией 558

30 декабря 2026 года, рабочая копия поверх `9e4477d`, Rust 1.99.1 MSVC x64, PowerShell 7.7.0 для вызова эталона. Использована опубликованная `LANMinecraft.dll` версии 1.0.558.0 с SHA256 `12c95a99774a32b86b987eb42ddb6ca5a425f3d472e1857c46be10288c8d8c15`.

| Исходная структура и настройки | После трёх SweepRoot и UpdateTransfers из 558 | После каждого из двух prestart и maintain Rust |
|---|---|---|
| Rust, Settings::save | 83 из 83 файлов идентичны | 83 из 83 |
| 558, AppPaths.Ensure, TryRecordCurrentSchema и SettingsService.Save | 83 из 83 | 83 из 83 |

[Тест](../../../Rust/crates/launcher/src/maintenance/tests/mixed.rs) сравнил пути и байты, отдельно проверил цель настоящей NTFS-ссылки `saves`, выбор сборки и мира, имя, скин и чтение `time.json` с суммой 157 033 мс. В снимок вошли личные моды и ZIP, пресет управления, файлы миров и профилей, кеши, `Backups`, `Transfers`, `PackRenames`, `ProfileTransactions`, `PackConflicts`, конфликты точек, резервный EXE и просроченная загрузка при наличии журнала `Updates/install-journal.json`. Большинство файлов содержат синтетические метки. Проверяется сохранность при уборке, без запуска игры, загрузки архивов и выполнения транзакций.

* [Эталон](../../../Rust/crates/launcher/src/maintenance/tests/Sweep-558.ps1) вызвал `RunStep` у 558. В ServiceRoot, LauncherRoot и PersonalRoot исчезли соответственно 1, 1 и 3 контрольные записи, включая пустую папку. На шаге UpdateTransfers удалений нет. Rust обработал прерванный checkpoint 558 и удалил контрольный `Launcher/standalone-jvmargs.txt`.
* 558 удаляет неизвестные записи непосредственно под `Personal`. Это подтверждено на невыпущенном пути `.terrafirma-rename.link.json`. [Действующий путь](../../../Rust/crates/packs/src/migration/aliases.rs) `Personal/PackRenames/terrafirma-saves.json` сохранился. Произвольный `Personal/Skin/avatar.png` тоже удаляется версией 558. Обе реализации при выборе скина запоминают путь к исходнику. Сами папку `Skin` они не создают. После выбора такого PNG 64×32 средствами Rust две дополнительные уборки Rust сохранили путь, SHA256 и байты, новых файлов не появилось.
* При неизвестной схеме 2 вызов `LauncherStorageCleanup.Run` версии 558 отложил работу, Rust вернул ошибку уборки. В обоих сценариях сохранились 85 из 85 файлов. Для схемы 1 проверялись указанные шаги 558, остальные этапы старого обслуживания в этот тест не входят.

## Повтор проверки

В зарегистрированном стенде `artifacts/agent-runs/rust-migration` с эталоном 558 в `reference` запускается следующая команда из корня проекта. Без `LM_SWEEP_558` выполняется только сценарий Rust. Сценарий с DLL требует совпадения SHA256 и создаёт отдельный каталог `mixed-qa` с проверкой владельца. PowerShell используется только в тестах.

```powershell
$run = Join-Path $PWD 'artifacts/agent-runs/rust-migration'
$env:CARGO_TARGET_DIR = Join-Path $run 'target'
$env:LM_SWEEP_558 = (Get-ChildItem (Join-Path $run 'reference') -File -Recurse -Filter LANMinecraft.dll | Select-Object -First 1).FullName
if (!$env:LM_SWEEP_558) { throw 'Нет DLL версии 558' }
cargo +1.99.1-x86_64-pc-windows-msvc test --manifest-path Rust/Cargo.toml --locked -p lanminecraft -- maintenance::tests:: --nocapture
```

Пройдено 15 из 15 тестов обслуживания. В выводе двух направлений стоит `real_558=true`. Отдельно прошли сценарий Rust без DLL, rustfmt и clippy для lanminecraft с `--all-targets --no-deps -- -D warnings`. Стенд `mixed-qa` удалён, остаток 0 байт.
