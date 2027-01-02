# Аудит Steam, диагностики и доставки уведомлений

Исходный Release содержал 109 результатов из Steam и Diagnostics. В таблице каждое число учитывает строки параметризованных тестов TRX. Из 27 классов 15 (77 результатов) относятся к старому клиенту, ещё 12 (32 результата) проверяют Java, данные либо совместимость имён и дескрипторов. Отдельно рассмотрены 19 результатов UI. Они не входят в 109. Один тест Rust может проверять несколько строк прежней матрицы.

## Проверки клиента

Тесты находятся в lm-steam, lm-runtime, lm-desktop и в приложении. Имена функций приведены для поиска по исходникам. Отсутствие прежней детали реализации отмечено явно.

| Прежний класс | TRX | Действующая проверка и граница |
|---|---:|---|
| BugReportAcknowledgementTests | 26 | `report_sender_waits_for_matching_acceptance_and_storage` проводит отправителя через два подтверждения с ошибками полей, отказом, разрывом и совместимой предыдущей версией протокола. До Accepted архив не уходит. Последний байт без Stored не означает успех. Дополняют `ack_must_include_all_protocol_fields_and_match_stage_and_id` и `authenticated_transfer_acknowledges_only_a_verified_install`. |
| BugReportPanelTests | 3 | `report_ack_clears_only_submitted_draft_and_errors_preserve_text` проверяет состояние формы при получении результата, `steam_launch_lost_session_and_relogin_never_revive_cancelled_play` проверяет потерю сессии. Жизненный цикл WPF-диалога устарел. |
| BugReportServiceTests | 2 | `logs_remove_credentials_and_player_content`, `reject_wrong_sender_before_accept_and_discard_corrupt_or_unsafe_contents`, `rejects_file_aliases_and_unexpected_payloads`. Фильтрация приватных данных, источник, подмена и пути архива. |
| IdentityAdapterDiscoveryFallbackTests | 5 | В Rust нет частичного продолжения после неудачной проверки Java с пересборкой подмножества псевдонимов. `sharing_rejects_each_missing_or_false_flag_even_in_consistent_state`, `missing_target_or_source_forces_fresh_resolution_before_java` и `missing_identity_adapter_requires_an_explicit_modern_sharing_policy_to_block` проверяют обязательные признаки и привязку к исходным данным. Поведение Java сохраняется в отдельной матрице. |
| IdentityAdapterExtractionTests | 2 | Вместо распаковки JAR из C# используется хранилище объектов с SHA-256. `preserve_installed_selection_and_recover_lost_cache` проверяет закреплённые байты, удержание файла, отказ на подмене и восстановление. |
| IdentityPreflightDiagnosticsTests | 2 | `helper_failure_survives_scratch_cleanup`, `empty_console_retention_and_bounded_excerpts`, `java_failure_survives_scratch_cleanup_and_report_delivery_without_a_game`. Сбой до игры, код завершения, пустая консоль, ограниченный фрагмент и передача отчёта. |
| LegacyIdentityAdapterPreparationTests | 1 | `legacy_steam_only_installs_the_new_agent_and_direct_requires_tickets` проверяет отдельный путь старых версий, отсутствие современного агента и требование билетов. |
| LegacyIdentityRegistryTests | 5 | `legacy_registry_preserves_keys_and_encodes_delimiters_on_rename`, `reject_non_individuals_and_ambiguous_names`, `preserve_existing_inventories`. Стабильные ключи, совпадение ников, переименование и кодирование Unicode. |
| PeerConnectionRouterTests | 1 | `stranger_is_refused_before_accept_and_the_first_frame_routes_once` проверяет отказ до приёма чужого соединения и маршрутизацию первого кадра, включая Skin. Это также покрывает дополнительный метод FirstFrame_PicksTheRegisteredProtocol вне 693. |
| SelectedSkinHandoffTests | 3 | `restored_selection_keeps_original_png_model_and_bound_player`, `missing_skin_is_refreshed_without_reselecting_or_publishing_a_dead_url`, `locked_registry_recovers_both_formats_without_another_transfer`. Повторное открытие выбранного файла, байты, модель, привязка к UUID, публикация после готовности. |
| SteamBootstrapTests | 3 | `transient_server_loss_keeps_user_for_two_minutes_only`, `account_change_or_confirmed_exit_ends_session`, `steam_launch_final_check_uses_id_and_does_not_stop_an_active_game`. Выводы делаются по состоянию авторизации. Прежний C# bootstrap отсутствует. |
| SteamComponentCatalogTests | 16 | `bad_current_pin_never_retires_a_working_transport`, `offline_catalog_requires_intact_snapshot_and_reviewed_capabilities`, `preserve_installed_selection_and_recover_lost_cache`. Проверяются издатель, URL, имя, версия, профиль, размер и SHA, API, обязательные возможности, повреждение и автономный выбор. Из 16 здесь учтены только семь методов старого Release. |
| SteamIdentityServiceTests | 1 | `reference_558_session_and_uuid`, `account_change_rejects_stale_publication_and_profile`. Стабильный идентификатор и отбрасывание устаревшего профиля. |
| SteamRecoveryPolicyTests | 1 | `steam_launch_lost_session_and_relogin_never_revive_cancelled_play`, `account_change_or_confirmed_exit_ends_session`. Выход и смена учётной записи не восстанавливают отменённый запуск. |
| SteamTransportModTests | 6 | `refuse_redirected_transport_cache_and_instance_before_any_writes`, `keep_previous_until_published_then_recover_missing_cache`, `reject_wrong_hash_origin_other_profile_and_e4mc_without_deleting`, `preserve_reserved_name_once_and_never_modify_original`. Установка из проверенных байтов, отказ на junction, замена и восстановление. Внешний HTTP в этих тестах не используется. |

