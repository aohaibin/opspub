//! 连接中心只接受保存的连接 ID。令牌解析和 HTTP 请求由已验收的适配器完成。
use std::sync::Arc;
#[cfg(feature = "consul-product")]
use std::time::Instant;

use serde::Deserialize;

#[cfg(any(test, feature = "consul-product"))]
use super::lookup_connection;
use super::{
    normalize_engine, AppError, Database, DatabaseConnection, DatabaseConnectionInput,
    DatabaseProbeResult, ResourceAdapter,
};
use crate::services::resource_connection::CONSUL_TLS;

#[cfg(feature = "consul-product")]
use super::{
    consul_metadata::{query_saved, ConsulResource, ConsulResponse, ConsulService},
    effective_capabilities, require_capability, DatabaseCredentialRef,
};
#[cfg(feature = "consul-product")]
use crate::services::audit::AuditService;

#[cfg(feature = "consul-product")]
const DEFAULT_MS: u64 = 10_000;

fn invalid() -> AppError {
    AppError::ResourceInvalidConfig("请检查 Consul 连接或分页参数".into())
}

pub(super) fn configure(
    input: &DatabaseConnectionInput,
    record: &mut DatabaseConnection,
) -> Result<(), AppError> {
    // 拒绝外部引用及明文输入，避免用调用方指定的目标套用其他资源的凭据。
    if input.password.is_some()
        || input.connection_id.is_some()
        || input.minio_tls_enabled.is_some()
        || input.extra.keys().any(|field| field != "tlsConfig")
        || input.host != record.host
    {
        return Err(invalid());
    }
    record.tls_config = match input.extra.get("tlsConfig") {
        None => CONSUL_TLS.into(),
        Some(value) => value.as_str().ok_or_else(invalid)?.into(),
    };
    Ok(())
}

pub(super) fn ensure_same_target(
    saved: &DatabaseConnection,
    record: &DatabaseConnection,
) -> Result<(), AppError> {
    ResourceAdapter::for_engine("consul")?;
    // 复用引用时只允许改本地展示信息，换目标须新建连接并单独绑定。
    if normalize_engine(&saved.engine) != "consul"
        || record.engine != "consul"
        || saved.host != record.host
        || saved.port != record.port
        || saved.server_id != record.server_id
    {
        return Err(invalid());
    }
    ResourceAdapter::for_connection(saved)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
#[cfg_attr(not(feature = "consul-product"), allow(dead_code))]
pub(crate) enum ReadRequest {
    Health {
        id: i64,
        timeout_ms: Option<u64>,
    },
    Services {
        id: i64,
        limit: Option<u16>,
        cursor: Option<u16>,
        timeout_ms: Option<u64>,
    },
}

#[cfg(feature = "consul-product")]
#[derive(Debug, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum ReadResult {
    Health {
        passing: usize,
        warning: usize,
        critical: usize,
    },
    Services {
        items: Vec<ConsulService>,
        next_cursor: Option<usize>,
    },
}

#[cfg(not(feature = "consul-product"))]
pub(crate) type ReadResult = ();

#[cfg(feature = "consul-product")]
async fn load_saved(db: &Arc<Database>, id: i64) -> Result<DatabaseConnection, AppError> {
    let db = Arc::clone(db);
    tokio::task::spawn_blocking(move || lookup_connection(&db, id))
        .await
        .map_err(|_| AppError::Custom("读取连接任务异常结束".into()))?
}

#[cfg(feature = "consul-product")]
pub(super) async fn probe(
    db: &Arc<Database>,
    saved: DatabaseConnection,
) -> Result<DatabaseProbeResult, AppError> {
    let start = Instant::now();
    observe(db, &saved, Operation::Probe, DEFAULT_MS).await?;
    Ok(super::probe_result(
        Ok("Consul HTTPS 连接成功".into()),
        start.elapsed(),
    ))
}

#[cfg(not(feature = "consul-product"))]
pub(super) async fn probe(
    _: &Arc<Database>,
    _: DatabaseConnection,
) -> Result<DatabaseProbeResult, AppError> {
    Err(AppError::ResourceUnsupported("Consul 未启用".into()))
}

#[cfg(not(feature = "consul-product"))]
pub(crate) async fn read(_: &Arc<Database>, _: ReadRequest) -> Result<ReadResult, AppError> {
    Err(AppError::ResourceUnsupported("Consul 未启用".into()))
}

