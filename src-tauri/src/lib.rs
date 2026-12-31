mod commands;
mod database;
pub mod database_agent_protocol;
mod error;
mod models;
// 远程访问网关骨架：默认不接线，等衍生项目做移动端伴侣时再调用 remote::server::start。
// 声明为 pub 而非 mod —— 它是面向外部（移动端）的 API 骨架，pub 让编译器认可其可达性，
// 从而不误报 dead_code，同时骨架仍参与编译检查、不会悄悄烂掉。
pub mod remote;
mod services;
mod startup;
pub mod shared;
mod state;
mod tray;

use state::AppState;
use tauri::Manager;

/// 供外部 Claude/Codex/Cursor 通过 stdio 启动当前可执行文件时调用。
pub fn run_mcp_stdio(token: String, port: u16) -> Result<(), String> {
    services::mcp::run_stdio_proxy(&token, port)
}

pub fn run_mcp_stdio_with_token_id(token_id: i64, port: u16) -> Result<(), String> {
    services::mcp::run_stdio_with_token_id(token_id, port)
}

/// 依赖树同时包含 ring 和 aws-lc-rs 时，Rustls 不会自动选择默认 provider。
/// 在任何数据库、更新器或远程 TLS 连接创建前显式选择 ring，避免运行时 panic。
fn install_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod rustls_provider_tests {
    #[test]
    fn application_selects_a_process_level_crypto_provider() {
        super::install_rustls_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    install_rustls_provider();
    tauri::Builder::default()
        // ─── 禁止多开（必须是第一个注册的插件）─────────
        // 锁键 = identifier，第二个实例启动时进程立刻退出，回调在“已运行的实例”里执行：
        // 还原 + 显示（本应用关闭=隐藏到托盘，窗口很可能是隐藏态）+ 抢焦点，把用户带回当前窗口。
        // identifier 已 dev/prod 分流（主 identifier + `.dev` 后缀，见 tauri.conf.dev.json）→
        // dev 与 prod 各自独占一个实例、互不阻塞，可同时各开一个。
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .args(["--opspub-autostart"])
                .build(),
        )
        // ─── 插件注册 ───────────────────────────────
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(
            tauri_plugin_log::Builder::default()
                // 开发环境日志更详细，生产环境只记录 Warn 及以上
                .level(if cfg!(debug_assertions) {
                    log::LevelFilter::Info
                } else {
                    log::LevelFilter::Warn
                })
                .build(),
        )
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_drag::init())
        // ─── 应用初始化 ─────────────────────────────
        .setup(|app| {
            // 初始化数据库（存放在应用数据目录）
            let data_dir = app.path().app_data_dir().unwrap_or_else(|_| startup::fail(startup::DATA_DIR));
            std::fs::create_dir_all(&data_dir).unwrap_or_else(|_| startup::fail(startup::DATA_DIR));

            // 开发与生产使用同一 app_data_dir，但用不同文件名隔离数据
            // 避免开发环境污染生产环境的真实数据（DB / 同名锁文件等）
            let db_filename = if cfg!(debug_assertions) {
                "dev-app.db"
            } else {
                "app.db"
            };
            let db_path = data_dir.join(db_filename);
            let db_path_str = db_path.to_string_lossy().to_string();

            // setup 返回 Err 时框架会 panic，此时前端还无法展示错误。
            let db = database::Database::init(&db_path_str)
                .unwrap_or_else(|e| startup::fail(&startup::database_message(&e)));

            let verifier = ai_profile::client::Verifier::new()
                .unwrap_or_else(|_| startup::fail("身份验证组件初始化失败，请检查本机环境后重试。"));

            log::info!("数据库初始化完成");

            // 注册全局状态
            app.manage(AppState::new(db, verifier));
            app.manage(services::app_update::AppUpdateService::default());
            app.manage(services::server_import::ServerImportService::default());
            app.manage(services::server_form::ServerFormService::default());
            app.manage(services::database_driver::DatabaseDriverService::default());
            app.manage(services::database_agent::desktop::DesktopHost::new(
                &db_path.with_extension("agent-cleanup.pending"),
            ));

            // 在启动后台任务前完成所有可能中止应用的初始化。
            tray::setup_tray(app).unwrap_or_else(|_| startup::fail("系统托盘初始化失败，请重新启动应用。"));
            services::app_logo::restore(app.handle());
            log::info!("系统托盘初始化完成");

            match services::copilot::recover_mcp_tasks_on_startup(app.handle()) {
                Ok(0) => {}
                Ok(count) => log::info!("已恢复投递 {} 个排队 MCP 任务", count),
                Err(error) => log::warn!("MCP 任务启动恢复失败: {}", error),
            }

            // 只有系统启动器传入专用参数，且用户启用了启动后最小化时才隐藏主窗口。
            let started_by_autostart = std::env::args().any(|arg| arg == "--opspub-autostart");
            let start_minimized = app
                .state::<AppState>()
                .db
                .get_config("ui.start_minimized")
                .ok()
                .flatten()
                .as_deref()
                == Some("true");
            if started_by_autostart && start_minimized {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }

            // MCP HTTP 端点只绑定本机回环地址，应用启动时即准备好给 stdio 适配器转发。
            let mcp_app = app.handle().clone();
            let mcp_state = app.state::<AppState>();
            if let Err(error) = tauri::async_runtime::block_on(
                services::mcp::McpService::start_http(&mcp_state.mcp, mcp_app, None),
            ) {
                // MCP 端点异常不应阻止主界面启动，页面会显示可诊断的错误状态并允许重试。
                log::warn!("MCP HTTP 端点启动失败: {}", error);
            }

            // 开发模式下给窗口标题加 [DEV] 后缀，避免与生产版本混淆
            #[cfg(debug_assertions)]
            if let Some(window) = app.get_webview_window("main") {
                if let Ok(current_title) = window.title() {
                    let _ = window.set_title(&format!("{} [DEV]", current_title));
                }
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            commands::database_driver::on_window_event(window, event);
            commands::workspace::on_window_event(window, event);
        })
        // ─── Command 注册 ───────────────────────────
        .invoke_handler(tauri::generate_handler![
            commands::backup::export_workspace_backup,
            commands::backup::restore_workspace_backup,
            commands::backup::list_backup_storage,
            commands::backup::save_backup_storage,
            commands::backup::delete_backup_storage,
            commands::backup::test_backup_storage,
            commands::backup::push_backup_to_storage,
            commands::backup::pull_backup_from_storage,
            commands::device_channel::list_device_network_interfaces,
            commands::device_channel::create_phone_pairing_session,
            commands::device_channel::start_device_channel,
            commands::device_channel::stop_device_channel,
            commands::device_channel::get_device_channel_status,
            commands::device_channel::list_paired_devices,
            commands::device_channel::revoke_paired_device,
            commands::device_channel::cancel_phone_pairing_session,
            // 系统模块
            commands::system::greet,
            commands::system::get_system_info,
            commands::app_update::check_app_update,
            commands::app_update::download_app_update,
            commands::app_update::install_app_update,
            commands::app_update::discard_app_update,
            commands::app_update::quit_app,
            // 配置模块
            commands::config::get_all_config,
            commands::config::get_config,
            commands::config::set_config,
            commands::config::delete_config,
            commands::config::get_approval_policy,
            commands::config::set_approval_policy,
            commands::config::save_logo_color,
            commands::model_service::list_model_vendors,
            commands::model_service::get_model_preset,
            commands::model_service::list_model_profiles,
            commands::model_service::save_model_profile,
            commands::model_service::delete_model_profile,
            commands::model_service::export_model_profile,
            commands::model_service::verify_model_service,
            commands::model_service::import_model_profiles,
            commands::policy::list_policy_rules,
            commands::policy::save_policy_rule,
            commands::policy::set_policy_rule_enabled,
            commands::policy::delete_policy_rule,
            commands::file::write_text_file,
            commands::file::read_text_file,
            commands::skills::save_user_skill,
            commands::skills::delete_user_skill,
            // 服务器模块
            commands::server::list_servers,
            commands::server_form::save_server_form,
            commands::server_form::test_server_form,
            commands::server::list_saved_ssh_credentials,
            commands::server::save_ssh_credentials,
            commands::server::delete_ssh_credentials,
            commands::server::add_server,
            commands::server::update_server,
            commands::server::delete_server,
            commands::server::batch_delete_servers,
            commands::server::batch_update_server_policy,
            commands::server::batch_add_server_tags,
            commands::server::set_server_favorite,
            commands::server::test_server_connectivity,
            commands::server::test_server_ssh,
            commands::server::import_ssh_config,
            commands::server_import::preview_server_import,
            commands::server_import::commit_server_import,
            commands::server_import::discard_server_import,
            commands::server_import::save_server_import_template,
            commands::server_import::open_server_remote_desktop,
            // 交互式终端模块
            commands::terminal::open_terminal_session,
            commands::terminal::explain_terminal_selection,
            commands::terminal::list_terminal_sessions,
            commands::terminal::close_all_terminal_sessions,
            commands::terminal::write_terminal_session,
            commands::terminal::resize_terminal_session,
            commands::terminal::close_terminal_session,
            commands::workspace::open_detached_workspace_window,
            commands::workspace::focus_detached_workspace_window,
            commands::workspace::dock_detached_workspace_window,
            // SFTP 文件传输模块
            commands::sftp::open_sftp_session,
            commands::sftp::list_sftp_sessions,
            commands::sftp::close_sftp_session,
            commands::sftp::close_all_sftp_sessions,
            commands::sftp::sftp_list,
            commands::sftp::sftp_upload,
            commands::sftp::sftp_upload_transfer,
            commands::sftp::sftp_stage_upload_drop,
            commands::sftp::sftp_inspect_local_upload,
            commands::sftp::sftp_download_transfer,
            commands::sftp::sftp_open_download_folder,
            commands::sftp::sftp_prepare_drag_download,
            commands::sftp::sftp_release_drag_download,
            commands::sftp::sftp_cancel_transfer,
            commands::sftp::sftp_download,
            commands::sftp::sftp_mkdir,
            commands::sftp::sftp_rename,
            commands::sftp::sftp_copy,
            commands::sftp::sftp_chmod,
            commands::sftp::sftp_delete,
            commands::sftp::sftp_archive,
            // 敏感库：扫描只在当前 IPC 调用内处理原文，持久化结果均为脱敏数据
            commands::sensitive::list_sensitive_entries,
            commands::sensitive::scan_sensitive_content,
            commands::sensitive::update_sensitive_status,
            commands::sensitive::delete_sensitive_entry,
            commands::sensitive::export_sensitive_csv,
            commands::workbench::execute_workbench_command,
            commands::inspection::run_inspection_probe,
            commands::batch::execute_batch_target,
            commands::batch::generate_batch_command,
            commands::copilot::copilot_chat,
            commands::copilot::explain_copilot_command,
            commands::copilot::ask_workspace_assistant,
            commands::copilot::get_ai_lock,
            commands::copilot::set_ai_lock,
            commands::copilot::list_ai_approvals,
            commands::copilot::list_ai_approval_details,
            commands::copilot::reject_ai_approval,
            commands::copilot::approve_ai_approval,
            // 部署与发布模块
            commands::deployment::list_deploy_targets,
            commands::deployment::authorize_deploy_artifact_root,
            commands::deployment::list_deploy_artifact_roots,
            commands::deployment::register_deploy_artifact,
            commands::deployment::list_deploy_artifacts,
            commands::deployment::revoke_deploy_artifact,
            commands::deployment::save_deploy_target,
            commands::deployment::delete_deploy_target,
            commands::deployment::list_deployment_groups,
            commands::deployment::save_deployment_group,
            commands::deployment::delete_deployment_group,
            commands::deployment::list_deployment_history,
            commands::deployment::deploy_target,
            commands::deployment::rollback_deploy_target,
            commands::deployment::deploy_group,
            // 数据库连接与查询
            commands::database::list_database_connections,
            commands::database_agent::read_database_agent,
            commands::resource_connection::list_resource_connections,
            commands::resource_connection::test_resource_connection,
            commands::resource_connection::save_resource_connection,
            commands::resource_connection::update_resource_connection,
            commands::resource_connection::delete_resource_connection,
            commands::resource_connection::get_resource_connection_capabilities,
            commands::resource_connection::read_consul_metadata,
            commands::database_driver::choose_database_driver_file,
            commands::database_driver::clear_database_driver_file,
            commands::database_driver::list_database_driver_versions,
            commands::database_driver::import_database_driver,
            commands::database_driver::activate_database_driver,
            commands::database_driver::rollback_database_driver,
            commands::database::add_database_connection,
            commands::database::update_database_connection,
            commands::database::delete_database_connection,
            commands::database::test_database_connection,
            commands::database::test_saved_database_connection,
            commands::database::execute_database_query,
            commands::database::list_sql_databases,
            commands::database::list_database_tables,
            commands::database::list_database_columns,
            commands::database::add_database_column,
            commands::database::drop_database_column,
            commands::database::get_table_ddl,
            commands::database::list_redis_keys,
            commands::database::get_redis_value,
            commands::database::scan_redis_keys,
            commands::database::inspect_redis_key,
            commands::database::search_cluster_health,
            commands::database::list_search_indices,
            commands::database::get_search_mapping,
            commands::database::search_documents,
            commands::database::list_minio_buckets,
            commands::database::list_minio_objects,
            commands::database::get_minio_object_metadata,
            commands::database::download_minio_object,
            commands::database::browse_mongo,
            commands::database::export_mongo_page,
            commands::database::revoke_mongo_export,
            commands::database::list_mongo_collections,
            commands::database::query_mongo_collection,
            // 审核日志模块
            commands::audit::get_audit_logs,
            commands::audit::get_audit_logs_page,
            commands::audit::add_audit_log,
            commands::alerts::send_alert_webhook,
            commands::alerts::save_alert_webhook_url,
            commands::alerts::get_alert_webhook_status,
            commands::alerts::delete_alert_webhook_url,
            commands::alerts::send_alert_channel,
            commands::alerts::save_alert_channel_url,
            commands::alerts::get_alert_channel_status,
            commands::alerts::delete_alert_channel_url,
            commands::alerts::save_alert_email_config,
            commands::alerts::get_alert_email_config,
            // MCP 接入中心
            commands::mcp::get_mcp_status,
            commands::mcp::test_mcp_connection,
            commands::mcp::start_mcp_http,
            commands::mcp::stop_mcp_http,
            commands::mcp::list_mcp_tokens,
            commands::mcp::preview_mcp_token_scope,
            commands::mcp::create_mcp_token,
            commands::mcp::revoke_mcp_token,
            commands::mcp::get_mcp_client_config,
            commands::mcp::inject_mcp_client_config,
            commands::mcp::list_mcp_clients,
            commands::mcp::list_mcp_tools,
            commands::mcp::test_mcp_token,
        ])
        .build(tauri::generate_context!())
        .unwrap_or_else(|_| startup::fail("桌面运行环境初始化失败，请检查应用安装和系统运行组件。"))
        .run(|app, event| {
            if matches!(
                event,
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
            ) {
                let host = app.state::<services::database_agent::desktop::DesktopHost>();
                if host.shutdown().is_err() {
                    if let tauri::RunEvent::ExitRequested { ref api, code, .. } = event {
                        if code != Some(tauri::RESTART_EXIT_CODE) {
                            api.prevent_exit();
                            log::error!(target: "database_agent", "助手清理或审计未确认，已阻止退出并保留标记");
                            return;
                        }
                    }
                    // 最终 Exit 和重启不可拦截。仅在宿主确认回收和全部审计终态后清标。
                    log::error!(target: "database_agent", "数据库助手清理未确认，保留清理标记，下次启动继续禁用");
                }
                let state = app.state::<AppState>();
                let _ = tauri::async_runtime::block_on(services::mcp::McpService::stop_http(
                    &state.mcp,
                ));
                state.terminals.close_all();
                state.sftps.close_all();
            }
        });
}
