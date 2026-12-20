use std::time::Instant;

use serde::{Deserialize, Serialize};
use tauri::{
    ipc::{InvokeBody, Request},
    Manager, WebviewWindow,
};
use uuid::Uuid;

use crate::{
    error::CommandError,
    services::database_agent::desktop::{DesktopError, DesktopHost, DesktopRead, DesktopReply},
    state::AppState,
};

#[derive(Serialize)]
pub(crate) struct DesktopFailure {
    request_id: Uuid,
    #[serde(flatten)]
    error: CommandError,
}

impl From<DesktopError> for CommandError {
    fn from(error: DesktopError) -> Self {
        let (code, message) = match error {
            DesktopError::AuditUnavailable => (
                "DB_AGENT_AUDIT_UNAVAILABLE",
                "数据库助手审计不可用，已关闭入口",
            ),
            DesktopError::CleanupPending => (
                "DB_AGENT_CLEANUP_PENDING",
                "数据库助手清理未确认，已停止接单",
            ),
            DesktopError::Timeout => ("DB_AGENT_TIMEOUT", "数据库助手请求已超时"),
            DesktopError::Busy => ("DB_AGENT_BUSY", "数据库助手正在处理其他请求"),
            DesktopError::InvalidInput | DesktopError::InvalidConnection => {
                ("DB_AGENT_INVALID_INPUT", "数据库助手请求参数无效")
            }
            DesktopError::HelperUnavailable => (
                "DB_AGENT_HELPER_UNAVAILABLE",
                "未能确认已安装且受信任的受限数据库助手，已拒绝请求",
            ),
            DesktopError::WindowDenied | DesktopError::Denied => {
                ("DB_AGENT_DENIED", "数据库助手请求未获授权")
            }
            DesktopError::Closed => ("DB_AGENT_CLOSED", "数据库助手会话已关闭"),
            DesktopError::Unavailable => ("DB_AGENT_UNAVAILABLE", "数据库助手暂不可用"),
        };
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

// 在宿主入口解码，避免框架提前拒绝非法 ID 或额外字段而跳过拒绝审计。
fn decode(body: &InvokeBody) -> Option<DesktopRead> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        input: DesktopRead,
    }
    match body {
        InvokeBody::Json(value) if value.is_object() && value["input"].is_object() => {
            Envelope::deserialize(value)
                .ok()
                .map(|envelope| envelope.input)
        }
        _ => None,
    }
}

#[tauri::command]
pub(crate) async fn read_database_agent(
    window: WebviewWindow,
    request: Request<'_>,
) -> Result<DesktopReply, DesktopFailure> {
    let started_at = Instant::now();
    let request_id = Uuid::new_v4();
    // 请求解析、后台排队和所有拒绝分支都必须计入退出等待。
    let permit = window
        .state::<DesktopHost>()
        .admit()
        .map_err(|error| DesktopFailure {
            request_id,
            error: error.into(),
        })?;
    let main_window = window.label() == "main";
    let input = decode(request.body());
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<DesktopHost>().read_admitted(
            permit,
            &app.state::<AppState>().db,
            request_id,
            main_window,
            input,
            started_at,
        )
    })
    .await
    .unwrap_or(Err(DesktopError::Unavailable))
    .map_err(|error| DesktopFailure {
        request_id,
        error: error.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{database::Database, services::audit::AuditService};
    use serde_json::json;

    #[test]
    fn desktop_denials_are_audited_with_their_own_request_id() {
        let dir = tempfile::tempdir().expect("测试目录");
        let host = DesktopHost::new(&dir.path().join("cleanup"));
        let db = Database::init(":memory:").expect("内存审计");
        let mut ids = std::collections::HashSet::new();
        for (main, id, expected) in [
            (false, json!(71), DesktopError::WindowDenied),
            (true, json!(-1), DesktopError::InvalidConnection),
            (true, json!("untrusted-marker"), DesktopError::InvalidInput),
            (true, json!(71), DesktopError::HelperUnavailable),
            (true, json!(71), DesktopError::Closed),
        ] {
            let permit = host.admit().expect("先接收命令");
            if expected == DesktopError::Closed {
                assert_eq!(host.shutdown(), Err(DesktopError::CleanupPending));
                assert!(matches!(host.admit(), Err(DesktopError::Closed)));
            }
            let input = decode(&InvokeBody::Json(json!({"input": {
                "connectionId": id, "timeoutMs": 500,
                "action": { "kind": "testConnection" }
            }})));
            let request_id = Uuid::new_v4();
            assert!(ids.insert(request_id));
            let error = host
                .read_admitted(permit, &db, request_id, main, input, Instant::now())
                .expect_err("拒绝");
            assert_eq!(error, expected);
            let failure = serde_json::to_value(DesktopFailure {
                request_id,
                error: error.into(),
            })
            .expect("错误回执");
            assert_eq!(failure["request_id"], request_id.to_string());
            if expected == DesktopError::HelperUnavailable {
                assert_eq!(failure["code"], "DB_AGENT_HELPER_UNAVAILABLE");
            }
            let logs = AuditService::get_logs(&db, 50).expect("读取审计");
            let matched: Vec<_> = logs
                .iter()
                .filter(|row| row.command.contains(&request_id.to_string()))
                .collect();
            assert_eq!(matched.len(), 2);
            assert!(matched.iter().any(|row| row.result == "attempt"));
            assert!(matched
                .iter()
                .any(|row| row.result == format!("denied {expected:?}")));
            assert!(logs
                .iter()
                .all(|row| !row.command.contains("untrusted-marker")));
        }
        host.shutdown().expect("终态确认");
        host.shutdown().expect("重复退出");
    }

    #[test]
    fn desktop_never_accepts_grants_secrets_or_unbounded_actions() {
        let input = json!({
            "connectionId": 71, "timeoutMs": 500,
            "action": { "kind": "readRows", "namespace": "reports", "name": "ledger", "limit": 1 }
        });
        for field in [
            "connection_ref",
            "connectionRef",
            "session",
            "requestId",
            "scope",
            "helper",
            "sql",
            "password",
            "dsn",
            "keyring",
            "sqlite",
            "credentialsRef",
            "cursor",
        ] {
            for key in ["", "/action"] {
                let mut changed = input.clone();
                changed.pointer_mut(key).expect("请求对象")[field] = json!("unexpected");
                assert!(
                    serde_json::from_value::<DesktopRead>(changed).is_err(),
                    "{key}/{field}"
                );
            }
        }
        for action in [
            json!({"kind":"testConnection", "sql":"unexpected"}),
            json!({"kind":"executeWrite"}),
            json!({"kind":"listNamespaces", "limit":201}),
            json!({"kind":"readRows", "namespace":"reports", "limit":1}),
        ] {
            let mut changed = input.clone();
            changed["action"] = action;
            assert!(serde_json::from_value::<DesktopRead>(changed).is_err());
        }
    }
}
