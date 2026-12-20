//! 数据库 Agent 的宿主请求绑定及一次性交接。会话和传输身份由可信监督器持有。

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

use thiserror::Error;
use uuid::Uuid;

use crate::{
    database_agent_protocol::{
        Call, Capability, ConnectionParams, ConnectionRef, Identifier, ListObjectsParams,
        ListParams, ObjectPageParams, ObjectTarget, PageParams, Request, RequestId, TimeoutMs,
        MAX_CONNECTION_REF_TTL_MS, MAX_TIMEOUT_MS,
    },
    services::database_connection_ref::{
        Clock, ConnectionRefError, ConnectionRefManager, IssueRequest, ReadOperation, ReadTarget,
        TrustedAuthorization,
    },
};

use super::{host_policy::FrozenReadScope, transport::allocate_request_id};

const MAX_REQUESTS_PER_SESSION: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionIdentity {
    pub(crate) generation: u64,
    id: Uuid,
}

/// 监督器在创建代次时将该标识交给对应的传输实例，线协议不携带该标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TransportIdentity(Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RequestCorrelation {
    pub(crate) request_id: RequestId,
    pub(crate) session: SessionIdentity,
}

pub(crate) struct ReservedRead {
    correlation: RequestCorrelation,
    transport: TransportIdentity,
    frozen: Arc<FrozenReadScope>,
}

impl ReservedRead {
    pub(super) fn bound_to(&self, session: SessionIdentity, transport: TransportIdentity) -> bool {
        self.correlation.session == session && self.transport == transport
    }

    pub(crate) fn correlation(&self) -> RequestCorrelation {
        self.correlation
    }

    pub(super) fn frozen(&self) -> Arc<FrozenReadScope> {
        Arc::clone(&self.frozen)
    }
}

pub(crate) struct IssuedRead {
    correlation: RequestCorrelation,
    transport: TransportIdentity,
    frozen: Arc<FrozenReadScope>,
    reference: ConnectionRef,
}

impl IssuedRead {
    pub(super) fn reference(&self) -> ConnectionRef {
        self.reference
    }

    pub(super) fn correlation(&self) -> RequestCorrelation {
        self.correlation
    }
}

/// 持有者在执行收尾完成前保留本登记。只有交接成功才会得到可发送的帧。
#[must_use]
pub(crate) struct AdmittedRead<'a> {
    owner: &'a HostHandoff,
    issued: &'a IssuedRead,
    request_taken: bool,
}

impl AdmittedRead<'_> {
    pub(crate) fn correlation(&self) -> RequestCorrelation {
        self.issued.correlation
    }

    pub(crate) fn frozen(&self) -> &FrozenReadScope {
        &self.issued.frozen
    }

    pub(crate) fn take_request(
        &mut self,
        transport: TransportIdentity,
    ) -> Result<Request, HandoffError> {
        self.take_request_with(transport, || ())
    }

    pub(super) fn while_ready<T>(&self, read: impl FnOnce() -> T) -> Result<T, HandoffError> {
        let mut state = self.owner.lock()?;
        let session = state.session(self.correlation().session, self.issued.transport)?;
        session.check_capability(self.frozen().binding().operation)?;
        self.owner.remaining_ms(self.frozen())?;
        Ok(read())
    }

    /// 执行登记与取帧在同一会话锁内生效。登记只更新宿主内存，不执行驱动。
    pub(super) fn take_request_with(
        &mut self,
        transport: TransportIdentity,
        register: impl FnOnce(),
    ) -> Result<Request, HandoffError> {
        // 交接后可能还要等传输槽，取帧时重新校验接单状态和剩余预算。
        let mut state = self.owner.lock()?;
        let session = state.session(self.correlation().session, transport)?;
        session.check_capability(self.frozen().binding().operation)?;
        if self.request_taken {
            return Err(HandoffError::RequestTaken);
        }
        let remaining = self.owner.remaining_ms(self.frozen())?;
        let request = request_for(self.issued, remaining)?;
        register();
        self.request_taken = true;
        Ok(request)
    }
}

