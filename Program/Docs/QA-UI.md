# Проверки нативного интерфейса

В исходном прогоне Release на `5d37885` в [Program.Tests/UI](../../Program.Tests/UI) оказалось 88 случаев из 19 классов. Числа в таблице учитывают строки данных в TRX, а не количество методов. Остальные классы этого каталога в эти 88 не входили. Исходный фильтр и старые тесты относятся к эталону 558. В обычной проверке актуальные сценарии выполняют тесты Rust.

| Класс эталона | Случаев | Как проверяется действующая реализация |
|---|---:|---|
| BackdropSurfaceBorderTests | 7 | [`centered_backdrop_shade_and_preview_revisions_survive_target_cycles`][images] проверяет фон и затемнение после смены поверхности, [`progress_stays_inside_all_four_rounded_tracks`][acceptance] проверяет скруглённые границы по пикселям. Свойства WPF-кистей остались в эталоне. |
| DesignTokensTests | 2 | [`private_roboto_weights_and_repair_caption_fit_the_minimum_play_button`][fonts] проверяет приватную коллекцию Roboto и веса 400/600 в DirectWrite. Сверка ключей App.xaml с DESIGN.md касается только старой разметки. |
| DialogLayoutTests | 1 | [`short_work_area_stacks_world_buttons_and_scrolls_to_decline`][native] проверяет обе раскладки и доступность отказа после прокрутки. |
| DropDownPreloadPlacementTests | 8 | [`launcher_columns_scrollbar_and_dropdown_follow_the_native_viewport`][native] проверяет привязку списка и блокировку прокрутки под ним. [`placement_uses_monitor_work_area_including_negative_coordinates`][popup] проверяет рабочую область, [`real_hidden_hwnds_ready_once_modal_escape_and_toast_stack`][windows] и [`monitor_roundtrip`][frame] используют скрытые HWND. |
| FluentControlMotionTests | 1 | [`animated_section_draws_reversible_content_without_unlocking_busy_recipient`][scene], [`expanding_a_section_does_not_move_controls_above_it`][acceptance] и [`transitions_match_wpf_clock_and_controlled_wheel_frames`][acceptance] проверяют разворот анимации, положение соседних кнопок и длительности. |
| GameNoticeOverlayServiceTests | 19 | В [lm-steam][notices] тесты `rejects_unknown_or_stale_renderer_and_nonmatching_process`, `snapshot_limits_match_java_and_escape_properties`, `prepare_resume_reject_reused_pid_refresh_and_leave_fullscreen` проверяют выбор процесса, жизненный цикл канала и сериализацию. [`fullscreen_tolerates_one_pixel_but_rejects_maximized_caption`][fullscreen] проверяет полноэкранный режим. Контракты Java проверяются отдельно. |
| LauncherAssetsTests | 1 | [`every_offline_seed_provides_metadata_and_a_decodable_image`][images], [`deferred_library_offline_seed_has_full_cards_and_writes_nothing`](../../Rust/crates/launcher/src/app/library.rs) и [`first_run_reads_verified_assets_without_disk_and_repairs_offline`](../../Rust/crates/bootstrap/src/cache.rs) проверяют поставляемые ресурсы. Для рисуемых Direct2D значков прежние SVG из WPF не требуются. |
| LibraryPreviewScrollTests | 3 | [`catalog_cards_and_scroll_remain_reachable_while_busy`][native] проверяет рост списка с одной карточки до шести, положение первой карточки, прокрутку и открытие последней во время подготовки и игры. |
| LibraryTreeMotionTests | 1 | [`mod_tree_reverses_from_current_progress_and_discards_finished_clocks`][native] и [`mod_links_are_distinct_from_arrows_and_from_other_rows_with_the_same_url`][acceptance] проверяют смену направления, завершение перехода и отдельные области нажатия. |
| NameMarqueeTests | 2 | [`marquee_tracks_visible_overflow_and_stops_during_edit`][native] проверяет длинное и короткое имя, уход в библиотеку, возврат и редактирование. |
| PeerNoticeFadeTests | 2 | [`new_toast_supersedes_a_fade_without_dismissing_the_replacement`][native] проверяет замену сообщения во время исчезновения и закрытие нового сообщения по его таймеру. |
| PeerNoticeOverlayTests | 2 | [`real_hidden_hwnds_ready_once_modal_escape_and_toast_stack`][windows] и [`fullscreen_tolerates_one_pixel_but_rejects_maximized_caption`][fullscreen] проверяют стек уведомлений и различие полноэкранного и развёрнутого окна. |
| PlayButtonCaptionTests | 1 | [`private_roboto_weights_and_repair_caption_fit_the_minimum_play_button`][fonts] измеряет короткий и длинный текст, [`repair_preserves_its_label_and_unknown_size_does_not_invent_bytes`](../../Rust/crates/launcher/src/app/launch/captions/tests.rs) проверяет формирование подписи. |
| PreparedImagePreloadTests | 2 | [`incremental_revisions_and_target_recreation`][images] и [`initial_previews_are_bounded_and_visible_misses_are_prioritised`][images] проверяют обновление изображений, приоритет видимых карточек и ограничение загрузки. |
| PreparedStaticRenderingTests | 5 | [`transparent_preview_is_premultiplied_and_bad_input_does_not_poison_the_worker`][images] и [`tile_promotes_to_original_once_and_preserves_pixel_budget`][images] проверяют альфа-канал, восстановление декодера и переход от миниатюры к оригиналу. |
| PreparedWindowBackdropTests | 7 | [`embedded_background_preload_and_fallback_render_the_same_pixels`][images], [`centered_backdrop_shade_and_preview_revisions_survive_target_cycles`][images] и [`bounded_publication_and_shutdown_with_full_inbox`][images] проверяют совпадение пикселей, смену поверхности и остановку при заполненной очереди. |
| SmoothScrollingTests | 2 | [`suspended_frame_is_capped_for_travel_and_spring`][native], [`transitions_match_wpf_clock_and_controlled_wheel_frames`][acceptance] и [`viewport_bounces_only_on_arrival_and_cancels_when_locked`][scene] проверяют движение, пружину, блокировку и пропуск кадров. |
| UiPreparationLayoutTests | 1 | [`expanding_a_section_does_not_move_controls_above_it`][acceptance] проверяет устойчивость координат. Предварительное построение скрытого дерева WPF в Rust отсутствует. |
| WindowCanvasTests | 21 | [`launcher_columns_scrollbar_and_dropdown_follow_the_native_viewport`][native] проверяет два размера и возврат, пропорции 2 к 1 и 3 к 2, зазоры 24 и 8 DIP, строку уборки, Steam, внешнюю полосу и доступ к полю отчёта. Дополняют [`catalog_cards_and_scroll_remain_reachable_while_busy`][native], [`history_keeps_deep_offset_after_remote_refresh_reflow_and_shortening`][acceptance] и [проверки системной рамки и DPI][frame]. |

