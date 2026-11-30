use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use uuid::Uuid;

use crate::state::AppState;

const PREFERENCES_KEY: &str = "updater.preferences";
const OFFICIAL: &str = "https://www.opspub.com/download/";
const MIRROR: &str = "https://gitee.com/aohai/opspub/raw/master/";
const GITHUB: &str = "https://github.com/aohaibin/opspub/releases/latest/download/latest.json";

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateSource {
    Official,
    Mirror,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Stable,
    Beta,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSelection {
    source: UpdateSource,
    channel: UpdateChannel,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedPreferences {
    #[serde(flatten)]
    selection: UpdateSelection,
    download_mode: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDetails {
    id: Uuid,
    version: String,
    date: Option<String>,
    body: Option<String>,
}

struct PendingUpdate {
    id: Uuid,
    selection: UpdateSelection,
    quiet: bool,
    update: Update,
    bytes: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct AppUpdateService(Mutex<Option<PendingUpdate>>);

impl AppUpdateService {
    pub async fn check(
        &self,
        app: &AppHandle,
        selection: UpdateSelection,
        quiet: bool,
    ) -> Result<Option<UpdateDetails>, String> {
        let file = match selection.channel {
            UpdateChannel::Stable => "update.json",
            UpdateChannel::Beta => "update-beta.json",
        };
        let sources = match (selection.source, selection.channel) {
            (UpdateSource::Official, UpdateChannel::Stable) => {
                vec![format!("{OFFICIAL}{file}"), GITHUB.to_owned()]
            }
            (UpdateSource::Official, UpdateChannel::Beta) => vec![format!("{OFFICIAL}{file}")],
            (UpdateSource::Mirror, _) => vec![format!("{MIRROR}{file}")],
        };
        let endpoints = sources
            .iter()
            .map(|source| source.parse::<tauri::Url>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        let mut builder = app
            .updater_builder()
            .endpoints(endpoints)
            .map_err(|error| error.to_string())?
            .timeout(Duration::from_secs(20));
        if selection.channel == UpdateChannel::Stable {
            builder = builder.version_comparator(|current, release| {
                release.version.pre.is_empty() && release.version > current
            });
        }
        // NSIS only relaunches in the foreground path. A quiet exit uses /S without /R.
        #[cfg(windows)]
        {
            builder = if quiet {
                builder.installer_arg("/S")
            } else {
                builder.installer_args(["/P", "/R"])
            };
        }
        *self.0.lock().map_err(|error| error.to_string())? = None;
        let result = builder
            .build()
            .map_err(|error| error.to_string())?
            .check()
            .await
            .map_err(|error| error.to_string())?;
        let mut pending = self.0.lock().map_err(|error| error.to_string())?;
        let Some(mut update) = result else {
            *pending = None;
            return Ok(None);
        };
        // The short manifest deadline should not limit downloads of full installers.
        update.timeout = None;
        let id = Uuid::new_v4();
        let details = UpdateDetails {
            id,
            version: update.version.clone(),
            date: update.raw_json["pub_date"].as_str().map(str::to_owned),
            body: update.body.clone(),
        };
        *pending = Some(PendingUpdate {
            id,
            selection,
            quiet,
            update,
            bytes: None,
        });
        Ok(Some(details))
    }

    pub async fn download(
        &self,
        id: Uuid,
        report: impl FnMut(usize, Option<u64>),
    ) -> Result<(), String> {
        let update = self
            .0
            .lock()
            .map_err(|error| error.to_string())?
            .as_ref()
            .filter(|pending| pending.id == id)
            .map(|pending| pending.update.clone())
            .ok_or("更新信息已变更，请重新检查")?;
        let bytes = update
            .download(report, || {})
            .await
            .map_err(|error| error.to_string())?;
        if let Some(pending) = self
            .0
            .lock()
            .map_err(|error| error.to_string())?
            .as_mut()
            .filter(|pending| pending.id == id)
        {
            pending.bytes = Some(bytes);
            return Ok(());
        }
        Err("更新信息已变更，请重新检查".into())
    }

    pub fn discard(&self, id: Uuid) -> Result<(), String> {
        let mut pending = self.0.lock().map_err(|error| error.to_string())?;
        if pending.as_ref().is_some_and(|update| update.id == id) {
            *pending = None;
        }
        Ok(())
    }

    fn take_ready(&self, id: Uuid) -> Result<PendingUpdate, String> {
        let mut pending = self.0.lock().map_err(|error| error.to_string())?;
        if pending
            .as_ref()
            .is_some_and(|update| update.id == id && update.bytes.is_some())
        {
            return pending.take().ok_or_else(|| "更新包尚未下载完成".into());
        }
        Err("更新信息已变更或更新包尚未下载完成".into())
    }

    fn quiet_update(&self, state: &AppState) -> Option<Uuid> {
        let raw = state.db.get_config(PREFERENCES_KEY).ok()??;
        let prefs: SavedPreferences = serde_json::from_str(&raw).ok()?;
        let pending = self.0.lock().ok()?;
        let pending = pending.as_ref()?;
        (prefs.download_mode == "auto_quiet"
            && pending.quiet
            && prefs.selection == pending.selection
            && pending.bytes.is_some()
            && !state.sftps.has_active_transfers())
        .then_some(pending.id)
    }
}

pub async fn install(app: &AppHandle, id: Uuid) -> Result<(), String> {
    let updater = app.state::<AppUpdateService>();
    let pending = updater.take_ready(id)?;
    let state = app.state::<AppState>();
    state.terminals.close_all();
    state.sftps.close_all();
    let _ = super::mcp::McpService::stop_http(&state.mcp).await;
    let (result, pending) = tauri::async_runtime::spawn_blocking(move || {
        let bytes = pending.bytes.as_deref().ok_or("更新包尚未下载完成")?;
        Ok::<_, String>((pending.update.install(bytes), pending))
    })
    .await
    .map_err(|error| error.to_string())??;
    if let Err(error) = result {
        let mut saved = updater.0.lock().map_err(|error| error.to_string())?;
        if saved.is_none() {
            *saved = Some(pending);
        }
        return Err(error.to_string());
    }
    Ok(())
}

pub async fn quit(app: AppHandle) {
    let id = app
        .state::<AppUpdateService>()
        .quiet_update(&app.state::<AppState>());
    if let Some(id) = id {
        if let Err(error) = install(&app, id).await {
            log::error!("退出时安装更新失败：{error}");
        }
    }
    app.exit(0);
}
