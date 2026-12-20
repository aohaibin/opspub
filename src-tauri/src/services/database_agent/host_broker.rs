//! 受控助手通过 reference 子协议回交一次性引用。多字段合成 Broker 不作为生产入口。

#[cfg(test)]
use std::{collections::HashMap, sync::Mutex};

#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;
#[cfg(test)]
use tokio_util::sync::CancellationToken;

use crate::{
    database_agent_protocol::{Identifier, RequestId},
    services::database_connection_ref::{ReadOperation, ReadTarget},
};

use super::{host_execution::ExecutionError, host_policy::FrozenReadScope};
#[cfg(test)]
use super::{
    host_execution::{CredentialProvider, HostExecution, SyntheticConfig},
    host_handoff::{IssuedRead, SessionIdentity, TransportIdentity},
};
#[cfg(test)]
use crate::database_agent_protocol::{Capability, ConnectionRef, PageLimit};

pub(super) mod reference;

#[cfg(test)]
const MAX_REQUEST_BYTES: usize = 4096;
const MAX_COLUMNS: usize = 32;
const MAX_CELL_BYTES: usize = 1024;
const MAX_ROW_DATA_BYTES: usize = 64 * 1024;
const MAX_RESULT_BYTES: usize = 16 * 1024;

#[cfg(test)]
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BrokerRequest {
    connection_ref: ConnectionRef,
    operation: Capability,
    target: BrokerTarget,
    page_limit: Option<PageLimit>,
}

#[cfg(test)]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrokerTarget {
    connection_id: i64,
    namespace: Option<Identifier>,
    object: Option<Identifier>,
}