#[cfg(feature = "consul-product")]
pub(crate) async fn read(db: &Arc<Database>, request: ReadRequest) -> Result<ReadResult, AppError> {
    let (id, operation, timeout_ms) = match request {
        ReadRequest::Health { id, timeout_ms } => (id, Operation::Health, timeout_ms),
        ReadRequest::Services {
            id,
            limit,
            cursor,
            timeout_ms,
        } => {
            let limit = limit.unwrap_or(200);
            let offset = cursor.unwrap_or(0);
            if !(1..=200).contains(&limit) || offset >= 500 {
                return Err(invalid());
            }
            (
                id,
                Operation::Services {
                    offset: offset.into(),
                    limit: limit.into(),
                },
                timeout_ms,
            )
        }
    };
    let budget = timeout_ms.unwrap_or(DEFAULT_MS);
    if id <= 0 || !(100..=30_000).contains(&budget) {
        return Err(invalid());
    }
    let saved = load_saved(db, id).await?;
    observe(db, &saved, operation, budget).await
}

#[cfg(feature = "consul-product")]
#[derive(Clone, Copy)]
enum Operation {
    Probe,
    Health,
    Services { offset: usize, limit: usize },
}

#[cfg(feature = "consul-product")]
async fn observe(
    db: &Arc<Database>,
    saved: &DatabaseConnection,
    operation: Operation,
    budget: u64,
) -> Result<ReadResult, AppError> {
    let action = match operation {
        Operation::Probe => "consul.test",
        Operation::Health => "consul.health",
        Operation::Services { .. } => "consul.services",
    };
    let result = execute(db, saved, operation, budget).await;
    // 审计仅记录后端生成的标识、动作和计数。落库失败不能返回未审计的目录。
    let summary = match &result {
        Ok(_) if matches!(operation, Operation::Probe) => "ok".to_owned(),
        Ok(ReadResult::Health {
            passing,
            warning,
            critical,
        }) => format!("ok checks={}", passing + warning + critical),
        Ok(ReadResult::Services { items, .. }) => format!("ok services={}", items.len()),
        Err(AppError::RemoteDatabase(failure)) => failure.code().into(),
        Err(AppError::ResourceAuthRequired(_)) => "RESOURCE_AUTH_REQUIRED".into(),
        Err(AppError::ResourceInvalidConfig(_)) => "RESOURCE_INVALID_CONFIG".into(),
        Err(AppError::ResourceUnsupported(_)) => "RESOURCE_UNSUPPORTED".into(),
        Err(_) => "failed".into(),
    };
    let target = format!("consul#{}", saved.id);
    let db = Arc::clone(db);
    tokio::task::spawn_blocking(move || {
        AuditService::add_log(&db, &target, action, "user", &summary)
    })
    .await
    .map_err(|_| AppError::Custom("Consul 审计任务异常结束".into()))?
    .map_err(|_| AppError::Custom("Consul 审计写入失败".into()))?;
    result
}

#[cfg(feature = "consul-product")]
async fn execute(
    db: &Arc<Database>,
    saved: &DatabaseConnection,
    operation: Operation,
    budget: u64,
) -> Result<ReadResult, AppError> {
    if normalize_engine(&saved.engine) != "consul" {
        return Err(AppError::ResourceUnsupported("请选择 Consul 连接".into()));
    }
    let caps = effective_capabilities(saved)?;
    let resource = match operation {
        Operation::Probe => {
            require_capability(caps.test_connection, "测试连接")?;
            ConsulResource::Health
        }
        Operation::Health => {
            require_capability(caps.execute_read && caps.test_connection, "查看健康摘要")?;
            ConsulResource::Health
        }
        Operation::Services { .. } => {
            require_capability(caps.execute_read && caps.list_objects, "查看服务目录")?;
            ConsulResource::Services
        }
    };
    DatabaseCredentialRef::from_connection(saved)?;
    // 用原始快照复核身份，不能把裁剪后的能力覆盖回已保存快照。
    match query_saved(Arc::clone(db), saved, resource, budget).await? {
        ConsulResponse::Health {
            passing,
            warning,
            critical,
        } => Ok(ReadResult::Health {
            passing,
            warning,
            critical,
        }),
        ConsulResponse::Services(items) => {
            let Operation::Services { offset, limit } = operation else {
                return Err(invalid());
            };
            let next = offset + limit;
            let next_cursor = (next < items.len()).then_some(next);
            Ok(ReadResult::Services {
                items: items.into_iter().skip(offset).take(limit).collect(),
                next_cursor,
            })
        }
    }
}

#[cfg(test)]
#[path = "consul_tests.rs"]
pub(super) mod tests;
