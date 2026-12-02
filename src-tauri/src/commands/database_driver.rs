use crate::{
    error::CommandError,
    models::database_driver::{
        DriverFileSelection, DriverImportRequest, DriverVersionInfo, DriverVersionKey,
        DriverVersionRequest,
    },
    services::{
        audit::AuditService,
        database_driver::{DatabaseDriverService, DriverError},
    },
    state::AppState,
};
use std::path::Path;
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

impl From<DriverError> for CommandError {
    fn from(error: DriverError) -> Self {
        Self {
            code: error.code().into(),
            message: error.to_string(),
        }
    }
}

#[tauri::command]
pub async fn choose_database_driver_file(
    window: WebviewWindow,
) -> Result<Option<DriverFileSelection>, CommandError> {
    let app = window.app_handle().clone();
    let owner = window.label().to_owned();
    let ticket = app
        .state::<DatabaseDriverService>()
        .begin_selection(&owner)?;
    let (send, receive) = tokio::sync::oneshot::channel();
    // WebView 只取得票据和显示用文件名。文件句柄由原生选择结果在后台打开。
    let dialog = app.dialog().file().set_title("选择本机离线驱动包");
    #[cfg(any(windows, target_os = "macos"))]
    let dialog = dialog.set_parent(&window);
    dialog.pick_file(move |file| {
        let _ = send.send(file);
    });
    let path = receive
        .await
        .map_err(|_| DriverError::FileOperation)?
        .map(|file| file.into_path().map_err(|_| DriverError::InvalidPath))
        .transpose()?;
    tauri::async_runtime::spawn_blocking(move || {
        let data_dir = app
            .path()
            .app_data_dir()
            .map_err(|_| DriverError::FileOperation)?;
        app.state::<DatabaseDriverService>().finish_selection(
            &owner,
            ticket,
            path.as_deref(),
            &data_dir,
        )
    })
    .await
    .map_err(|_| DriverError::FileOperation)?
    .map_err(CommandError::from)
}

#[tauri::command]
pub fn clear_database_driver_file(window: WebviewWindow) -> Result<(), CommandError> {
    window
        .state::<DatabaseDriverService>()
        .clear_selection(window.label())
        .map_err(CommandError::from)
}

pub fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    let Some(service) = window.try_state::<DatabaseDriverService>() else {
        return;
    };
    let result = match event {
        tauri::WindowEvent::Focused(true) => service.change_window(window.label()),
        tauri::WindowEvent::Focused(false) => service.lose_focus(window.label()),
        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
            service.clear_selection(window.label())
        }
        _ => return,
    };
    if let Err(error) = result {
        log::warn!("驱动包选择清除失败 result={}", error.code());
    }
}

#[tauri::command]
pub async fn list_database_driver_versions(
    app: AppHandle,
) -> Result<Vec<DriverVersionInfo>, CommandError> {
    run_operation(app, "驱动清单", None, DatabaseDriverService::list).await
}

#[tauri::command]
pub async fn import_database_driver(
    window: WebviewWindow,
    request: DriverImportRequest,
) -> Result<(), CommandError> {
    let key = request.package.validated().ok();
    let owner = window.label().to_owned();
    run_operation(
        window.app_handle().clone(),
        "导入驱动包",
        key,
        move |service, data_dir| service.import(data_dir, &owner, request),
    )
    .await
}

#[tauri::command]
pub async fn activate_database_driver(
    app: AppHandle,
    request: DriverVersionRequest,
) -> Result<(), CommandError> {
    let key = request.package.validated().ok();
    run_operation(app, "激活驱动版本", key, move |service, data_dir| {
        service.select(data_dir, request, false)
    })
    .await
}

#[tauri::command]
pub async fn rollback_database_driver(
    app: AppHandle,
    request: DriverVersionRequest,
) -> Result<(), CommandError> {
    let key = request.package.validated().ok();
    run_operation(app, "回滚驱动版本", key, move |service, data_dir| {
        service.select(data_dir, request, true)
    })
    .await
}

async fn run_operation<T: Send + 'static>(
    app: AppHandle,
    operation: &'static str,
    key: Option<DriverVersionKey>,
    run: impl FnOnce(&DatabaseDriverService, &Path) -> Result<T, DriverError> + Send + 'static,
) -> Result<T, CommandError> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .path()
            .app_data_dir()
            .map_err(|_| DriverError::FileOperation)
            .and_then(|data_dir| run(&app.state::<DatabaseDriverService>(), &data_dir));
        let status = result.as_ref().map_or_else(|error| error.code(), |_| "OK");
        let audit_action = match key {
            Some(key) => format!(
                "{operation} id={} version={} sha256={}",
                key.driver_id, key.version, key.sha256
            ),
            None => operation.to_owned(),
        };
        if result.is_err() {
            log::warn!("{audit_action} result={status}");
        } else {
            log::info!("{audit_action} result={status}");
        }
        // 成功的清单查看无需写入审计。已提交的文件操作仍返回真实状态，审计失败单独告警。
        if (operation != "驱动清单" || result.is_err())
            && AuditService::add_log(
                &app.state::<AppState>().db,
                "本机",
                &audit_action,
                "desktop",
                status,
            )
            .is_err()
        {
            log::warn!("{audit_action} result={status} audit=WRITE_FAILED");
        }
        result
    })
    .await;
    match result {
        Ok(result) => result.map_err(CommandError::from),
        Err(_) => {
            log::warn!("{operation} result=DRIVER_FILE_OPERATION");
            Err(DriverError::FileOperation.into())
        }
    }
}
