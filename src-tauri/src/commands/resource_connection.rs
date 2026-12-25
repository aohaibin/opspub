use serde::{Deserialize, Deserializer};
use tauri::ipc::{CommandArg, CommandItem, InvokeError};
use tauri::{AppHandle, Manager, Runtime, State};

use crate::database::Database;
use crate::error::{AppError, CommandError};
use crate::models::{
    DatabaseConnection, DatabaseConnectionInput, DatabaseProbeResult, ResourceCapabilities,
};
use crate::services::database_connection::{consul, DatabaseConnectionService};
use crate::services::resource_connection::{self, ResourceAdapter, ResourceConnectionPage};
use crate::state::AppState;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ResourceConnectionTestRequest {
    Draft { input: DatabaseConnectionInput },
    Saved { id: i64 },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ResourceConnectionCapabilityRequest {
    Engine { engine: String },
    Saved { id: i64 },
}

pub struct ResourceArg<T>(T);

impl<'de, T: Deserialize<'de>> ResourceArg<T> {
    fn parse(input: impl Deserializer<'de>) -> Result<Self, CommandError> {
        // Serde 的类型错误可能回显输入值，统一在 IPC 参数边界替换文案。
        T::deserialize(input)
            .map(Self)
            .map_err(|_| command_error("RESOURCE_INVALID_CONFIG", "资源连接请求格式无效"))
    }
}

impl<'de, T: Deserialize<'de>, R: Runtime> CommandArg<'de, R> for ResourceArg<T> {
    fn from_command(command: CommandItem<'de, R>) -> Result<Self, InvokeError> {
        Self::parse(command).map_err(InvokeError::from)
    }
}

#[tauri::command]
pub fn list_resource_connections(
    state: State<'_, AppState>,
    limit: ResourceArg<Option<u16>>,
    cursor: ResourceArg<Option<i64>>,
) -> Result<ResourceConnectionPage, CommandError> {
    resource_connection::list_connections(&state.db, limit.0, cursor.0).map_err(resource_error)
}

#[tauri::command]
pub async fn test_resource_connection(
    app: AppHandle,
    request: ResourceArg<ResourceConnectionTestRequest>,
) -> Result<DatabaseProbeResult, CommandError> {
    match request.0 {
        ResourceConnectionTestRequest::Draft { input } => {
            validate_input(&input)?;
            run_resource_operation(app, move |db| {
                probe_response(DatabaseConnectionService::test_draft(db, input))
            })
            .await
        }
        ResourceConnectionTestRequest::Saved { id } => {
            probe_response(DatabaseConnectionService::test_saved(&app.state::<AppState>().db, id).await)
        }
    }
}

#[tauri::command]
pub async fn read_consul_metadata(
    state: State<'_, AppState>,
    request: ResourceArg<consul::ReadRequest>,
) -> Result<consul::ReadResult, CommandError> {
    consul::read(&state.db, request.0).await.map_err(resource_error)
}

#[tauri::command]
pub async fn save_resource_connection(
    app: AppHandle,
    input: ResourceArg<DatabaseConnectionInput>,
    request_id: ResourceArg<Option<uuid::Uuid>>,
) -> Result<DatabaseConnection, CommandError> {
    let input = input.0;
    validate_input(&input)?;
    run_resource_operation(app, move |db| {
        DatabaseConnectionService::create_with_request_id(db, input, request_id.0)
            .map_err(resource_error)
    })
    .await
}

#[tauri::command]
pub async fn update_resource_connection(
    app: AppHandle,
    id: ResourceArg<i64>,
    input: ResourceArg<DatabaseConnectionInput>,
) -> Result<DatabaseConnection, CommandError> {
    let input = input.0;
    validate_input(&input)?;
    run_resource_operation(app, move |db| {
        DatabaseConnectionService::update(db, id.0, input).map_err(resource_error)
    })
    .await
}

#[tauri::command]
pub async fn delete_resource_connection(
    app: AppHandle,
    id: ResourceArg<i64>,
) -> Result<bool, CommandError> {
    run_resource_operation(app, move |db| {
        DatabaseConnectionService::delete(db, id.0).map_err(resource_error)
    })
    .await
}

#[tauri::command]
pub fn get_resource_connection_capabilities(
    state: State<'_, AppState>,
    request: ResourceArg<ResourceConnectionCapabilityRequest>,
) -> Result<ResourceCapabilities, CommandError> {
    match request.0 {
        ResourceConnectionCapabilityRequest::Engine { engine } => {
            ResourceAdapter::for_engine(&engine).map(|adapter| adapter.capabilities)
        }
        ResourceConnectionCapabilityRequest::Saved { id } => {
            resource_connection::connection_capabilities(&state.db, id)
        }
    }
    .map_err(resource_error)
}

