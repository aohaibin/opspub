use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{ipc::Channel, AppHandle, State};
use uuid::Uuid;

use crate::services::app_update::{self, AppUpdateService, UpdateDetails, UpdateSelection};

#[derive(Serialize)]
pub struct DownloadProgress {
    loaded: u64,
    total: Option<u64>,
}

#[tauri::command]
pub async fn check_app_update(
    app: AppHandle,
    updater: State<'_, AppUpdateService>,
    selection: UpdateSelection,
    quiet: bool,
) -> Result<Option<UpdateDetails>, String> {
    updater.check(&app, selection, quiet).await
}

#[tauri::command]
pub async fn download_app_update(
    updater: State<'_, AppUpdateService>,
    id: Uuid,
    on_progress: Channel<DownloadProgress>,
) -> Result<(), String> {
    let mut loaded = 0;
    let mut last_report: Option<Instant> = None;
    updater
        .download(id, |length, total| {
            loaded += length as u64;
            if last_report.is_none_or(|last| last.elapsed() >= Duration::from_millis(100))
                || total == Some(loaded)
            {
                let _ = on_progress.send(DownloadProgress { loaded, total });
                last_report = Some(Instant::now());
            }
        })
        .await
}

#[tauri::command]
pub async fn install_app_update(app: AppHandle, id: Uuid) -> Result<(), String> {
    app_update::install(&app, id).await
}

#[tauri::command]
pub fn discard_app_update(updater: State<'_, AppUpdateService>, id: Uuid) -> Result<(), String> {
    updater.discard(id)
}

#[tauri::command]
pub async fn quit_app(app: AppHandle) {
    app_update::quit(app).await;
}