## Сохраняемые контракты Release

Часть тестов использует C# в качестве инструмента подготовки синтетических JAR и проверки таблиц имён. Одна лишь успешная проверка синтетического класса в Rust не доказывает, что Java-трансформер изменяет байткод верно. Контрактные строки не учитываются как испытания поставляемого клиента.

| Класс | TRX | Основание |
|---|---:|---|
| ForgeHandshakeAdapterTests | 7 | Выбранный Forge, отдельное доказательство для загрузчика, параллельные подтверждения и отказ на неизвестном байткоде. Rust дополняет проверкой `handshake_binds_only_the_exact_class_in_selected_universal`. |
| IdentityAdapterAsmPackagingTests | 1 | Изоляция ASM в JAR с библиотекой загрузчика и без неё. |
| IdentityAdapterContentBoundaryTests | 1 | В JAR и свойства агента не должны вернуться настройки содержимого сборок. |
| IdentityAdapterGuestMovementHelperTests | 1 | Согласованность мест вставки в Java-трансформере и предварительной проверке. |
| IdentityAdapterIntermediaryTests | 1 | Цепочка Mojang → intermediary для Fabric. Дополняет `composite_aliases_for_srg_and_intermediary`. |
| IdentityAdapterLanAutoPublishTests | 1 | Настройки нативной публикации и единственная сессия на старых и новых версиях. |
| IdentityAdapterMappingServiceTests | 1 | NeoForge с таблицей Mojang без собственной. Дополняет `official_neo_classes_do_not_inherit_fabric_or_other_games_mappings`. |
| IdentityAdapterNamedRuntimeTests | 3 | Привязка перенаправления LAN, authlib и имён к точному JAR и версии. |
| IdentityAdapterPlayerInfoSkinTests | 3 | Отдельные семейства методов PlayerInfo и login, сохранение имён при неполном наборе хуков. |
| IdentityAdapterSteamDiscoveryBehaviorTests | 1 | Метаданные мира и область фильтрации UDP в Java. |
| IdentityAdapterTransportCacheTests | 2 | Привязка подтверждения к байтам транспорта даже при равных размере и времени и повторная проверка неполного обнаружения. |
| LegacySteamComponentCatalogTests | 10 | Проверенные диапазоны старых портов, происхождение исходников и отсутствие вымышленного авторского JAR. |

## UI и расширенные профили

GameNoticeOverlayServiceTests (19) заменяют `prepare_resume_reject_reused_pid_refresh_and_leave_fullscreen`, `rejects_unknown_or_stale_renderer_and_nonmatching_process`, `snapshot_limits_match_java_and_escape_properties`, `notice_session_rejects_redirected_ancestor_before_font_or_ipc_writes` и `network_features_follow_the_selected_adapter_not_the_launcher_version`. Проверяются три сообщения, LWJGL 2/3, SDL3, отказ при неизвестном или устаревшем сигнале, PID и время запуска, смена DPI, выход из полноэкранного режима, Unicode, отдельный каталог сеанса и защита от перенаправления. Реальный Java-рендерер остаётся в NoticeOverlayAgentTests.

В расширенной матрице отдельно ценны настоящие таблицы поставок SteamTransportModTests и чтение трёх полей реестра Java в PortableIdentityRegistryTests.TheAdapter_ReadsAllThreeFieldsTheLauncherWrites. Тесты имён методов GuestMovement, LanTransportGuard, PerPlayerChunks и SteamDiscovery сохраняют проверку дескрипторов, пока вся эта матрица не представлена напрямую в Rust.

Все проверки отправителя используют имитацию транспорта с настоящими кадрами и архивом. Они не требуют действующих аккаунтов, подключения к другу или запуска личной игры. Тесты профилей отрисовки используют синтетические признаки готовности. Приёмка на реальных машинах в число этих строк не входит.
