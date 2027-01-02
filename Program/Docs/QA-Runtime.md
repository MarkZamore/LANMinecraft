# Аудит запуска Minecraft и подготовки Java

В TRX Release от 02.01.2027 (`Release-20270102-204112-241b837bb6354046a839548998765f11`) на каталоги `Program.Tests/Runtime`, включая LocalAi, и `Program.Tests/Launch` приходится 177 из 693 случаев. Все 111 имён методов в 29 классах найдены в [исторической карте](RustMigration/TEST-MAPPING.json). Параметры xUnit учитываются отдельно в столбце «Случаи». Числа относятся к исходному TRX. Один тест на Rust может моделировать несколько сбоев последовательно.

## Сохраняемые контракты

Эти 35 случаев дополняют нативные тесты. Компонентная проверка по-прежнему охватывает Legacy Fabric, OpenAL и каталог Java. Отдельные проверки окна относятся к адаптерам самой игры. Запускать старый интерфейс WPF для них не требуется.

| Класс | Случаи | Причина и дополнительный контроль на Rust |
|---|---:|---|
| GameWindowPresentationTests | 5 | Первое видимое окно игры, современные и старые API, отказ значка, исходные ресурсы. В Rust размещение и восстановление окна проверяют `restore_posts_to_busy_game_thread_for_both_window_states` и `startup_client_excludes_the_system_frame_and_preserves_normal_bounds`. |
| LegacyFabricRuntimeTests | 11 | Формат профиля, холодная подготовка, зеркала и Java старых версий. `matches_558_descriptor_and_profile_identity`, `fabric_and_legacy_allow_only_their_own_meta_failures`, `legacy_uses_only_the_final_meta_response_after_two_retries` и `meta_snapshot_never_replaces_invalid_success_or_cancelled_request` отдельно проверяют Rust. |
| LegacyOpenAlBootstrapTests | 9 | Загрузка именно нужной DLL, Java 8, UTF-8 и вызов main при неудачной предзагрузке. Этот bootstrap принадлежит игре. В Rust границы команды проверяют `legacy_argv_matches_558` и `jvm_boundaries_match_558`. |
| RuntimeCatalogJavaTests | 9 | Отклонение некорректных таблиц выбора Java до активации. `matches_558_java_boundaries` и тесты установки Java ниже проверяют выбор и распаковку, но не все отрицательные примеры схемы издателя. |
| WindowTitleAdapterTests | 1 | Игровой Java-адаптер сохраняет имя сборки на протяжении симуляции жизненного цикла и не меняет соединения. Кеш адаптеров проверяется отдельно. |

## Вывод из обычного профиля

142 случая ниже вызывали старые реализации C#, включая классы CmlLib, либо проверяли поведение, доступное напрямую через `lm-runtime`, `lm-packs` и `lm-launcher`. Для методов, зависящих от устройства старого кеша или обработчика событий .NET, проверяется наблюдаемый результат текущего кода. Имена в таблице указывают на исходники в `Rust/crates`. Таблица служит для выбора тестов и не заменяет отчёт о запуске.