Дополнительно [`report_ack_clears_only_submitted_draft_and_errors_preserve_text`][native] проверяет доступность отправки, получателя, сохранение изменённого черновика, успех, ошибку и закрытие диалога. Состояние Steam и результат отправки задаёт модель. Этот сценарий относится к BugReportPanelTests за пределами 88 случаев.

Проверки геометрии главного экрана и карточек используют внеэкранную поверхность Direct2D при 100%, 125%, 150% и 200%. При сопоставлении координат допускается погрешность арифметики меньше 0,01 DIP, для пропорций учитывается округление до физических пикселей. Оконные тесты с подачей сообщений Win32 не подтверждают поведение при физическом перемещении между мониторами, сворачивании, Windows Snap или видимость над реальной игрой. Здесь нет полного сравнения снимков с 558.

[native]: ../../Rust/crates/desktop/src/scene/tests/acceptance/parity.rs
[acceptance]: ../../Rust/crates/desktop/src/scene/tests/acceptance.rs
[scene]: ../../Rust/crates/desktop/src/scene/tests.rs
[images]: ../../Rust/crates/desktop/src/paint/previews.rs
[fonts]: ../../Rust/crates/desktop/src/paint/tests.rs
[popup]: ../../Rust/crates/desktop/src/host/popup.rs
[windows]: ../../Rust/crates/desktop/src/host/secondary/tests.rs
[frame]: ../../Rust/crates/desktop/src/host/secondary/tests/frame.rs
[notices]: ../../Rust/crates/steam/src/notices/tests.rs
[fullscreen]: ../../Rust/crates/steam/src/notices/windows.rs