#[cfg(test)]
impl BrokerTarget {
    fn from_frozen(frozen: &FrozenReadScope) -> Result<Self, BrokerCode> {
        let binding = frozen.binding();
        let identifier =
            |name: &String| Identifier::try_from(name.clone()).map_err(|_| BrokerCode::Unavailable);
        let (namespace, object) = match &binding.target {
            ReadTarget::Connection => (None, None),
            ReadTarget::Namespace(name) => (Some(identifier(name)?), None),
            ReadTarget::Object { namespace, name } => {
                (Some(identifier(namespace)?), Some(identifier(name)?))
            }
        };
        Ok(Self {
            connection_id: binding.connection.id,
            namespace,
            object,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum BrokerCode {
    InvalidParameters,
    ReferenceUnavailable,
    ReferenceExpired,
    ScopeDenied,
    ConfigurationInvalidated,
    CredentialInvalidated,
    AuthenticationFailed,
    DeadlineExpired,
    SessionRevoked,
    AdapterFailed,
    InvalidResult,
    SensitiveResult,
    ResultLimitExceeded,
    Unavailable,
}

impl From<ExecutionError> for BrokerCode {
    fn from(error: ExecutionError) -> Self {
        match error {
            ExecutionError::ConfigurationInvalidated => Self::ConfigurationInvalidated,
            ExecutionError::CredentialInvalidated => Self::CredentialInvalidated,
            ExecutionError::AuthenticationFailed => Self::AuthenticationFailed,
            ExecutionError::Denied => Self::ScopeDenied,
            ExecutionError::Revoked => Self::SessionRevoked,
            ExecutionError::DeadlineExpired => Self::DeadlineExpired,
            ExecutionError::ReferenceExpired => Self::ReferenceExpired,
            ExecutionError::DriverFailure => Self::AdapterFailed,
            ExecutionError::Unavailable => Self::Unavailable,
        }
    }
}

#[cfg(test)]
#[derive(Debug, Serialize)]
pub(super) struct BrokerFailure {
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<RequestId>,
    code: BrokerCode,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct BrokerReply {
    pub(super) request_id: RequestId,
    result: BrokerResult,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum BrokerResult {
    Connected,
    Namespaces {
        count: usize,
    },
    Objects {
        count: usize,
    },
    Columns {
        count: usize,
    },
    Rows {
        columns: usize,
        rows: Vec<Vec<Option<Redacted>>>,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Redacted {
    Redacted,
}

pub(super) enum AdapterColumn {
    Ordinary,
    Sensitive,
}

pub(super) enum AdapterCell {
    Null,
    Text(String),
    Sensitive,
}

pub(super) enum AdapterData {
    Connected,
    Namespaces(Vec<Identifier>),
    Objects(Vec<Identifier>),
    Columns(Vec<AdapterColumn>),
    Rows {
        columns: Vec<AdapterColumn>,
        rows: Vec<Vec<AdapterCell>>,
    },
    Sensitive,
}

pub(super) struct AdapterOutput {
    pub(super) target: ReadTarget,
    pub(super) data: AdapterData,
}

#[cfg(test)]
pub(super) struct AdapterFailure;

/// 仅宿主适配器借用认证材料。冻结范围提供已经过策略核验的动作、目标和页大小。
#[cfg(test)]
pub(super) trait ConnectionAdapter {
    fn read(
        &self,
        scope: &FrozenReadScope,
        config: &SyntheticConfig,
        secret: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<AdapterOutput, AdapterFailure>;
}

#[cfg(test)]
struct PendingGrant {
    request: BrokerRequest,
    issued: IssuedRead,
}

/// 每个 Broker 固定绑定可信监督器代次与传输。Host-B 的每代签发上限也限制待用记录数。
#[cfg(test)]
pub(super) struct HostBroker<'a, P, A> {
    execution: &'a HostExecution<P>,
    adapter: A,
    session: SessionIdentity,
    transport: TransportIdentity,
    grants: Mutex<HashMap<String, PendingGrant>>,
}

#[cfg(test)]
impl<'a, P: CredentialProvider, A: ConnectionAdapter> HostBroker<'a, P, A> {
    pub(super) fn new(
        execution: &'a HostExecution<P>,
        adapter: A,
        session: SessionIdentity,
        transport: TransportIdentity,
    ) -> Self {
        Self {
            execution,
            adapter,
            session,
            transport,
            grants: Mutex::new(HashMap::new()),
        }
    }

    /// 可信宿主只能用 Host-A 冻结的范围签发。Agent 无法自行提交授权和代次。
    pub(super) fn issue(&self, frozen: FrozenReadScope) -> Result<BrokerRequest, BrokerCode> {
        let target = BrokerTarget::from_frozen(&frozen)?;
        if frozen.page().is_some_and(|page| page.cursor.is_some()) {
            // 续页继续由 Host-F 的宿主游标契约处理。
            return Err(BrokerCode::InvalidParameters);
        }
        let page_limit = frozen.page().map(|page| page.limit);
        let operation = match frozen.binding().operation {
            ReadOperation::TestConnection => Capability::TestConnection,
            ReadOperation::ListNamespaces => Capability::ListNamespaces,
            ReadOperation::ListObjects => Capability::ListObjects,
            ReadOperation::InspectObject => Capability::InspectObject,
            ReadOperation::ReadRows => Capability::ReadRows,
        };
        let mut grants = self.grants.lock().map_err(|_| BrokerCode::Unavailable)?;
        let handoff = self.execution.handoff();
        let reserved = handoff
            .reserve(self.session, self.transport, frozen)
            .map_err(ExecutionError::from)?;
        let issued = handoff.issue(&reserved).map_err(ExecutionError::from)?;
        let request = BrokerRequest {
            connection_ref: issued.reference(),
            operation,
            target,
            page_limit,
        };
        grants.insert(
            String::from(request.connection_ref),
            PendingGrant {
                request: request.clone(),
                issued,
            },
        );
        Ok(request)
    }

    pub(super) fn execute(&self, input: &[u8]) -> Result<BrokerReply, BrokerFailure> {
        let uncorrelated = |code| BrokerFailure {
            request_id: None,
            code,
        };
        if input.len() > MAX_REQUEST_BYTES {
            return Err(uncorrelated(BrokerCode::InvalidParameters));
        }
        let request: BrokerRequest = serde_json::from_slice(input)
            .map_err(|_| uncorrelated(BrokerCode::InvalidParameters))?;
        let grant = self.claim(&request)?;
        let request_id = grant.issued.correlation().request_id;
        let fail = |code| BrokerFailure {
            request_id: Some(request_id),
            code,
        };
        let pending = self
            .execution
            .consume(self.session, self.transport, &grant.issued)
            .map_err(|error| {
                fail(match error {
                    ExecutionError::DeadlineExpired => BrokerCode::ReferenceExpired,
                    ExecutionError::Denied => BrokerCode::ReferenceUnavailable,
                    other => other.into(),
                })
            })?;
        let credentialed = pending
            .read_credential()
            .map_err(|error| fail(error.into()))?;
        credentialed
            .execute_projected(|scope, config, secret, cancellation| {
                let output = self
                    .adapter
                    .read(scope, config, secret, cancellation)
                    .map_err(|_| BrokerCode::AdapterFailed)?;
                project_reply(scope, request_id, output)
            })
            .map_err(|error| fail(error.into()))?
            .map_err(fail)
    }

    fn claim(&self, request: &BrokerRequest) -> Result<PendingGrant, BrokerFailure> {
        let mut grants = self.grants.lock().map_err(|_| BrokerFailure {
            request_id: None,
            code: BrokerCode::Unavailable,
        })?;
        let key = String::from(request.connection_ref);
        let unavailable = || BrokerFailure {
            request_id: None,
            code: BrokerCode::ReferenceUnavailable,
        };
        let grant = grants.get(&key).ok_or_else(unavailable)?;
        if request.target != grant.request.target
            || request.operation != grant.request.operation
            || request.page_limit.map(u16::from) != grant.request.page_limit.map(u16::from)
        {
            return Err(BrokerFailure {
                request_id: Some(grant.issued.correlation().request_id),
                code: BrokerCode::ScopeDenied,
            });
        }
        // 在访问凭据前移除映射。并发调用与返回错误后的重试均无法再次认领。
        grants.remove(&key).ok_or_else(unavailable)
    }
}

pub(super) fn project_reply(
    scope: &FrozenReadScope,
    request_id: RequestId,
    output: AdapterOutput,
) -> Result<BrokerReply, BrokerCode> {
    let reply = BrokerReply {
        request_id,
        result: project(scope, output)?,
    };
    // 投影形状已受行列上限约束，再校验包括关联 ID 在内的 JSON 字节数。
    let encoded = serde_json::to_vec(&reply).map_err(|_| BrokerCode::Unavailable)?;
    if encoded.len() > MAX_RESULT_BYTES {
        return Err(BrokerCode::ResultLimitExceeded);
    }
    Ok(reply)
}

fn project(scope: &FrozenReadScope, output: AdapterOutput) -> Result<BrokerResult, BrokerCode> {
    let binding = scope.binding();
    if output.target != binding.target {
        return Err(BrokerCode::InvalidResult);
    }
    let limit = scope
        .page()
        .map_or(0, |page| usize::from(u16::from(page.limit)));
    let check_count = |count| {
        if count > limit {
            return Err(BrokerCode::ResultLimitExceeded);
        }
        Ok(())
    };
    match (binding.operation, output.data) {
        (_, AdapterData::Sensitive) => Err(BrokerCode::SensitiveResult),
        (ReadOperation::TestConnection, AdapterData::Connected) => Ok(BrokerResult::Connected),
        (ReadOperation::ListNamespaces, AdapterData::Namespaces(names)) => {
            check_count(names.len())?;
            let count = names
                .into_iter()
                .map(String::from)
                .filter(|name| binding.scope.contains_namespace(name))
                .count();
            Ok(BrokerResult::Namespaces { count })
        }
        (ReadOperation::ListObjects, AdapterData::Objects(names)) => {
            check_count(names.len())?;
            let ReadTarget::Namespace(namespace) = &binding.target else {
                return Err(BrokerCode::InvalidResult);
            };
            let count = names
                .into_iter()
                .map(String::from)
                .filter(|name| binding.scope.contains_object(namespace, name))
                .count();
            Ok(BrokerResult::Objects { count })
        }
        (ReadOperation::InspectObject, AdapterData::Columns(columns)) => {
            check_count(columns.len())?;
            check_columns(&columns)?;
            Ok(BrokerResult::Columns {
                count: columns.len(),
            })
        }
        (ReadOperation::ReadRows, AdapterData::Rows { columns, rows }) => {
            check_count(rows.len())?;
            check_columns(&columns)?;
            project_rows(columns.len(), rows)
        }
        _ => Err(BrokerCode::InvalidResult),
    }
}

fn check_columns(columns: &[AdapterColumn]) -> Result<(), BrokerCode> {
    if columns.len() > MAX_COLUMNS {
        return Err(BrokerCode::ResultLimitExceeded);
    }
    if columns
        .iter()
        .any(|column| matches!(column, AdapterColumn::Sensitive))
    {
        return Err(BrokerCode::SensitiveResult);
    }
    Ok(())
}

fn project_rows(columns: usize, rows: Vec<Vec<AdapterCell>>) -> Result<BrokerResult, BrokerCode> {
    let mut raw_bytes = 0;
    let mut projected = Vec::with_capacity(rows.len());
    for row in rows {
        if row.len() != columns {
            return Err(BrokerCode::InvalidResult);
        }
        let mut cells = Vec::with_capacity(columns);
        for cell in row {
            cells.push(match cell {
                AdapterCell::Sensitive => return Err(BrokerCode::SensitiveResult),
                AdapterCell::Null => None,
                AdapterCell::Text(value) => {
                    raw_bytes += value.len().min(MAX_CELL_BYTES + 1);
                    if value.len() > MAX_CELL_BYTES || raw_bytes > MAX_ROW_DATA_BYTES {
                        return Err(BrokerCode::ResultLimitExceeded);
                    }
                    Some(Redacted::Redacted)
                }
            });
        }
        projected.push(cells);
    }
    Ok(BrokerResult::Rows {
        columns,
        rows: projected,
    })
}

#[cfg(test)]
mod tests;