async fn run_resource_operation<T: Send + 'static>(
    app: AppHandle,
    operation: impl FnOnce(&Database) -> Result<T, CommandError> + Send + 'static,
) -> Result<T, CommandError> {
    tauri::async_runtime::spawn_blocking(move || operation(&app.state::<AppState>().db))
        .await
        .map_err(|_| command_error("INTERNAL", "资源连接后台任务异常结束"))?
}

fn validate_input(input: &DatabaseConnectionInput) -> Result<(), CommandError> {
    // 已保存的凭据只通过 saved 探测使用，避免将其发送到草稿指定的新目标。
    if input.connection_id.is_some() {
        return Err(command_error(
            "RESOURCE_INVALID_CONFIG",
            "连接输入请省略 connectionId，并通过单独的 id 参数指定已保存连接",
        ));
    }
    // 旧服务会把未知引擎映射为 INVALID_INPUT，新 IPC 保留资源错误码。
    ResourceAdapter::for_engine(&input.engine)
        .map(|_| ())
        .map_err(resource_error)
}

fn probe_response(
    result: Result<DatabaseProbeResult, AppError>,
) -> Result<DatabaseProbeResult, CommandError> {
    let result = result.map_err(resource_error)?;
    // 旧探测的 message 可能来自远端 stdout 或驱动错误，仅传回固定文案。
    if result.ok {
        Ok(DatabaseProbeResult {
            message: "资源连接成功".into(),
            ..result
        })
    } else {
        Err(command_error(
            result.error_code.unwrap_or("RESOURCE_REMOTE_FAILURE"),
            "资源连接测试失败",
        ))
    }
}

fn resource_error(error: AppError) -> CommandError {
    // 供应方错误和错误参数可能含敏感信息，跨 IPC 仅返回稳定错误码和固定文案。
    let (code, message) = match error {
        AppError::ResourceUnsupported(_) => ("RESOURCE_UNSUPPORTED", "当前资源或操作尚未接入"),
        AppError::ResourceInvalidConfig(_) | AppError::InvalidInput(_) => {
            ("RESOURCE_INVALID_CONFIG", "请检查资源连接或分页配置")
        }
        AppError::ResourceAuthRequired(_) => ("RESOURCE_AUTH_REQUIRED", "请检查资源凭据配置"),
        remote @ AppError::RemoteDatabase(_) => return remote.into(),
        AppError::SshCredentialRebindRequired => {
            ("SSH_CREDENTIAL_REBIND_REQUIRED", "SSH 凭据需重新绑定")
        }
        AppError::NotFound(_) => ("NOT_FOUND", "资源连接不存在"),
        AppError::Database(_) => ("DATABASE_ERROR", "资源连接数据访问失败"),
        AppError::Io(_) => ("IO_ERROR", "资源连接读写失败"),
        AppError::Json(_) => ("JSON_ERROR", "资源连接数据转换失败"),
        _ => ("INTERNAL", "资源连接操作失败"),
    };
    command_error(code, message)
}

