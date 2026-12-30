# Локальный мир Better Than Wolves для проверки Rust

Этот сценарий использует проверенный [агент сборки](https://github.com/MarkZamore/Better-Than-Wolves/blob/11d687e87dd41c99cd5126fd7dadd77e8efe5c1e/tools/runtime-qa/BtwQaAgent.java) для Minecraft 1.6.4, Legacy Fabric 0.18.2 и Java 17. Игру запускает только владелец зарегистрированного стенда через [тестовый контроллер Rust](../../../Rust/crates/runtime/src/qa_agent.rs). Ни сборка агента, ни его автономный тест не запускают клиент, не запрашивают Steam и не выполняют сетевых операций.

## Сборка и синтетическая проверка

Команды выполняются из корня проекта. Нужны `artifacts/agent-runs/rust-migration/RUN.json` и локальный JDK, указанный в `JAVA_HOME`.

```powershell
pwsh -NoProfile -File ./tools/RustGameQa/btw/Build-Agent.ps1 -CheckOnly
pwsh -NoProfile -File ./tools/RustGameQa/btw/Build-Agent.ps1
```

Первая команда проверяет компиляцию и события на искусственных данных. Вторая дополнительно оставляет `runtime/qa-agents/btw/btw.jar` внутри стенда, без перезаписи существующего файла. Временные классы и тестовые данные удаляются в конце. Проверены JDK 25.0.2, целевой байткод Java 17, локальный ASM 9.9.1. Допустим также закреплённый ASM 9.9 из штатного профиля. ASM внутрь агента не включается.

Исходники читаются из `LocalSources/Better Than Wolves/tools`. [Скрипт](Build-Agent.ps1) сверяет SHA-256 исходника агента и `distribution-lock.json`. [Адаптер компиляции](CompileProbe.java) меняет в памяти только привязку к существующей метке установки, строгое имя мира, две необязательные проверки сетевого сервиса скинов и передачу родных событий в [приёмник JSONL](BtwLocalQa.java). Свойства профиля и скина самой игры сохраняются. Моды должны соответствовать трём SHA-256 [проверенной ревизии](https://github.com/MarkZamore/Better-Than-Wolves/blob/c0f2a3a29170eb0d8cbebd690ace6a28c0f862a3/tools/distribution-lock.json). Посторонний активный JAR, включая e4steam, прерывает пробу.

## Контракт двух запусков

В контроллере используются `LM_RUNTIME_MATRIX=minecraft-8`, `LM_RUNTIME_QA_AGENT=btw`, `-javaagent:<абсолютный путь к btw.jar>` и `-Dbtw.qa.hiddenWindow=true`. [Скрытый родитель AWT](https://github.com/MarkZamore/Better-Than-Wolves/blob/11d687e87dd41c99cd5126fd7dadd77e8efe5c1e/tools/runtime-qa/BtwQaAgent.java#L183-L193) не получает фокус. При отсутствии подтверждения скрытого Display агент не инициирует создание мира. Остальные входные свойства `btw.qa.*`, включая публикацию, отключены. Не нужны клики рабочего стола или QuickPlay.

| Свойство после `-Dlanminecraft.worldqa.` | Проверяемое значение |
| --- | --- |
| `run` | Абсолютный каталог зарегистрированного `rust-migration` |
| `game` | `runtime/Игра QA/Minecraft/Personal/Instances/Better Than Wolves` внутри run. Корень установки помечен `.runtime-qa`, saves указывает точно на `Minecraft/Worlds/Better Than Wolves` |
| `evidence` | Отдельная новая папка `runtime/qa-agents/btw/1.6.4-first` либо `1.6.4-reopen` |
| `minecraftVersion`, `worldSuffix` | `1.6.4` и пустой суффикс |
| `reopenLevelSha256` | Для создания пустое значение, для повторного запуска SHA-256 `level.dat` после завершения первой JVM |

Мир `LanMcWorldQa164` создаётся через авторский экран с исходными настройками. Второй процесс открывает сохранённый мир. На настоящем игровом потоке агент ждёт игрока и мир, затем не менее 200 тиков. Если штатная кнопка выхода недоступна, агент повторяет попытку через обычное меню. Только возврат к заголовку после запроса сохранения даёт событие `world_saved`.

Успешный порядок в `world-qa.jsonl` — `started`, `title`, `world_created` либо `world_reopened`, `world_saved`, `complete`. Для повторного входа проверяется `verifiedInputLevelDatSha256`. Сохранение указывает `levelDatSha256` и `levelDatBytes`. Событие `complete` подтверждает запрос штатного выхода. Его код, появление чанков, продвижение игрового времени и изменение хеша после выхода проверяет контроллер Rust. При ошибке сохраняется `failure`, исходная диагностика остаётся в закрытом каталоге прогона.

[Синтетическая проверка](CheckContract.java) подтверждает порядок событий, отказ при отсутствующем или подменённом сохранении и запрет преждевременного выхода. Фактический игровой результат требует двух отдельных запусков JVM. Эти проверки не подтверждают работу сетевого транспорта, профилей, скинов или видимых элементов интерфейса.
