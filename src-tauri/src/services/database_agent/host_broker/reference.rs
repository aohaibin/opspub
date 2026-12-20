//! 助手仅能在原通道中回交不透明引用。会话、请求和数据范围始终留在可信宿主。

use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use super::super::{
    host_audit::FailureCategory,
    host_execution::{CredentialProvider, CredentialedRead, ExecutionError, HostExecution},
    host_handoff::{ReservedRead, SessionIdentity, TransportIdentity},
    host_policy::{
        revalidate, AdapterReadCapabilities, AuthenticatedSubject, ConnectionSnapshot, ReadDenial,
        ResourcePolicy,
    },
};
use crate::database_agent_protocol::MAX_CONNECTION_REF_TTL_MS;

mod frame;
pub(crate) use frame::ReferenceFrame;

impl From<frame::InvalidFrame> for FailureCategory {
    fn from(_: frame::InvalidFrame) -> Self {
        Self::ProtocolFailure
    }
}

/// 由受限进程监督器持有，而非由助手声明。传输必须遵守 deadline 和 stop。
pub(crate) trait ReferenceChannel {
    fn binding(&self) -> (SessionIdentity, TransportIdentity);

    fn exchange(
        &mut self,
        offer: &[u8],
        deadline: Instant,
        stop: &CancellationToken,
    ) -> Result<[u8; ReferenceFrame::SIZE], FailureCategory>;
}

pub(crate) struct CurrentAccess<'a> {
    pub(crate) subject: &'a AuthenticatedSubject<'a>,
    pub(crate) policy: ResourcePolicy<'a>,
    pub(crate) snapshot: ConnectionSnapshot<'a>,
    pub(crate) adapter: AdapterReadCapabilities<'a>,
    pub(crate) now: Instant,
}

/// 必须在审计首写成功后调用。单个回交只对应一个预留，不根据助手输入查找其他请求。
/// 传输期间不持有执行或引用管理锁；失败时废弃本次签发，重试需新的审计请求。
pub(crate) fn with_reference<'a, P: CredentialProvider, T>(
    execution: &HostExecution<P>,
    reserved: &ReservedRead,
    channel: &mut impl ReferenceChannel,
    stop: &CancellationToken,
    current: impl Fn() -> Result<CurrentAccess<'a>, FailureCategory>,
    admitted: impl FnOnce() -> Result<(), FailureCategory>,
    run: impl FnOnce(
        CredentialedRead<'_, P>,
        &dyn Fn() -> Result<(), FailureCategory>,
    ) -> Result<T, FailureCategory>,
) -> Result<T, FailureCategory> {
    let frozen = reserved.frozen();
    let check = || {
        if stop.is_cancelled() {
            return Err(FailureCategory::Cancelled);
        }
        let access = current()?;
        let version = frozen.binding().connection;
        if version
            != execution
                .version(version.id)
                .map_err(|err| err.audit_category())?
        {
            return Err(FailureCategory::ConfigurationInvalidated);
        }
        revalidate(
            &frozen,
            access.subject,
            &access.policy,
            &access.snapshot,
            &access.adapter,
            access.now,
        )
        .map_err(|err| match err {
            ReadDenial::BudgetExpired => FailureCategory::OperationTimeout,
            _ => FailureCategory::Denied,
        })?;
        if stop.is_cancelled() {
            return Err(FailureCategory::Cancelled);
        }
        Ok(access.now)
    };
    let (session, transport) = channel.binding();
    if !reserved.bound_to(session, transport) {
        return Err(FailureCategory::Revoked);
    }
    let deadline = frozen
        .deadline()
        .min(check()? + Duration::from_millis(u64::from(MAX_CONNECTION_REF_TTL_MS)));
    let handoff = execution.handoff();
    let issued = handoff
        .issue(reserved)
        .map_err(|err| ExecutionError::from(err).audit_category())?;
    let result = (|| {
        let offer = ReferenceFrame {
            connection_ref: issued.reference(),
        }
        .encode()?;
        let response = channel.exchange(&offer, deadline, stop)?;
        if channel.binding() != (session, transport) {
            return Err(FailureCategory::Revoked);
        }
        if ReferenceFrame::decode(&response)?.connection_ref != issued.reference() {
            return Err(FailureCategory::Denied);
        }
        if check()? >= deadline {
            return Err(FailureCategory::OperationTimeout);
        }
        let pending = execution
            .consume(session, transport, &issued)
            .map_err(|err| err.audit_category())?;
        admitted()?;
        if check()? >= deadline {
            return Err(FailureCategory::OperationTimeout);
        }
        let credentialed = pending
            .read_credential_unless_cancelled(stop)
            .map_err(|err| {
                if stop.is_cancelled() {
                    FailureCategory::Cancelled
                } else {
                    err.audit_category()
                }
            })?;
        let verify = || check().map(|_| ());
        verify()?;
        let result = run(credentialed, &verify)?;
        verify()?;
        Ok(result)
    })();
    if result.is_err() {
        handoff
            .discard(&issued)
            .map_err(|_| FailureCategory::ProtocolFailure)?;
    }
    result
}
