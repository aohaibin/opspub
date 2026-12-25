use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, Window, WindowEvent};

use crate::error::CommandError;

pub const DETACHED_CLOSED_EVENT: &str = "detached-workspace-closed";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DetachedWorkspaceEvent {
    kind: String,
    id: String,
    label: String,
}

fn window_label(kind: &str, id: &str) -> String {
    // Tauri window labels only allow alphanumeric characters, `-`, `/`, `:` and `_`.
    // Use a hyphen separator instead of `.` so opening a detached workspace does not
    // fail before the WebView is created.
    format!("detached-{kind}-{}", URL_SAFE_NO_PAD.encode(id.as_bytes()))
}

fn validate_kind(kind: &str) -> Result<(), CommandError> {
    if matches!(kind, "terminal" | "sftp" | "sql") {
        Ok(())
    } else {
        Err(CommandError {
            code: "INVALID_INPUT".into(),
            message: "只支持终端、SFTP 和 SQL 查询窗口".into(),
        })
    }
}

#[tauri::command]
// Windows 上同步 IPC 会占住 WebView2 创建新窗口所需的消息循环，导致两个窗口都失去响应。
// 保持异步命令，让 Tauri 在运行时线程上创建窗口。
pub async fn open_detached_workspace_window(
    app: AppHandle,
    kind: String,
    id: String,
    title: String,
    sftp_state: Option<String>,
    preferred_size: Option<[u32; 2]>,
) -> Result<String, CommandError> {
    validate_kind(&kind)?;
    if id.trim().is_empty() {
        return Err(CommandError {
            code: "INVALID_INPUT".into(),
            message: "独立窗口缺少会话 ID".into(),
        });
    }

    let label = window_label(&kind, &id);
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        if kind == "sftp" {
            if let Some(state) = sftp_state {
                let _ = window.emit_to(label.as_str(), "detached-sftp-state", state);
            }
        }
        return Ok(label);
    }

    let route_id = urlencoding::encode(&id);
    let state_query = sftp_state
        .filter(|state| kind == "sftp" && !state.trim().is_empty())
        .map(|state| format!("?state={}", urlencoding::encode(&state)))
        .unwrap_or_default();
    // Tauri 将 App 路径与应用地址做 URL join，片段不会参与资源请求。
    // 让 HashRouter 首次挂载就进入目标会话，避免加载回调里再同步查询 URL 和导航。
    let route = format!("index.html#/detached/{kind}/{route_id}{state_query}");
    // 创建时直接使用逻辑尺寸，避免新窗口先闪到默认大小再跳变。换屏后以可用工作区为上限。
    let [width, height] = preferred_size
        .filter(|[w, h]| *w >= 540 && *h >= 360)
        .unwrap_or([if kind == "terminal" { 1120 } else { 1180 }, 760]);
    let (max_width, max_height) = app.primary_monitor().ok().flatten().map_or(
        (1120.0, 760.0),
        |monitor| {
            let area = monitor.work_area().size.to_logical::<f64>(monitor.scale_factor());
            (area.width.floor().max(540.0), area.height.floor().max(360.0))
        },
    );
    WebviewWindowBuilder::new(&app, &label, WebviewUrl::App(route.into()))
        .disable_drag_drop_handler()
        .title(format!("OpsPub · {title}"))
        .inner_size(f64::from(width).min(max_width), f64::from(height).min(max_height))
        .min_inner_size(540.0, 360.0)
        .center()
        .resizable(true)
        .decorations(false)
        .focused(true)
        .build()
        .map_err(|error| CommandError {
            code: "WINDOW_CREATE_FAILED".into(),
            message: format!("创建独立窗口失败: {error}"),
        })?;

    Ok(label)
}

#[tauri::command]
pub async fn focus_detached_workspace_window(
    app: AppHandle,
    kind: String,
    id: String,
) -> Result<(), CommandError> {
    validate_kind(&kind)?;
    let label = window_label(&kind, &id);
    let window = app.get_webview_window(&label).ok_or_else(|| CommandError {
        code: "WINDOW_NOT_FOUND".into(),
        message: "独立窗口不存在或已关闭".into(),
    })?;
    let _ = window.show();
    let _ = window.unminimize();
    window.set_focus().map_err(|error| CommandError {
        code: "WINDOW_FOCUS_FAILED".into(),
        message: format!("聚焦独立窗口失败: {error}"),
    })
}

#[tauri::command]
pub async fn dock_detached_workspace_window(
    app: AppHandle,
    kind: String,
    id: String,
) -> Result<(), CommandError> {
    validate_kind(&kind)?;
    let label = window_label(&kind, &id);
    if let Some(window) = app.get_webview_window(&label) {
        // close 走正常的 CloseRequested 生命周期，失败时再用 destroy 兜底，
        // 避免窗口已经失去响应时主窗口永远保留“已拆出”状态。
        if let Err(close_error) = window.close() {
            log::warn!("关闭独立窗口失败，尝试强制销毁 label={label}: {close_error}");
            window.destroy().map_err(|destroy_error| CommandError {
                code: "WINDOW_CLOSE_FAILED".into(),
                message: format!("关闭独立窗口失败: {destroy_error}"),
            })?;
        }
    }
    Ok(())
}

/// 独立窗口关闭时只通知主窗口清理 UI 状态，不关闭 Rust 侧 SSH/SFTP 会话。
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    if !matches!(event, WindowEvent::Destroyed) {
        return;
    }
    // 独立窗口关闭后只清理主窗口中的标签状态，不主动结束 Rust 侧会话。
    let label = window.label();
    let (kind, encoded_id) = if let Some(encoded) = label.strip_prefix("detached-terminal-") {
        ("terminal", encoded)
    } else if let Some(encoded) = label.strip_prefix("detached-sftp-") {
        ("sftp", encoded)
    } else if let Some(encoded) = label.strip_prefix("detached-sql-") {
        ("sql", encoded)
    } else {
        return;
    };
    let Ok(decoded_id) = URL_SAFE_NO_PAD.decode(encoded_id) else {
        return;
    };
    let Ok(id) = String::from_utf8(decoded_id) else {
        return;
    };
    let payload = DetachedWorkspaceEvent {
        kind: kind.into(),
        id,
        label: label.into(),
    };
    let _ = window.app_handle().emit_to("main", DETACHED_CLOSED_EVENT, payload);
}
