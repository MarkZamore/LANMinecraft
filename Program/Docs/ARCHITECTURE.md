# Как устроен LANMinecraft

## Нативный кандидат 559

Ветка `codex/launcher-rust` сохраняет ниже устройство эталона. [Точка входа](../../Rust/crates/launcher/src/main.rs) обрабатывает специальные режимы до захвата единственного экземпляра, подготавливает компоненты и передаёт HWND [модулю desktop](../../Rust/crates/desktop/src/lib.rs). [Контроллер](../../Rust/crates/launcher/src/app.rs) владеет моделью и настройками. Окно отправляет ему события и получает снимки модели. Ожидание сети, установка, проверка файлов и процессы отделены от потока Win32.

Пакеты `lm-io`, `lm-bootstrap`, `lm-fonts`, `lm-desktop`, `lm-packs`, `lm-runtime`, `lm-worlds` и `lm-steam` собираются вместе с `lanminecraft` в одном [workspace](../../Rust/Cargo.toml). Канал обновления, жизненный цикл и связи модулей приведены в [матрице реализации](RustMigration/IMPLEMENTATION.md). [Журнал](RustMigration/STATUS.md) содержит ссылки на проверенные версии, решения и результаты.

Лаунчер собирается как один проект WPF. Папки C# обозначают владельца поведения. Сборки игры и общие поставляемые компоненты разрабатываются в своих репозиториях.

| Область в Program | Точка входа и ответственность | Первые проверки |
| --- | --- | --- |
| Корень и UI | App и MainWindow показывают интерфейс, передают команды и отображают состояние. UI декодирует фон и значки из файлов, проверенных нативным загрузчиком. | WindowCanvasTests, DesignTokensTests |
| Session | LauncherSession собирает сервисы и завершает операции перед их освобождением. | StartupPreparationPriorityTests, LauncherSessionTests |
| Launch | PlayLaunchCoordinator готовит выбранную ревизию и передаёт её хеш и подготовленные данные игровому процессу. PackPreparationDownloadService объединяет загрузки сборки и её внешних файлов. MinecraftProcessService владеет запуском и наблюдением за процессом. | PackPlayFreshManifestTests, PackPreparationDownloadTests, MinecraftLaunchFailureTests |
| Packs/Catalog | PackCatalogService определяет карточки и готовность к запуску. OfflineCatalogSeed открывает локальные архивы карточек. | PackCatalogStagedStartupTests, CatalogSourceMarkerTests |
| Packs/Sources | PackSourceResolver выбирает источник установки по состоянию каталога, локальной записи и прежним идентификаторам сборки. PackCatalogIndex читает опубликованный индекс и встроенный снимок. | CatalogSourceMarkerTests, PackCatalogAuthorityTests, PortablePackSyncServiceTests |
| Packs/Installation | PortablePackSyncService подготавливает и применяет проверенный снимок. Доступ к установленной папке согласуют синхронизация, подготовка запуска, импорт, удаление, миграция и обслуживание. | PortablePackSyncServiceTests, BuildRemovalServiceTests, PackRenameMigrationTests |
| Runtime | Java, загрузчики, общие библиотеки, компоненты и подготовка локального ИИ. PackRuntimeReceipt читает и записывает квитанцию игрового рантайма для запуска, обслуживания и диагностики. | ManagedComponentServiceTests, PackRuntimeStateTests, SharedRuntimeStoreTests |
| Worlds/Storage и Worlds/Transfer | Хранилище владеет сохранениями и профилями. WorldTransferService согласует передачу, WorldTransferStorage устанавливает принятый мир, TransferPacing оценивает ход передачи. Журнал помогает восстановиться после сбоя. | WorldTransferHandshakeTests, WorldTransferLifecycleTests, WorldTransferArchiveTests, TransferPacingTests |
| Steam | Загрузка проверенной DLL Steam, сессия, идентичность, транспорт и маршрутизация. Потребители передают данные через IPeerTransport и зарегистрированные обработчики протоколов. | SteamBootstrapTests, PeerConnectionRouterTests, SteamIdentityServiceTests |
| Infrastructure, Settings, Maintenance, Updates, Diagnostics | Пути, атомарная запись, настройки, уборка, обновление EXE и поддержка. GuardedFileSystem выполняет общие операции с файлами через проверенные дескрипторы Windows. Нативный Bootstrap работает перед WPF. | PortabilityTests, LauncherStorageCleanupTests, FunctionalAuditTests, NativePortableHostTests |

Время игры хранится в `Minecraft/Personal/time.json`. В объекте JSON каждому имени репозитория сборки из библиотеки соответствует целое число миллисекунд, например `{"Better-Vanilla": 13440000}`. После подтверждения запуска отдельный нативный наблюдатель сохраняет время до завершения игры, включая работу с закрытым лаунчером. Время личных сборок не записывается. Уборщик удаляет прежний файл `time` из корня `Personal`. Файл `time.json` можно редактировать и переносить при закрытой игре и лаунчере.

Текущий журнал лаунчера, его архивы и транскрипты Steam находятся в `Minecraft/Personal/Logs`. Уборщик удаляет журналы старой структуры из корня `Personal` и ограничивает архивы в `Logs` семью днями и общим объёмом 16 МиБ.

После успешной сетевой проверки каталога лаунчер удаляет из `time.json` записи репозиториев, которых в нём больше нет. Наблюдатель не восстанавливает уже удалённую запись, а при использовании офлайн-кеша история сохраняется.

