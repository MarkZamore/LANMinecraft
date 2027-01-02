# Аудит обновлений, публикации и портативности

Исходный профиль Release в коммите `5d37885` дал 46 случаев из 30 методов этой группы. Из них 37 находятся в `Program.Tests/Updates`, ещё 9 в корне тестового проекта. Все 46 идентификаторов из TRX совпали с [исторической матрицей](RustMigration/TEST-MAPPING.json). В исходной матрице встречаются и необязательные методы. В эту выборку вошли только фактически запущенные случаи.

## 36 случаев, проверяемых на Rust

| Прежние тесты | Случаев | Где проверяется действующий механизм |
|---|---:|---|
| ChangelogRemoteTests и ChangelogTests.HistoryIsNotEmbedded_AndMissingCacheReturnsNothing | 2 | [library.rs](../../Rust/crates/launcher/src/app/library.rs), `history_publishes_cache_first_and_keeps_it_on_invalid_or_offline_refresh`. Сначала пустой профиль и сохранение, затем показ кеша до нового ответа, отказ при ошибке, отмене, недопустимых данных или размере, отсутствие перезаписи при неизменном ответе. Включение исходной истории через `include_bytes!` ограничено тестом `changelog`. |
| GitHubReleaseTransportTests | 23 | [HTTP](../../Rust/crates/io/src/http.rs) и [локальный сервер](../../Rust/crates/io/src/release_tests.rs). Разбивка ниже. |
| LauncherReleaseAssetTests | 4 | Два уровня проверки. `r01_interrupted_body_then_refetches_changed_json_through_fallback` и `api_invalid_metadata_and_changed_json_do_not_reach_the_parser` проверяют резервный запрос, имя и байты. `r04_rust_update_then_stale_latest_and_identical_exe_never_cycle` и `outage_ends_on_confirmed_manifest_with_or_without_an_update` различают актуальный выпуск, новый выпуск и недоступность. |
| UpdateChainIdentityTests | 2 | [update.rs](../../Rust/crates/bootstrap/src/update.rs), `manifest_round_trip_preserves_public_identity_and_drops_unknown_fields` и `release_manifest_validates_identity_and_ignores_extra_fields`. Публичная схема 2, имя EXE, commit, длина, SHA-256, BOM и игнорирование устаревших полей. |
| UpdateCheckRetryTests | 3 | [update_tests.rs](../../Rust/crates/launcher/src/app/actions/update_tests.rs), `repeated_checks_stay_pending_and_only_failed_downloads_name_a_version`, `closing_while_retry_is_queued_does_not_start_another_check`, `outage_ends_on_confirmed_manifest_with_or_without_an_update`. Проверяются интервалы, ожидание ответа, оба конечных состояния и выполнение уже поставленного в очередь повтора после закрытия. |
| PortabilityTests | 1 | Старое перечисление свойств C# AppPaths заменяют проверки действующих мест записи. В [files.rs](../../Rust/crates/io/src/files.rs) это `pin_only_the_portable_tree_and_release_after_use`, `compare_portable_roots_as_complete_paths`, `rejects_ambiguous_names`. В [cache.rs](../../Rust/crates/bootstrap/src/cache.rs) проверяются подготовка без записи и восстановление ресурсов. В [cases.rs](../../Rust/crates/bootstrap/src/update/engine/tests/cases.rs) тест `update_paths_stay_in_the_portable_tree` проверяет пути установки, запрет выхода за корень и создание настоящей пары EXE и манифеста. Это не замена отдельному аудиту файловой активности Windows. |
| PortableFormatTests | 1 | [worlds](../../Rust/crates/worlds/src/tests.rs) — `unreadable_schema_is_never_replaced`, [launcher](../../Rust/crates/launcher/src/app/tests.rs) — `truncated_settings_are_preserved_and_newer_settings_refused`. Файлы будущей версии защищены от перезаписи, для мира проверяется подсказка об обновлении. Версию протокола проверяет [lm-steam](../../Rust/crates/steam/src/protocol.rs). |

### Разбор 23 случаев транспорта

| Что проверялось | Случаев | Тесты lm-io |
|---|---:|---|
| Источник, имя файла, тег, перенаправления API и обычный URL | 7 | `release_identity`, `github_targets_and_redirects_keep_the_approved_origin`, `direct_http_failures_keep_codes_but_not_validation_errors` |
| Повторное использование метаданных бинарного файла, свежий JSON и сброс Range | 3 | `r01_fallback_resets_range_and_rejects_partial_or_wrong_length_assets`, `r01_interrupted_body_then_refetches_changed_json_through_fallback` |
| Метаданные без точного имени, корректного состояния и хеша, дубликаты, короткие, длинные и изменённые байты, проверка JSON до разбора | 8 | `api_invalid_metadata_and_changed_json_do_not_reach_the_parser`, `r01_missing_or_corrupt_asset_and_non_retryable_status_never_return_bytes`, `independent_checks` |
| Независимая проверка локального хеша компонента при резервной загрузке, сохранение соседнего файла | 2 | `api_bytes_must_match_the_local_pin_before_replacement` |
| Тайм-аут основного источника, отмена при ожидании основного источника и API | 3 | `stalled_primary_times_out_and_retries_from_verified_api`, `cancellation_interrupts_a_stalled_primary_or_metadata_request` |

HTTP-сценарии используют локальные сокеты без обращения к GitHub. Политика HTTPS и разрешённых адресов проверяется на функции, которую вызывает клиент при перенаправлении. Проверяется поведение при тайм-ауте с сокращённым тайм-аутом тестового клиента. Ошибка отсутствующего файла GitHub проверяется по отказу возвратить байты, без привязки к типу исключения в C#.

## 10 проверок действующих контрактов

| Проверки | Случаев | Зачем остаются |
|---|---:|---|
| ChangelogTests.SourceChangelog_IsCompleteAndNewestFirst, PublisherUsesNewestLauncherEntry, EveryVersion_IsTwoShortSentences | 3 | Проверяются реальный файл истории, номер от скрипта издателя, непрерывность версий, длина и форма текста для пользователя. |
| ReleaseWorkflowTests | 4 | Правила публикации, зависимости между заданиями, проверка антивирусного сканирования, защита от уязвимых зависимостей при восстановлении тестовой инфраструктуры. |
| NoticeOverlayAgentTests | 3 | Настоящий Java-агент в изолированном загрузчике. Перехваты GLFW, LWJGL Display и SDL при недоступном OpenGL. |

Тесты не публикуют версию, не устанавливают старые лаунчеры и не используют личную папку Minecraft.
