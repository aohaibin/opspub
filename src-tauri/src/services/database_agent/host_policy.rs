//! 数据库 Agent 宿主的纯策略判定。时钟、认证和只读能力均由宿主提供。

use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};

use crate::{
    database_agent_protocol::{Capability, Cursor, Identifier, PageParams, TimeoutMs},
    services::database_connection_ref::{AuthorizationScope, ReadOperation, ReadTarget},
};

pub(crate) struct AuthenticatedSubject<'a> {
    pub(crate) id: &'a str,
    pub(crate) permissions: &'a [ReadOperation],
    pub(crate) valid_until: Instant,
}

/// 两种代次共同定位宿主持有的不可变连接快照。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConnectionVersion {
    pub(crate) id: i64,
    pub(crate) config_generation: NonZeroU64,
    pub(crate) credential_generation: NonZeroU64,
}

pub(crate) struct ResourcePolicy<'a> {
    pub(crate) subject_id: &'a str,
    pub(crate) connection: ConnectionVersion,
    pub(crate) scope: &'a AuthorizationScope,
    pub(crate) valid_until: Instant,
}

pub(crate) struct ConnectionSnapshot<'a> {
    pub(crate) version: ConnectionVersion,
    pub(crate) saved_capabilities: &'a [Capability],
    /// 宿主资源上限。零表示禁用分页动作。
    pub(crate) max_page_size: u16,
}

pub(crate) struct AdapterReadCapabilities<'a> {
    pub(crate) connection: ConnectionVersion,
    /// 宿主已确认具有只读执行能力的动作。
    pub(crate) verified: &'a [Capability],
}

pub(crate) struct ReadRequest {
    pub(crate) connection_id: i64,
    pub(crate) operation: ReadOperation,
    pub(crate) target: ReadTarget,
    pub(crate) page: Option<PageParams>,
    pub(crate) budget: TimeoutMs,
    pub(crate) started_at: Instant,
}

/// 游标来源须先核验原游标、会话和撤销状态，再通过该内部类型交给 A。
pub(crate) struct VerifiedCursorContext<'a> {
    cursor: Cursor,
    origin: &'a FrozenReadScope,
    valid_until: Instant,
}