| Класс | Случаи | Поведение и нативные проверки |
|---|---:|---|
| DerivedAssetLayoutTests | 9 | Исходные и производные ресурсы, повреждение при совпадении размера и времени, отсутствующие файлы, выход из корня и современный индекс. `same_size_and_mtime_cannot_authorize_an_asset_or_derived_copy`. |
| FinalJvmArgumentsTests | 10 | Порядок агентов, переопределение параметров и граница между JVM и игрой. `merge_preserves_option_values_and_rejects_ambiguous_commands`, `pack_cannot_redirect_managed_hooks`, `pack_logging_and_agent_order_at_entry_point`. |
| HeapTuningArgumentTests | 2 | Объём памяти и порядок флагов JVM. `heap_matches_558`. |
| InheritedGameArgumentsTests | 5 | Наследование аргументов и явная замена параметров игры, обязательный индекс ресурсов. `legacy_argv_matches_558`, `pack_logging_and_agent_order_at_entry_point`. |
| JavaLaunchArgumentFileTests | 3 | Короткая команда, Java 8, экранирование Windows, повтор при превышении лимита без переноса аргументов игры. `short_java8_and_explicit_expansion_stay_direct`, `retry_for_file_name_exceeded_keeps_game_tokens_outside_argfile`, `windows_rejects_oversized_argv_and_java_accepts_the_retry`. Для реальной Java в последнем тесте задать `LM_RUNTIME_TEST_JAVA`. |
| LoaderInstallationFilesTests | 3 | Обязательный клиент, различие серверных и клиентских артефактов и контроль SHA. `loader_recipe_includes_the_universal_module_but_not_server_or_other_versions`, `unsigned_patched_client_is_required_and_declared_sha_is_binding`, `forge_prefetch_accepts_only_pinned_client_maven_paths`. |
| LoaderVersionResolverTests | 2 | Стабильный совместимый выпуск и отбор закреплённых артефактов. `personal_inference_selects_common_stable_release_and_rechecks_inputs`, `forge_prefetch_accepts_only_pinned_client_maven_paths`. Счётчик HTTP-вызовов старого резолвера привязан к его кешу. |
| LocalAiMemorySizingTests | 1 | Рекомендация памяти учитывает данные сборки. `published_pack_demand_replaces_machine_fallback`, `pinned_ai_plan_repairs_cached_runtime_and_revalidates_inputs_before_binding`. |
| LocalAiProvisioningTests | 5 | Объём загрузки, повторное использование кеша, восстановление испорченного файла, локальный адрес и сохранность пользовательского конфига. `pinned_ai_plan_repairs_cached_runtime_and_revalidates_inputs_before_binding`. |
| LocalAiRecipeTests | 6 | Повторная проверка дескриптора, рецепта и мода перед выдачей параметров игры. `pinned_ai_plan_repairs_cached_runtime_and_revalidates_inputs_before_binding`. Используется небольшой синтетический архив без исполнения модели. |
| MinecraftLaunchFailureTests | 24 | Разбор ошибок выделения памяти и отказа ОС, приоритет свежего сообщения, сохранность диагностики. `startup_refusal_takes_priority_over_a_stale_heap_error`, `heap_errors_retain_the_actual_player_setting`, `helper_failure_survives_scratch_cleanup`. |
| MinecraftLaunchPolicyTests | 4 | Нет принудительного таймаута Forge, разрешены авторские настройки. `pack_logging_and_agent_order_at_entry_point`. |
| ModRuntimeMetadataTests | 2 | Чтение JAR без исправления источника, проверка метаданных и FML. `personal_jar_metadata_uses_full_hash_and_never_edits_the_source`, `only_an_unexpanded_number_in_the_root_pack_is_rejected`, `forge_metadata_requires_compatible_fml_and_unambiguous_fork`. |
| PackLaunchContextTests | 16 | Отказ при повреждении, лишних запросах и отсутствии привязки, очистка устаревших значений, сохранение соседних файлов и изоляция передаваемых данных. `launch_context_refuses_missing_bindings_and_malformed_descriptors`, `instance_preserves_pack_logging_and_private_context`, `pinned_ai_plan_repairs_cached_runtime_and_revalidates_inputs_before_binding`, `transfer_never_shares_private_payload`. |
| PackPlayFreshManifestTests | 7 | Снимок при нажатии «Играть», смена выбора, отказ источника и отмена. `play_priority_only_definitive_manifest_errors_block_launch`, `deferred_manifest_reuses_verified_source_across_workers_and_play`, `play_priority_stale_manifest_cannot_disable_new_selection`, `cancellation_and_missing_source_leave_no_installation`. |
| PackPreparationDownloadTests | 3 | Подсчёт недостающих байтов модели и возврат прогресса при отказе проверки. `pinned_ai_plan_repairs_cached_runtime_and_revalidates_inputs_before_binding`, `retained_model_position_can_repeat_or_fall_before_verification`, `rejected_asset_withdraws_only_its_own_credit`, `unverified_last_byte_of_a_large_pack_does_not_fill_the_bar`. |
| PackRuntimeLoaderReuseTests | 4 | Принадлежность профиля, испорченный JSON и допустимость повторного использования базы. `shared_reuse_rejects_foreign_profile_and_corrupt_json`, `only_an_exact_installed_receipt_can_attest_the_shared_base`. |
| PortableJavaEnvironmentTests | 2 | Рабочая папка, TEMP, TMP, HOME, USERPROFILE и оба AppData у настоящей команды javaw. `pack_logging_and_agent_order_at_entry_point`, `helper_failure_survives_scratch_cleanup`. |
| PortableJavaRuntimeServiceTests | 7 | Установка без сети, восстановление, перенос, чужие файлы, неверный SHA, выход ZIP из каталога и превышение бюджета. `java_offline_repair_rename_and_unknown_ownership`, `java_refuses_bad_digest_archive_escape_and_overflow_before_publication`. |
| QuiltFabricApiResolverTests | 2 | Старая привязка к библиотеке CmlLib отсутствует. Диапазоны версий и контроль повторно используемых файлов проверяют `fabric_and_quilt_ranges_and_exclusions`, `maven_library_without_official_pin_uses_the_last_verified_digest`, `unsigned_patched_client_is_required_and_declared_sha_is_binding`. |
| RuntimeComponentCleanupTests | 10 | Защита неизвестных схем, активной игры, занятых и личных файлов. `unknown_schema_and_bad_session_block_cleanup`, `unknown_instance_files_and_personal_data_survive`, `owned_runtime_preserves_protected_subtrees_and_held_files`. |
| RuntimeComponentServiceTests | 7 | Использование согласованного снимка, восстановление после потери кеша и занятого runtime. `preserve_installed_selection_and_recover_lost_cache`, `migration_preserves_old_receipt_and_retries_after_busy_runtime`, `offline_catalog_requires_intact_snapshot_and_reviewed_capabilities`. |
| SharedRuntimeStoreTests | 7 | Защита ссылок при очистке и передаче управления игре. `play_priority_protects_the_shared_runtime_during_handoff`, `owned_runtime_preserves_protected_subtrees_and_held_files`, `private_runtime_requires_valid_state_and_preserves_referenced_trees`. |
| WindowTitleAdapterCacheTests | 1 | Инвалидация кеша и повторное разрешение входов адаптера. `missing_target_or_source_forces_fresh_resolution_before_java`. Отдельный флаг деградации C# к этому формату кеша не относится. |