Для адресного прогона подготовьте зависимости по [инструкции тестов](../../Program.Tests/TESTING.md) и передайте имя класса в фильтр dotnet test. Полный обязательный профиль выпуска запускается через Test-Launcher.ps1.

## Карта исходников

После каждого успешного выпуска лаунчера из `main` GitHub Actions строит карту из коммита этого выпуска. В артефакте `graphify-<SHA коммита>` лежат `graph.json` и `source.json` с перечнем исходных деревьев и контрольной суммой. Для чистого checkout загрузите и проверьте карту в PowerShell из корня проекта.

```powershell
gh run download --name "graphify-$(git rev-parse HEAD)" --dir graphify/release
pwsh -NoProfile -File ./graphify/Update-Graphify.ps1 -ReleaseArtifact -Check
graphify query "PlayLaunchCoordinator" --graph graphify/release/graph.json --budget 800
```

Для карты рабочей копии установите `uv tool install graphifyy==0.9.111`. В карту входят отслеживаемые файлы из `Program`, `Program.Tests`, `tools`, `.github` и новые неигнорируемые файлы из `Program` и `Program.Tests`. В любом каталоге исходников дополнительно учитываются `*.rs`, `Cargo.toml` и `Cargo.lock`, включая новые файлы до коммита. Релизная карта использует только файлы коммита. Данные игроков, артефакты, LocalSources, вывод Graphify и каталоги target исключены.

Для каждого поиска по рабочей копии выполняйте из корня проекта команду

```powershell
pwsh -NoProfile -File ./graphify/Query-Graphify.ps1 "PlayLaunchCoordinator" -Budget 800
```

Перед запросом скрипт сверяет исходники и контрольную сумму карты. Если карта отсутствует, повреждена или устарела, скрипт пересобирает её и повторяет проверку. При ошибке запрос не выполняется. Одновременные запросы из одной рабочей копии выполняются по очереди. Между запросами фоновых процессов нет.

Для ручной пересборки используйте первую команду, для проверки без изменений — вторую.

```powershell
pwsh -NoProfile -File ./graphify/Update-Graphify.ps1 -WorkingTree
pwsh -NoProfile -File ./graphify/Update-Graphify.ps1 -WorkingTree -Check
```

Команда без дополнительных параметров пересобирает отслеживаемый снимок `graphify/graph.json` из `origin/main`. Во всех режимах перепроверяйте найденные вызовы по коду. Если проверка карты не прошла, используйте `rg` по исходникам.

## Исходники сборок и установка

LocalSources содержит отдельные рабочие репозитории пакетов из актуального каталога GitHub, LANMinecraft Components и e4steam. При продолжении работы сверяйте origin и текущую ветку. Источник списка — ветка pack-catalog, а не встроенный снимок библиотеки. Папки сборок названы по каталогу. Редактируйте публикуемую сборку в её рабочей копии. Для экспериментов используйте отдельную личную сборку. Параметры генераторов вроде --packs-root указывают на исходники явно.

LANMinecraft.exe ищет установку рядом с собой. Следующие пути являются частью формата переносимой установки:

| Путь | Данные и владелец |
| --- | --- |
| Minecraft/Packs | Установленные копии. Синхронизация владеет файлами опубликованного манифеста. Состав личной сборки и добавленные пользователем разрешённые архивы принадлежат игроку. |
| Minecraft/Launcher | Закреплённые компоненты, Java, общие рантаймы, каталог и кеши. Уборщик действует по правилам конкретного кеша. |
| Minecraft/Personal | Настройки, экземпляры, журналируемые операции, конфликты и локальная диагностика. Временные загрузки и длительно хранимое состояние разделены. |
| Minecraft/Worlds | Сохранения. Ссылка saves игрового экземпляра указывает только на папку миров соответствующей сборки. |

В Launcher папка Bootstrap содержит приложение и зависимости нативного старта, а Temp и DotNetBundles обслуживает загрузчик. PackRuntimes хранит состояние игровых рантаймов по сборкам. LauncherRuntime — совместимый кеш старого извлечения лаунчера. JavaRuntimes и Shared переиспользуются разными сборками. В Personal папка Temp содержит временные данные игры и загрузок. PackRenames, ProfileTransactions, Transfers и Backups нужны для восстановления после прерывания и хранятся отдельно от Temp.

Версия структуры записывается в файле `Minecraft/Launcher/.storage-layout.json`. Значение `schemaVersion` 1 означает, что прежние `Runtimes` и `Runtime` перенесены безопасно или отсутствовали. Пока перенос отложен, сохраняются старые данные и доступ к проверенным локальным копиям. Новая установка и установка с завершённым переносом используют `PackRuntimes` и `LauncherRuntime`. Подробнее см. [версия структуры Minecraft](../../tools/PORTABILITY.md#версия-структуры-minecraft).

Структура установки определяет расположение файлов. Манифесты и квитанции установки по-прежнему определяют, какие файлы поставки можно проверить или восстановить. Миры, профили игроков, настройки и файлы личных сборок сохраняются при переходе.

Для нового пути долговременных данных добавьте запись к правилам владения LauncherStorageLayout. Тест проверяет, что каталоги, которые выдаёт AppPaths, защищены от общей уборки. Прерванные операции воспроизводите на изолированном стенде через журнал, сохраняя миры, конфликтующие файлы и резерв отправителя при неопределённом результате передачи.