impl<'a> VerifiedCursorContext<'a> {
    pub(crate) fn from_verified(
        cursor: Cursor,
        origin: &'a FrozenReadScope,
        valid_until: Instant,
    ) -> Self {
        Self {
            cursor,
            origin,
            valid_until,
        }
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct ReadBinding {
    pub(crate) subject_id: String,
    pub(crate) connection: ConnectionVersion,
    pub(crate) operation: ReadOperation,
    pub(crate) target: ReadTarget,
    pub(crate) scope: AuthorizationScope,
    pub(crate) authorization_expires_at: Instant,
}

pub(crate) struct FrozenReadScope {
    binding: ReadBinding,
    page: Option<PageParams>,
    deadline: Instant,
}

impl FrozenReadScope {
    pub(crate) fn binding(&self) -> &ReadBinding {
        &self.binding
    }

    pub(crate) fn page(&self) -> Option<&PageParams> {
        self.page.as_ref()
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadDenial {
    SubjectMismatch,
    ConnectionMismatch,
    SnapshotMismatch,
    AuthorizationExpired,
    ScopeDenied,
    CapabilityUnavailable,
    InvalidTarget,
    InvalidPagination,
    CursorBindingInvalid,
    BudgetExpired,
}

pub(crate) fn evaluate(
    subject: &AuthenticatedSubject<'_>,
    policy: &ResourcePolicy<'_>,
    snapshot: &ConnectionSnapshot<'_>,
    adapter: &AdapterReadCapabilities<'_>,
    request: ReadRequest,
    cursor: Option<&VerifiedCursorContext<'_>>,
    now: Instant,
) -> Result<FrozenReadScope, ReadDenial> {
    let binding = authorize(
        subject,
        policy,
        snapshot,
        adapter,
        request.connection_id,
        request.operation,
        request.target,
        now,
    )?;
    let budget = Duration::from_millis(u64::from(u32::from(request.budget)));
    let deadline = request
        .started_at
        .checked_add(budget)
        .filter(|deadline| request.started_at <= now && now < *deadline)
        .ok_or(ReadDenial::BudgetExpired)?
        .min(binding.authorization_expires_at);
    let deadline = validate_page(&binding, &request.page, cursor, snapshot.max_page_size, now)?
        .map_or(deadline, |cursor_expiry| deadline.min(cursor_expiry));
    Ok(FrozenReadScope {
        binding,
        page: request.page,
        deadline,
    })
}

/// 复用首次授权的判定，不接受 helper 提供的权限、能力或目标。
/// 续页游标已经在预留时消费，其有效期包含在原截止时间内，回交不能重置预算。
pub(super) fn revalidate(
    frozen: &FrozenReadScope,
    subject: &AuthenticatedSubject<'_>,
    policy: &ResourcePolicy<'_>,
    snapshot: &ConnectionSnapshot<'_>,
    adapter: &AdapterReadCapabilities<'_>,
    now: Instant,
) -> Result<(), ReadDenial> {
    if now >= frozen.deadline {
        return Err(ReadDenial::BudgetExpired);
    }
    let original = frozen.binding();
    let live = authorize(
        subject,
        policy,
        snapshot,
        adapter,
        original.connection.id,
        original.operation,
        original.target.clone(),
        now,
    )?;
    if live != *original {
        return Err(ReadDenial::ScopeDenied);
    }
    if frozen
        .page()
        .is_some_and(|page| u16::from(page.limit) > snapshot.max_page_size)
    {
        return Err(ReadDenial::InvalidPagination);
    }
    Ok(())
}

fn authorize(
    subject: &AuthenticatedSubject<'_>,
    policy: &ResourcePolicy<'_>,
    snapshot: &ConnectionSnapshot<'_>,
    adapter: &AdapterReadCapabilities<'_>,
    connection_id: i64,
    operation: ReadOperation,
    target: ReadTarget,
    now: Instant,
) -> Result<ReadBinding, ReadDenial> {
    if subject.id.trim().is_empty() || subject.id != policy.subject_id {
        return Err(ReadDenial::SubjectMismatch);
    }
    if connection_id <= 0
        || connection_id != snapshot.version.id
        || connection_id != policy.connection.id
        || connection_id != adapter.connection.id
    {
        return Err(ReadDenial::ConnectionMismatch);
    }
    if policy.connection != snapshot.version || adapter.connection != snapshot.version {
        return Err(ReadDenial::SnapshotMismatch);
    }

    let authorization_expires_at = subject.valid_until.min(policy.valid_until);
    if now >= authorization_expires_at {
        return Err(ReadDenial::AuthorizationExpired);
    }
    validate_target(operation, &target)?;
    if !subject.permissions.contains(&operation) {
        return Err(ReadDenial::ScopeDenied);
    }
    let scope = policy
        .scope
        .restrict_to(operation, &target)
        .map_err(|_| ReadDenial::ScopeDenied)?;
    let capability = match operation {
        ReadOperation::TestConnection => Capability::TestConnection,
        ReadOperation::ListNamespaces => Capability::ListNamespaces,
        ReadOperation::ListObjects => Capability::ListObjects,
        ReadOperation::InspectObject => Capability::InspectObject,
        ReadOperation::ReadRows => Capability::ReadRows,
    };
    if !snapshot.saved_capabilities.contains(&capability) || !adapter.verified.contains(&capability)
    {
        return Err(ReadDenial::CapabilityUnavailable);
    }

    Ok(ReadBinding {
        subject_id: subject.id.to_owned(),
        connection: snapshot.version,
        operation,
        target,
        scope,
        authorization_expires_at,
    })
}

fn validate_target(operation: ReadOperation, target: &ReadTarget) -> Result<(), ReadDenial> {
    target
        .validate_for(operation)
        .map_err(|_| ReadDenial::InvalidTarget)?;
    // 36A 的枚举也能直接构造，因此在冻结前复用线协议标识符的边界检查。
    let check = |value: &String| {
        Identifier::try_from(value.clone())
            .map(|_| ())
            .map_err(|_| ReadDenial::InvalidTarget)
    };
    match target {
        ReadTarget::Connection => Ok(()),
        ReadTarget::Namespace(namespace) => check(namespace),
        ReadTarget::Object { namespace, name } => {
            check(namespace)?;
            check(name)
        }
    }
}

fn validate_page(
    binding: &ReadBinding,
    page: &Option<PageParams>,
    cursor: Option<&VerifiedCursorContext<'_>>,
    max_page_size: u16,
    now: Instant,
) -> Result<Option<Instant>, ReadDenial> {
    let page = match (binding.operation, page) {
        (ReadOperation::TestConnection, None) if cursor.is_none() => return Ok(None),
        (ReadOperation::TestConnection, None) => return Err(ReadDenial::CursorBindingInvalid),
        (ReadOperation::TestConnection, Some(_)) | (_, None) => {
            return Err(ReadDenial::InvalidPagination);
        }
        (_, Some(page)) => page,
    };
    let limit = u16::from(page.limit);
    if limit > max_page_size {
        return Err(ReadDenial::InvalidPagination);
    }
    match (page.cursor, cursor) {
        (None, None) => Ok(None),
        (Some(requested), Some(verified))
            if String::from(requested) == String::from(verified.cursor)
                && now < verified.valid_until
                && verified.origin.binding() == binding =>
        {
            Ok(Some(verified.valid_until))
        }
        _ => Err(ReadDenial::CursorBindingInvalid),
    }
}

#[cfg(test)]
mod tests;