impl Drop for AdmittedRead<'_> {
    fn drop(&mut self) {
        let correlation = self.correlation();
        if let Ok(mut state) = self.owner.state.lock() {
            if let Some(session) = &mut state.session {
                if session.identity == correlation.session {
                    session
                        .in_flight
                        .remove(&String::from(correlation.request_id));
                }
            }
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum HandoffError {
    #[error("会话尚未退役")]
    SessionActive,
    #[error("会话代次不匹配")]
    SessionMismatch,
    #[error("传输身份不匹配")]
    TransportMismatch,
    #[error("会话尚未就绪")]
    NotReady,
    #[error("会话已就绪")]
    AlreadyReady,
    #[error("会话已关闭接单")]
    Closed,
    #[error("会话仍在接单或持有在途任务")]
    NotDrained,
    #[error("会话未协商该能力")]
    CapabilityUnavailable,
    #[error("宿主请求预算已耗尽")]
    DeadlineExpired,
    #[error("本代次已达到请求 ID 上限")]
    RequestLimit,
    #[error("协议请求已交给传输")]
    RequestTaken,
    #[error("宿主交接状态不可用")]
    Internal,
    #[error(transparent)]
    Reference(#[from] ConnectionRefError),
}

struct ReferenceClock {
    origin: Instant,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
}

impl ReferenceClock {
    fn ticks_at(&self, instant: Instant) -> u64 {
        instant
            .saturating_duration_since(self.origin)
            .as_millis()
            .min(u128::from(u64::MAX)) as u64
    }
}

impl Clock for ReferenceClock {
    fn now_ms(&self) -> u64 {
        self.ticks_at((self.now)())
    }
}

enum SessionStatus {
    Starting,
    Ready(Vec<Capability>),
    Closed,
}

struct Session {
    identity: SessionIdentity,
    transport: TransportIdentity,
    status: SessionStatus,
    refs: ConnectionRefManager,
    issued_count: usize,
    in_flight: HashSet<String>,
}

impl Session {
    fn check_capability(&self, operation: ReadOperation) -> Result<(), HandoffError> {
        let capability = match operation {
            ReadOperation::TestConnection => Capability::TestConnection,
            ReadOperation::ListNamespaces => Capability::ListNamespaces,
            ReadOperation::ListObjects => Capability::ListObjects,
            ReadOperation::InspectObject => Capability::InspectObject,
            ReadOperation::ReadRows => Capability::ReadRows,
        };
        match &self.status {
            SessionStatus::Starting => Err(HandoffError::NotReady),
            SessionStatus::Closed => Err(HandoffError::Closed),
            SessionStatus::Ready(capabilities) if capabilities.contains(&capability) => Ok(()),
            SessionStatus::Ready(_) => Err(HandoffError::CapabilityUnavailable),
        }
    }
}

#[derive(Default)]
struct SupervisorState {
    generation: u64,
    session: Option<Session>,
}

impl SupervisorState {
    fn session(
        &mut self,
        identity: SessionIdentity,
        transport: TransportIdentity,
    ) -> Result<&mut Session, HandoffError> {
        let session = self
            .session
            .as_mut()
            .filter(|session| session.identity == identity)
            .ok_or(HandoffError::SessionMismatch)?;
        if session.transport != transport {
            return Err(HandoffError::TransportMismatch);
        }
        Ok(session)
    }
}

/// 一个监督器管理一条会话。签发、消费与登记、关闭共用同一同步边界。
pub(crate) struct HostHandoff {
    state: Mutex<SupervisorState>,
    clock: Arc<ReferenceClock>,
}

impl HostHandoff {
    pub(crate) fn new(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self {
            state: Mutex::new(SupervisorState::default()),
            clock: Arc::new(ReferenceClock {
                origin: now(),
                now: Box::new(now),
            }),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, SupervisorState>, HandoffError> {
        self.state.lock().map_err(|_| HandoffError::Internal)
    }

    pub(crate) fn begin(&self) -> Result<(SessionIdentity, TransportIdentity), HandoffError> {
        let mut state = self.lock()?;
        if state.session.is_some() {
            return Err(HandoffError::SessionActive);
        }
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or(HandoffError::Internal)?;
        let identity = SessionIdentity {
            generation: state.generation,
            id: Uuid::new_v4(),
        };
        let transport = TransportIdentity(Uuid::new_v4());
        state.session = Some(Session {
            identity,
            transport,
            status: SessionStatus::Starting,
            refs: ConnectionRefManager::with_clock(self.clock.clone()),
            issued_count: 0,
            in_flight: HashSet::new(),
        });
        Ok((identity, transport))
    }

    pub(crate) fn ready(
        &self,
        identity: SessionIdentity,
        transport: TransportIdentity,
        capabilities: &[Capability],
    ) -> Result<(), HandoffError> {
        let mut state = self.lock()?;
        let session = state.session(identity, transport)?;
        match session.status {
            SessionStatus::Starting => {}
            SessionStatus::Ready(_) => return Err(HandoffError::AlreadyReady),
            SessionStatus::Closed => return Err(HandoffError::Closed),
        }
        let mut negotiated = Vec::new();
        for capability in capabilities {
            if !negotiated.contains(capability) {
                negotiated.push(*capability);
            }
        }
        session.status = SessionStatus::Ready(negotiated);
        Ok(())
    }

    pub(crate) fn reserve(
        &self,
        identity: SessionIdentity,
        transport: TransportIdentity,
        frozen: FrozenReadScope,
    ) -> Result<ReservedRead, HandoffError> {
        let mut state = self.lock()?;
        let session = state.session(identity, transport)?;
        session.check_capability(frozen.binding().operation)?;
        self.remaining_ms(&frozen)?;
        let request_id = allocate_request_id().map_err(|_| HandoffError::Internal)?;
        Ok(ReservedRead {
            correlation: RequestCorrelation {
                request_id,
                session: identity,
            },
            transport,
            frozen: Arc::new(frozen),
        })
    }

    pub(crate) fn issue(&self, reserved: &ReservedRead) -> Result<IssuedRead, HandoffError> {
        let mut state = self.lock()?;
        let correlation = reserved.correlation();
        let session = state.session(correlation.session, reserved.transport)?;
        let binding = reserved.frozen.binding();
        session.check_capability(binding.operation)?;
        let remaining = self.remaining_ms(&reserved.frozen)?;
        if session.issued_count >= MAX_REQUESTS_PER_SESSION {
            return Err(HandoffError::RequestLimit);
        }
        session.refs.reap_expired()?;
        let authorization = TrustedAuthorization::new(
            session.identity.id.to_string(),
            binding.connection.id,
            binding.scope.clone(),
            self.clock.ticks_at(reserved.frozen.deadline()),
        )?;
        let reference = session.refs.issue(
            &authorization,
            IssueRequest {
                request_id: String::from(correlation.request_id),
                operation: binding.operation,
                target: binding.target.clone(),
                ttl_ms: remaining.min(MAX_CONNECTION_REF_TTL_MS),
            },
        )?;
        session.issued_count += 1;
        Ok(IssuedRead {
            correlation,
            transport: reserved.transport,
            frozen: reserved.frozen.clone(),
            reference,
        })
    }

    pub(crate) fn handoff<'a>(
        &'a self,
        identity: SessionIdentity,
        transport: TransportIdentity,
        issued: &'a IssuedRead,
    ) -> Result<AdmittedRead<'a>, HandoffError> {
        self.handoff_checked(identity, transport, issued, |_| Ok(()))
    }

    /// 可信宿主可在消费前复核冻结范围。拒绝时撤销这条待用引用。
    pub(super) fn handoff_checked<'a, E: From<HandoffError>>(
        &'a self,
        identity: SessionIdentity,
        transport: TransportIdentity,
        issued: &'a IssuedRead,
        check: impl FnOnce(&FrozenReadScope) -> Result<(), E>,
    ) -> Result<AdmittedRead<'a>, E> {
        let mut state = self.lock()?;
        if identity != issued.correlation.session {
            return Err(HandoffError::SessionMismatch.into());
        }
        if transport != issued.transport {
            return Err(HandoffError::TransportMismatch.into());
        }
        let session = state.session(identity, transport)?;
        let binding = issued.frozen.binding();
        session.check_capability(binding.operation)?;
        self.remaining_ms(&issued.frozen)?;
        if let Err(error) = check(&issued.frozen) {
            match session.refs.cancel(issued.reference) {
                Ok(()) | Err(ConnectionRefError::Cancelled) => return Err(error),
                Err(cancel_error) => return Err(HandoffError::from(cancel_error).into()),
            }
        }
        let id = String::from(issued.correlation.request_id);
        // 消费和登记同时对关闭操作生效。锁内不调用传输或执行回调。
        session
            .refs
            .consume(
                issued.reference,
                &identity.id.to_string(),
                &id,
                binding.connection.id,
                binding.operation,
                &binding.target,
            )
            .map_err(HandoffError::from)?;
        session.in_flight.insert(id);
        Ok(AdmittedRead {
            owner: self,
            issued,
            request_taken: false,
        })
    }

    pub(crate) fn close(
        &self,
        identity: SessionIdentity,
        transport: TransportIdentity,
    ) -> Result<usize, HandoffError> {
        let mut state = self.lock()?;
        let session = state.session(identity, transport)?;
        session.status = SessionStatus::Closed;
        session.refs.revoke_session(&identity.id.to_string())?;
        Ok(session.in_flight.len())
    }

    pub(super) fn discard(&self, issued: &IssuedRead) -> Result<(), HandoffError> {
        let mut state = self.lock()?;
        let session = state.session(issued.correlation.session, issued.transport)?;
        match session.refs.cancel(issued.reference) {
            Ok(()) | Err(ConnectionRefError::Cancelled) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// 监督器可在会话空闲时回收过期引用，签发新引用时也会执行一次清理。
    pub(crate) fn reap_expired(&self) -> Result<usize, HandoffError> {
        let state = self.lock()?;
        match &state.session {
            Some(session) => Ok(session.refs.reap_expired()?),
            None => Ok(0),
        }
    }

    pub(crate) fn retire(
        &self,
        identity: SessionIdentity,
        transport: TransportIdentity,
    ) -> Result<(), HandoffError> {
        let mut state = self.lock()?;
        let session = state.session(identity, transport)?;
        if !matches!(session.status, SessionStatus::Closed) || !session.in_flight.is_empty() {
            return Err(HandoffError::NotDrained);
        }
        // 代次校验先于对引用存储的所有访问，此处可释放请求账本和撤销记录。
        state.session = None;
        Ok(())
    }

    fn remaining_ms(&self, frozen: &FrozenReadScope) -> Result<u32, HandoffError> {
        let now = (self.clock.now)();
        let remaining = frozen.deadline().saturating_duration_since(now);
        let millis = remaining.as_millis().min(u128::from(MAX_TIMEOUT_MS)) as u32;
        if millis == 0 {
            return Err(HandoffError::DeadlineExpired);
        }
        Ok(millis)
    }
}

fn request_for(issued: &IssuedRead, remaining: u32) -> Result<Request, HandoffError> {
    let connection = ConnectionParams {
        connection_ref: issued.reference,
        timeout_ms: TimeoutMs::try_from(remaining).map_err(|_| HandoffError::Internal)?,
    };
    let binding = issued.frozen.binding();
    let page = issued.frozen.page().map(|page| PageParams {
        limit: page.limit,
        cursor: page.cursor,
    });
    let identifier =
        |value: &String| Identifier::try_from(value.clone()).map_err(|_| HandoffError::Internal);
    let call = match (binding.operation, &binding.target, page) {
        (ReadOperation::TestConnection, ReadTarget::Connection, None) => {
            Call::TestConnection(connection)
        }
        (ReadOperation::ListNamespaces, ReadTarget::Connection, Some(page)) => {
            Call::ListNamespaces(ListParams { connection, page })
        }
        (ReadOperation::ListObjects, ReadTarget::Namespace(namespace), Some(page)) => {
            Call::ListObjects(ListObjectsParams {
                connection,
                namespace: identifier(namespace)?,
                page,
            })
        }
        (
            operation @ (ReadOperation::InspectObject | ReadOperation::ReadRows),
            ReadTarget::Object { namespace, name },
            Some(page),
        ) => {
            let params = ObjectPageParams {
                connection,
                object: ObjectTarget {
                    namespace: identifier(namespace)?,
                    name: identifier(name)?,
                },
                page,
            };
            if operation == ReadOperation::InspectObject {
                Call::InspectObject(params)
            } else {
                Call::ReadRows(params)
            }
        }
        _ => return Err(HandoffError::Internal),
    };
    Request::new(issued.correlation.request_id, call).map_err(|_| HandoffError::Internal)
}

#[cfg(test)]
mod tests;
