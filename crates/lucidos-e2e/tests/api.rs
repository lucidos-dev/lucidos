#[path = "api_support/mod.rs"]
mod support;

#[path = "api_support/mailbox_test.rs"]
mod mailbox_test;

#[path = "api_support/health_test.rs"]
mod health_test;

#[path = "api_support/stray_signal_test.rs"]
mod stray_signal_test;

#[path = "api_support/ws_echo_test.rs"]
mod ws_echo_test;

#[path = "api_support/voice_ticket_test.rs"]
mod voice_ticket_test;

#[path = "api_support/terminal_test.rs"]
mod terminal_test;

#[path = "api_support/engine_build_log_test.rs"]
mod engine_build_log_test;

#[path = "api_support/build_watch_test.rs"]
mod build_watch_test;

#[path = "api_support/diagnostic_log_test.rs"]
mod diagnostic_log_test;

#[path = "api_support/changelog_test.rs"]
mod changelog_test;

#[path = "api_support/release_notices_test.rs"]
mod release_notices_test;

#[path = "api_support/fonts_test.rs"]
mod fonts_test;

#[path = "api_support/themes_test.rs"]
mod themes_test;

#[path = "api_support/agent_file_tools_test.rs"]
mod agent_file_tools_test;

#[path = "api_support/workspace_fonts_test.rs"]
mod workspace_fonts_test;

#[path = "api_support/frame_file_cors_test.rs"]
mod frame_file_cors_test;

#[path = "api_support/app_icon_test.rs"]
mod app_icon_test;

#[path = "api_support/served_document_sandbox_test.rs"]
mod served_document_sandbox_test;

#[path = "api_support/workspace_label_test.rs"]
mod workspace_label_test;

#[path = "api_support/workspace_list_test.rs"]
mod workspace_list_test;

#[path = "api_support/chat_test.rs"]
mod chat_test;

#[path = "api_support/input_order_test.rs"]
mod input_order_test;

#[path = "api_support/threads_test.rs"]
mod threads_test;

#[path = "api_support/threads_list_test.rs"]
mod threads_list_test;

#[path = "api_support/filter_facets_test.rs"]
mod filter_facets_test;

#[path = "api_support/archived_count_test.rs"]
mod archived_count_test;

#[path = "api_support/sse_test.rs"]
mod sse_test;

#[path = "api_support/errors_test.rs"]
mod errors_test;

#[path = "api_support/changes_test.rs"]
mod changes_test;

#[path = "api_support/standing_apply_test.rs"]
mod standing_apply_test;

#[path = "api_support/apply_estimate_test.rs"]
mod apply_estimate_test;

#[path = "api_support/app_coding_agent_test.rs"]
mod app_coding_agent_test;

#[path = "api_support/cc_diff_test.rs"]
mod cc_diff_test;

#[path = "api_support/repo_files_test.rs"]
mod repo_files_test;

#[path = "api_support/file_edit_test.rs"]
mod file_edit_test;

#[path = "api_support/data_range_test.rs"]
mod data_range_test;

#[path = "api_support/data_mount_test.rs"]
mod data_mount_test;

#[path = "api_support/hooks_test.rs"]
mod hooks_test;

#[path = "api_support/event_wait_test.rs"]
mod event_wait_test;

#[path = "api_support/expected_wake_test.rs"]
mod expected_wake_test;
#[path = "api_support/failed_turn_follow_up_test.rs"]
mod failed_turn_follow_up_test;
#[path = "api_support/reactions_test.rs"]
mod reactions_test;
#[path = "api_support/read_decision_test.rs"]
mod read_decision_test;
#[path = "api_support/read_request_test.rs"]
mod read_request_test;
#[path = "api_support/thread_users_test.rs"]
mod thread_users_test;
#[path = "api_support/wake_decision_test.rs"]
mod wake_decision_test;
#[path = "api_support/wake_mode_test.rs"]
mod wake_mode_test;

#[path = "api_support/agent_question_test.rs"]
mod agent_question_test;

#[path = "api_support/permission_request_test.rs"]
mod permission_request_test;

#[path = "api_support/prose_question_nudge_test.rs"]
mod prose_question_nudge_test;

#[path = "api_support/lucidos_cli_test.rs"]
mod lucidos_cli_test;

#[path = "api_support/permission_prompt_test.rs"]
mod permission_prompt_test;

#[path = "api_support/unattested_caller_test.rs"]
mod unattested_caller_test;

#[path = "api_support/credential_doors_test.rs"]
mod credential_doors_test;

#[path = "api_support/proxy_canary_test.rs"]
mod proxy_canary_test;

#[path = "api_support/ask_user_question_hook_test.rs"]
mod ask_user_question_hook_test;

#[path = "api_support/threads_compose_test.rs"]
mod threads_compose_test;

#[path = "api_support/client_log_test.rs"]
mod client_log_test;

#[path = "api_support/restart_intent_test.rs"]
mod restart_intent_test;

#[path = "api_support/handshake_approval_test.rs"]
mod handshake_approval_test;

#[path = "api_support/proxy_test.rs"]
mod proxy_test;

#[path = "api_support/blobs_test.rs"]
mod blobs_test;

#[path = "api_support/image_migration_test.rs"]
mod image_migration_test;

#[path = "api_support/load_knowhow_dedup_test.rs"]
mod load_knowhow_dedup_test;

#[path = "api_support/knowhow_read_test.rs"]
mod knowhow_read_test;

#[path = "api_support/context_capture_lazy_test.rs"]
mod context_capture_lazy_test;