fn command_error(code: &str, message: &str) -> CommandError {
    CommandError {
        code: code.into(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::IntoDeserializer;
    use serde_json::{json, Value};

    fn sqlite_input(host: &std::path::Path) -> Value {
        json!({"name":"连接 B","engine":"sqlite","serverId":0,"host":host,"port":0})
    }

    #[test]
    fn paged_list_reuses_connections_and_effective_capabilities() {
        let db = Database::init(":memory:").expect("init app database");
        let file = tempfile::NamedTempFile::new().expect("create test SQLite file");
        let input = sqlite_input(file.path());
        let create = |input| {
            DatabaseConnectionService::create(
                &db,
                serde_json::from_value(input).expect("decode connection input"),
            )
            .expect("save connection")
        };
        let first = create(input.clone());
        let second = create(Value::Object({
            let mut fields = input.as_object().expect("connection object").clone();
            fields.insert("name".into(), json!("连接 A"));
            fields
        }));

        let page = resource_connection::list_connections(&db, Some(1), None).expect("first page");
        assert_eq!(page.next_cursor, Some(second.id));
        assert_eq!(page.items[0].id, second.id);
        let page = resource_connection::list_connections(&db, Some(1), page.next_cursor)
            .expect("second page");
        assert_eq!(page.next_cursor, None);
        assert_eq!(page.items[0].id, first.id);
        let serialized = serde_json::to_value(&page).expect("serialize page");
        assert_eq!(serialized["nextCursor"], Value::Null);
        let item = &serialized["items"][0];
        assert_eq!(item["credentialsRef"], first.credentials_ref);
        assert_eq!(item["connectionMode"], "native");
        assert_eq!(item["tlsConfig"], "{}");
        assert_eq!(item["sshTunnel"], false);
        assert!(item.get("password").is_none());
        assert_eq!(
            resource_connection::connection_capabilities(&db, first.id)
                .expect("saved capabilities"),
            page.items[0].capabilities,
        );
        assert_eq!(
            resource_error(
                resource_connection::list_connections(&db, Some(201), None)
                    .err()
                    .expect("reject oversized page"),
            )
            .code,
            "RESOURCE_INVALID_CONFIG",
        );
        assert!(matches!(
            resource_connection::connection_capabilities(&db, 0),
            Err(AppError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn draft_and_saved_probe_requests_use_distinct_credential_paths() {
        let db = std::sync::Arc::new(Database::init(":memory:").expect("init app database"));
        let file = tempfile::NamedTempFile::new().expect("create test SQLite file");
        let mut input = sqlite_input(file.path());
        let request = serde_json::from_value(json!({"kind":"draft","input":input}))
            .expect("decode draft request");
        let ResourceConnectionTestRequest::Draft { input: draft } = request else {
            panic!("expected draft request");
        };
        validate_input(&draft).expect("validate draft");
        let created = DatabaseConnectionService::create(&db, draft.clone()).expect("save draft");
        assert!(
            probe_response(DatabaseConnectionService::test_draft(&db, draft.clone()))
                .expect("probe draft")
                .ok
        );
        let saved: ResourceConnectionTestRequest =
            serde_json::from_value(json!({"kind":"saved","id":created.id}))
                .expect("decode saved request");
        let ResourceConnectionTestRequest::Saved { id } = saved else {
            panic!("expected saved request");
        };
        assert!(
            probe_response(DatabaseConnectionService::test_saved(&db, id).await)
                .expect("probe saved")
                .ok
        );
        let updated = DatabaseConnectionService::update(&db, created.id, draft).expect("update");
        assert_eq!(updated.credentials_ref, created.credentials_ref);
        assert!(!DatabaseConnectionService::delete(&db, 0).expect("delete missing connection"));

        input["connectionId"] = json!(id);
        let draft = serde_json::from_value(input).expect("decode legacy input");
        assert_eq!(
            validate_input(&draft)
                .expect_err("reject saved reference in draft")
                .code,
            "RESOURCE_INVALID_CONFIG",
        );
    }

    #[test]
    fn probe_and_command_errors_never_return_provider_content() {
        const PROVIDER_TEXT: &str = "synthetic-provider password=fixture-password \
            private-key=fixture-key token=fixture-token dsn=db://user:fixture-dsn@offline.invalid";
        for (ok, expected) in [(true, "资源连接成功"), (false, "资源连接测试失败")] {
            let result = probe_response(Ok(DatabaseProbeResult {
                ok,
                message: PROVIDER_TEXT.into(),
                latency_ms: Some(4),
                error_code: None,
            }));
            if ok {
                let response = result.expect("successful probe");
                assert_eq!(response.message, expected);
                assert_eq!(response.latency_ms, Some(4));
            } else {
                let error = result.expect_err("failed probe");
                assert_eq!(error.code, "RESOURCE_REMOTE_FAILURE");
                assert_eq!(error.message, expected);
            }
        }
        for (error, code) in [
            (AppError::Custom(PROVIDER_TEXT.into()), "INTERNAL"),
            (
                AppError::ResourceAuthRequired(PROVIDER_TEXT.into()),
                "RESOURCE_AUTH_REQUIRED",
            ),
            (
                AppError::ResourceInvalidConfig(PROVIDER_TEXT.into()),
                "RESOURCE_INVALID_CONFIG",
            ),
            (
                AppError::ResourceUnsupported(PROVIDER_TEXT.into()),
                "RESOURCE_UNSUPPORTED",
            ),
        ] {
            let payload = serde_json::to_value(resource_error(error)).expect("serialize IPC error");
            assert_eq!(payload["code"], code);
            assert!(payload["message"]
                .as_str()
                .is_some_and(|text| !text.contains("fixture-")));
        }
    }

    #[test]
    fn database_remote_failure_preserves_codes_at_resource_ipc_boundary() {
        use crate::error::RemoteDatabaseFailure::*;
        for failure in [Authentication, Interrupted, Timeout, UnknownCliExit, UnknownTransport] {
            let result = DatabaseProbeResult {
                ok: false,
                message: "fixture-password fixture-private-key fixture-token".into(),
                latency_ms: Some(1),
                error_code: Some(failure.code()),
            };
            let probe = probe_response(Ok(result)).expect_err("failed probe");
            let before_probe = resource_error(failure.into());
            assert_eq!(probe.code, failure.code());
            assert_eq!(before_probe.code, failure.code());
            assert!(!probe.message.contains("fixture"));
            assert!(!before_probe.message.contains("fixture"));
        }
    }

    #[test]
    fn malformed_resource_argument_does_not_echo_the_input() {
        let malformed = json!({"kind":"fixture-token","id":3});
        let error =
            ResourceArg::<ResourceConnectionTestRequest>::parse(malformed.into_deserializer())
                .err()
                .expect("reject malformed request");
        let payload = InvokeError::from(error).0;
        assert_eq!(payload["code"], "RESOURCE_INVALID_CONFIG");
        assert_eq!(payload["message"], "资源连接请求格式无效");
    }
}