#[path = "api_support/tool_result_lazy_test.rs"]
mod tool_result_lazy_test;

#[path = "api_support/tool_args_lazy_test.rs"]
mod tool_args_lazy_test;

#[path = "api_support/event_location_test.rs"]
mod event_location_test;

#[path = "api_support/snapshot_compression_test.rs"]
mod snapshot_compression_test;

#[path = "api_support/events_paging_test.rs"]
mod events_paging_test;

#[path = "api_support/batch_reads_test.rs"]
mod batch_reads_test;

#[path = "api_support/events_count_test.rs"]
mod events_count_test;

#[path = "api_support/summary_version_test.rs"]
mod summary_version_test;

#[path = "api_support/ongoing_threads_test.rs"]
mod ongoing_threads_test;

#[path = "api_support/trigger_groups_test.rs"]
mod trigger_groups_test;

#[path = "api_support/script_trigger_in_place_test.rs"]
mod script_trigger_in_place_test;

#[path = "api_support/trigger_run_test.rs"]
mod trigger_run_test;

#[path = "api_support/trigger_route_pins_test.rs"]
mod trigger_route_pins_test;

#[path = "api_support/pinned_trigger_route_test.rs"]
mod pinned_trigger_route_test;

#[path = "api_support/announced_write_routes_test.rs"]
mod announced_write_routes_test;

#[path = "api_support/trigger_event_type_test.rs"]
mod trigger_event_type_test;

#[path = "api_support/command_safety_test.rs"]
mod command_safety_test;

#[path = "api_support/parallel_reads_test.rs"]
mod parallel_reads_test;

#[path = "api_support/cascade_archive_test.rs"]
mod cascade_archive_test;

#[path = "api_support/delete_thread_test.rs"]
mod delete_thread_test;

#[path = "api_support/widgets_test.rs"]
mod widgets_test;

#[path = "api_support/workspace_prompt_footprint_test.rs"]
mod workspace_prompt_footprint_test;

#[path = "api_support/archive_all_test.rs"]
mod archive_all_test;

#[path = "api_support/home_thread_test.rs"]
mod home_thread_test;

#[path = "api_support/notifications_presence_test.rs"]
mod notifications_presence_test;

#[path = "api_support/credentials_test.rs"]
mod credentials_test;

#[path = "api_support/form_requests_test.rs"]
mod form_requests_test;

#[path = "api_support/oauth_connect_test.rs"]
mod oauth_connect_test;

#[path = "api_support/background_models_test.rs"]
mod background_models_test;
#[path = "api_support/model_prices_test.rs"]
mod model_prices_test;
#[path = "api_support/spend_cap_holds_test.rs"]
mod spend_cap_holds_test;

#[path = "api_support/models_test.rs"]
mod models_test;

#[path = "api_support/response_styles_test.rs"]
mod response_styles_test;

#[path = "api_support/claude_gateway_test.rs"]
mod claude_gateway_test;

#[path = "api_support/chatgpt_plan_test.rs"]
mod chatgpt_plan_test;

#[path = "api_support/backup_key_test.rs"]
mod backup_key_test;

#[path = "api_support/restore_archive_test.rs"]
mod restore_archive_test;

#[path = "api_support/backup_schedule_test.rs"]
mod backup_schedule_test;

#[path = "api_support/backup_last_successful_test.rs"]
mod backup_last_successful_test;

#[path = "api_support/embedding_model_status_test.rs"]
mod embedding_model_status_test;

#[path = "api_support/bootstrap_test.rs"]
mod bootstrap_test;

#[path = "api_support/tree_backfill_test.rs"]
mod tree_backfill_test;

#[path = "api_support/follow_up_test.rs"]
mod follow_up_test;

#[path = "api_support/queued_message_remove_test.rs"]
mod queued_message_remove_test;

#[path = "api_support/create_draft_test.rs"]
mod create_draft_test;

#[path = "api_support/permissions_test.rs"]
mod permissions_test;

#[path = "api_support/chat_settings_test.rs"]
mod chat_settings_test;

#[path = "api_support/detach_test.rs"]
mod detach_test;

#[path = "api_support/archive_as_caller_test.rs"]
mod archive_as_caller_test;

#[path = "api_support/coding_agent_binaries_test.rs"]
mod coding_agent_binaries_test;

#[path = "api_support/frontend_preview_test.rs"]
mod frontend_preview_test;

#[path = "api_support/mcp_servers_test.rs"]
mod mcp_servers_test;

#[path = "api_support/plugin_catalog_test.rs"]
mod plugin_catalog_test;

#[path = "api_support/webhook_delivery_test.rs"]
mod webhook_delivery_test;

#[path = "api_support/webhook_ingress_test.rs"]
mod webhook_ingress_test;

#[path = "api_support/webhook_refusal_test.rs"]
mod webhook_refusal_test;

#[path = "api_support/webhook_slack_test.rs"]
mod webhook_slack_test;

#[path = "api_support/app_reach_test.rs"]
mod app_reach_test;

#[path = "api_support/side_question_test.rs"]
mod side_question_test;

#[path = "api_support/text_search_test.rs"]
mod text_search_test;

#[path = "api_support/successor_test.rs"]
mod successor_test;

#[path = "api_support/intelligence_ladder_test.rs"]
mod intelligence_ladder_test;

#[path = "api_support/workspace_snapshots_test.rs"]
mod workspace_snapshots_test;

#[path = "api_support/pi_install_test.rs"]
mod pi_install_test;

#[path = "api_support/copilot_install_test.rs"]
mod copilot_install_test;
