//! 宿主请求的合成取消、超时、撤销和终态仲裁。
//!
//! 该模块只接收 Host-B 的请求关联、Host-C 的连接代次和 Host-E 的固定审计投影。
//! 生产 Agent、真实驱动、`AuditService` 和桌面入口均不在本模块的依赖图内。

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use thiserror::Error;
use tokio_util::sync::CancellationToken;

use super::{
    host_audit::{CleanupStatus, FailureCategory},
    host_handoff::{RequestCorrelation, SessionIdentity},
    host_policy::ConnectionVersion,
};

const CANCEL_GRACE: Duration = Duration::from_millis(500);

/// 协议取消 ACK 的两种合法结果。两者都表示取消帧已被对端处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelAck {
    Requested,
    NotPending,
}

/// 原请求的终态只用于确认协议收尾。宿主已经先行终止时，成功结果会被丢弃。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtocolTerminal {
    Success,
    Failure,
}

/// 驱动回调结束时向协调器提交的固定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DriverResult {
    Success,
    Failure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalOutcome {
    Success,
    Failure(FailureCategory),
}

/// 首次终态审计投影。它只包含 Host-E 的固定字段，不包含引用、凭据、游标或结果行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TerminalProjection {
    pub(crate) correlation: RequestCorrelation,
    pub(crate) outcome: TerminalOutcome,
    pub(crate) cleanup: CleanupStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuditEvent {
    Attempt(TerminalProjection),
    CleanupConfirmed(RequestCorrelation),
}

pub(crate) type AuditSink = Arc<dyn Fn(AuditEvent) + Send + Sync + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    Delivered,
    DroppedLate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionState {
    Accepting,
    Draining,
    Revoked,
    Isolated,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum CancellationError {
    #[error("请求未知或已回收")]
    UnknownRequest,
    #[error("请求已经产生终态")]
    Terminal,
    #[error("请求状态不允许该操作")]
    InvalidState,
    #[error("会话不接受新请求")]
    SessionUnavailable,
    #[error("请求 ID 已经登记")]
    DuplicateRequest,
    #[error("会话仍有未确认的清理")]
    NotDrained,
    #[error("会话已隔离，必须建立新会话")]
    Isolated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Admitted,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DriverState {
    NotStarted,
    Running,
    StopRequested,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProtocolState {
    cancel_sent: bool,
    cancel_ack: bool,
    original_terminal: bool,
}

impl Default for ProtocolState {
    fn default() -> Self {
        Self {
            cancel_sent: false,
            cancel_ack: false,
            original_terminal: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TerminalRecord {
    outcome: TerminalOutcome,
    cleanup: CleanupStatus,
    cleanup_deadline: Option<Instant>,
}

struct RequestRecord {
    correlation: RequestCorrelation,
    version: ConnectionVersion,
    deadline: Instant,
    timeout_category: FailureCategory,
    phase: Phase,
    driver: DriverState,
    cancellation: CancellationToken,
    protocol: ProtocolState,
    handoff_registered: bool,
    terminal: Option<TerminalRecord>,
    cleanup_confirmed_event: bool,
}

struct CoordinatorState {
    session: Option<SessionRecord>,
    requests: HashMap<String, RequestRecord>,
}

struct SessionRecord {
    identity: SessionIdentity,
    state: SessionState,
}

impl Default for CoordinatorState {
    fn default() -> Self {
        Self {
            session: None,
            requests: HashMap::new(),
        }
    }
}

/// 合成协调器。调用方在同一个协调器上串行提交 B/C/D 的边界事件，
/// 测试可以用假时钟推进截止时间并用内存回调接收固定审计投影。
pub(crate) struct CancellationCoordinator {
    state: Mutex<CoordinatorState>,
    now: Arc<dyn Fn() -> Instant + Send + Sync>,
    sink: AuditSink,
}

/// 已登记的驱动取消句柄。取消 future 只观察宿主令牌，不连接真实驱动。
pub(crate) struct DriverHandle {
    cancellation: CancellationToken,
}

impl DriverHandle {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub(crate) async fn cancelled(&self) {
        self.cancellation.cancelled().await;
    }
}

impl CancellationCoordinator {
    pub(crate) fn new(
        now: impl Fn() -> Instant + Send + Sync + 'static,
        sink: impl Fn(AuditEvent) + Send + Sync + 'static,
    ) -> Self {
        Self {
            state: Mutex::new(CoordinatorState::default()),
            now: Arc::new(now),
            sink: Arc::new(sink),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, CoordinatorState>, CancellationError> {
        self.state
            .lock()
            .map_err(|_| CancellationError::SessionUnavailable)
    }

    pub(crate) fn begin_session(&self, identity: SessionIdentity) -> Result<(), CancellationError> {
        let mut state = self.lock()?;
        if state.session.is_some() {
            return Err(CancellationError::SessionUnavailable);
        }
        state.session = Some(SessionRecord {
            identity,
            state: SessionState::Accepting,
        });
        Ok(())
    }

    pub(crate) fn session_state(&self) -> Option<SessionState> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.session.as_ref().map(|session| session.state))
    }

    pub(crate) fn register(
        &self,
        correlation: RequestCorrelation,
        version: ConnectionVersion,
        deadline: Instant,
    ) -> Result<(), CancellationError> {
        let mut state = self.lock()?;
        let session = state
            .session
            .as_ref()
            .filter(|session| {
                session.identity == correlation.session && session.state == SessionState::Accepting
            })
            .ok_or(CancellationError::SessionUnavailable)?;
        let id = String::from(correlation.request_id);
        if state.requests.contains_key(&id) {
            return Err(CancellationError::DuplicateRequest);
        }
        let _ = session;
        state.requests.insert(
            id,
            RequestRecord {
                correlation,
                version,
                deadline,
                timeout_category: FailureCategory::OperationTimeout,
                phase: Phase::Queued,
                driver: DriverState::NotStarted,
                cancellation: CancellationToken::new(),
                protocol: ProtocolState::default(),
                handoff_registered: false,
                terminal: None,
                cleanup_confirmed_event: false,
            },
        );
        Ok(())
    }

    pub(crate) fn register_connect_timeout(
        &self,
        correlation: RequestCorrelation,
        version: ConnectionVersion,
        deadline: Instant,
    ) -> Result<(), CancellationError> {
        self.register(correlation, version, deadline)?;
        if let Ok(mut state) = self.lock() {
            if let Some(request) = state
                .requests
                .get_mut(&String::from(correlation.request_id))
            {
                request.timeout_category = FailureCategory::ConnectTimeout;
            }
        }
        Ok(())
    }

    pub(crate) fn admit(&self, correlation: RequestCorrelation) -> Result<(), CancellationError> {
        let mut state = self.lock()?;
        let request = state
            .requests
            .get_mut(&String::from(correlation.request_id))
            .ok_or(CancellationError::UnknownRequest)?;
        if request.correlation != correlation {
            return Err(CancellationError::UnknownRequest);
        }
        if request.terminal.is_some() {
            return Err(CancellationError::Terminal);
        }
        if request.phase != Phase::Queued {
            return Err(CancellationError::InvalidState);
        }
        request.phase = Phase::Admitted;
        Ok(())
    }

    /// 对应 Host-B 的已消费引用和在途登记。没有该调用，取消中的会话不能被复用。
    pub(crate) fn register_in_flight(
        &self,
        correlation: RequestCorrelation,
    ) -> Result<(), CancellationError> {
        let mut state = self.lock()?;
        let request = state
            .requests
            .get_mut(&String::from(correlation.request_id))
            .ok_or(CancellationError::UnknownRequest)?;
        if request.correlation != correlation {
            return Err(CancellationError::UnknownRequest);
        }
        if request.terminal.is_some() || request.phase != Phase::Admitted {
            return Err(if request.terminal.is_some() {
                CancellationError::Terminal
            } else {
                CancellationError::InvalidState
            });
        }
        request.handoff_registered = true;
        Ok(())
    }

    pub(crate) fn start_driver(
        &self,
        correlation: RequestCorrelation,
    ) -> Result<DriverHandle, CancellationError> {
        self.start_driver_inner(correlation, None)
    }

    pub(super) fn start_driver_with_token(
        &self,
        correlation: RequestCorrelation,
        cancellation: CancellationToken,
    ) -> Result<DriverHandle, CancellationError> {
        self.start_driver_inner(correlation, Some(cancellation))
    }

    fn start_driver_inner(
        &self,
        correlation: RequestCorrelation,
        cancellation: Option<CancellationToken>,
    ) -> Result<DriverHandle, CancellationError> {
        let mut state = self.lock()?;
        let request = state
            .requests
            .get_mut(&String::from(correlation.request_id))
            .ok_or(CancellationError::UnknownRequest)?;
        if request.correlation != correlation {
            return Err(CancellationError::UnknownRequest);
        }
        if request.terminal.is_some() {
            return Err(CancellationError::Terminal);
        }
        if request.phase != Phase::Admitted || !request.handoff_registered {
            return Err(CancellationError::InvalidState);
        }
        request.phase = Phase::Running;
        request.driver = DriverState::Running;
        if let Some(cancellation) = cancellation {
            request.cancellation = cancellation;
        }
        Ok(DriverHandle {
            cancellation: request.cancellation.clone(),
        })
    }

    pub(crate) fn cancel(&self, correlation: RequestCorrelation) -> Result<(), CancellationError> {
        self.trigger(correlation, FailureCategory::Cancelled)
    }

    pub(crate) fn revoke_session(&self, session: SessionIdentity) -> Result<(), CancellationError> {
        let mut actions = Vec::new();
        let mut events = Vec::new();
        {
            let mut state = self.lock()?;
            let current = state
                .session
                .as_mut()
                .filter(|current| current.identity == session)
                .ok_or(CancellationError::UnknownRequest)?;
            current.state = SessionState::Revoked;
            let ids: Vec<String> = state
                .requests
                .values()
                .filter(|request| request.correlation.session == session)
                .map(|request| String::from(request.correlation.request_id))
                .collect();
            for id in ids {
                if let Some(action) = trigger_locked(
                    &mut state,
                    &id,
                    FailureCategory::Revoked,
                    (self.now)(),
                    &mut events,
                )? {
                    actions.push(action);
                }
                events.extend(complete_cleanup_locked(&mut state, &id)?);
            }
        }
        execute_actions(actions);
        self.emit(events);
        Ok(())
    }

    pub(crate) fn invalidate_generation(
        &self,
        connection_id: i64,
        current: ConnectionVersion,
    ) -> Result<usize, CancellationError> {
        let now = (self.now)();
        let mut actions = Vec::new();
        let mut events = Vec::new();
        let mut changed = 0;
        {
            let mut state = self.lock()?;
            let ids: Vec<(String, FailureCategory)> = state
                .requests
                .values()
                .filter(|request| {
                    request.version.id == connection_id
                        && request.terminal.is_none()
                        && request.version != current
                })
                .map(|request| {
                    let category = if request.version.config_generation != current.config_generation
                    {
                        FailureCategory::ConfigurationInvalidated
                    } else {
                        FailureCategory::AuthenticationFailed
                    };
                    (String::from(request.correlation.request_id), category)
                })
                .collect();
            for (id, category) in ids {
                changed += 1;
                if let Some(action) = trigger_locked(&mut state, &id, category, now, &mut events)? {
                    actions.push(action);
                }
                events.extend(complete_cleanup_locked(&mut state, &id)?);
            }
        }
        execute_actions(actions);
        self.emit(events);
        Ok(changed)
    }

    pub(crate) fn timeout_now(&self) -> Result<usize, CancellationError> {
        let now = (self.now)();
        let mut actions = Vec::new();
        let mut events = Vec::new();
        let mut expired = 0;
        {
            let mut state = self.lock()?;
            let ids: Vec<String> = state
                .requests
                .values()
                .filter(|request| request.terminal.is_none() && now >= request.deadline)
                .map(|request| String::from(request.correlation.request_id))
                .collect();
            for id in ids {
                expired += 1;
                let category = state
                    .requests
                    .get(&id)
                    .map(|request| request.timeout_category)
                    .ok_or(CancellationError::UnknownRequest)?;
                if let Some(action) = trigger_locked(&mut state, &id, category, now, &mut events)? {
                    actions.push(action);
                }
                events.extend(complete_cleanup_locked(&mut state, &id)?);
            }
            let ids: Vec<String> = state
                .requests
                .values()
                .filter(|request| {
                    request
                        .terminal
                        .is_some_and(|terminal| terminal.cleanup == CleanupStatus::Pending)
                        && request
                            .terminal
                            .and_then(|terminal| terminal.cleanup_deadline)
                            .is_some_and(|deadline| now >= deadline)
                })
                .map(|request| String::from(request.correlation.request_id))
                .collect();
            if !ids.is_empty() {
                if let Some(session) = state.session.as_mut() {
                    session.state = SessionState::Isolated;
                }
            }
        }
        execute_actions(actions);
        self.emit(events);
        Ok(expired)
    }

    pub(crate) fn protocol_ack(
        &self,
        correlation: RequestCorrelation,
        _ack: CancelAck,
    ) -> Result<(), CancellationError> {
        let mut state = self.lock()?;
        let request = state
            .requests
            .get_mut(&String::from(correlation.request_id))
            .ok_or(CancellationError::UnknownRequest)?;
        if request.correlation != correlation {
            return Err(CancellationError::UnknownRequest);
        }
        if !request.protocol.cancel_sent {
            return Err(CancellationError::InvalidState);
        }
        request.protocol.cancel_ack = true;
        Ok(())
    }

    pub(crate) fn protocol_terminal(
        &self,
        correlation: RequestCorrelation,
        result: ProtocolTerminal,
    ) -> Result<Delivery, CancellationError> {
        let mut events = Vec::new();
        let delivery;
        {
            let mut state = self.lock()?;
            let id = String::from(correlation.request_id);
            let request = state
                .requests
                .get_mut(&id)
                .ok_or(CancellationError::UnknownRequest)?;
            if request.correlation != correlation {
                return Err(CancellationError::UnknownRequest);
            }
            if request.phase != Phase::Running || !request.handoff_registered {
                return Err(CancellationError::InvalidState);
            }
            request.protocol.original_terminal = true;
            if request.terminal.is_some() {
                delivery = Delivery::DroppedLate;
            } else {
                let outcome = match result {
                    ProtocolTerminal::Success => TerminalOutcome::Success,
                    ProtocolTerminal::Failure => {
                        TerminalOutcome::Failure(FailureCategory::DriverFailure)
                    }
                };
                events.extend(set_terminal_locked(
                    request,
                    outcome,
                    CleanupStatus::Pending,
                    (self.now)(),
                ));
                delivery = if result == ProtocolTerminal::Success {
                    Delivery::Delivered
                } else {
                    Delivery::DroppedLate
                };
            }
            events.extend(complete_cleanup_locked(&mut state, &id)?);
        }
        self.emit(events);
        Ok(delivery)
    }

    pub(crate) fn driver_finished(
        &self,
        correlation: RequestCorrelation,
        result: DriverResult,
    ) -> Result<Delivery, CancellationError> {
        let mut events = Vec::new();
        let delivery;
        {
            let mut state = self.lock()?;
            let id = String::from(correlation.request_id);
            let request = state
                .requests
                .get_mut(&id)
                .ok_or(CancellationError::UnknownRequest)?;
            if request.correlation != correlation {
                return Err(CancellationError::UnknownRequest);
            }
            if request.phase != Phase::Running
                || !request.handoff_registered
                || !matches!(
                    request.driver,
                    DriverState::Running | DriverState::StopRequested
                )
            {
                return Err(CancellationError::InvalidState);
            }
            request.driver = DriverState::Stopped;
            request.protocol.original_terminal = true;
            if request.terminal.is_some() {
                delivery = Delivery::DroppedLate;
            } else {
                let outcome = match result {
                    DriverResult::Success => TerminalOutcome::Success,
                    DriverResult::Failure => {
                        TerminalOutcome::Failure(FailureCategory::DriverFailure)
                    }
                };
                events.extend(set_terminal_locked(
                    request,
                    outcome,
                    CleanupStatus::Pending,
                    (self.now)(),
                ));
                delivery = if result == DriverResult::Success {
                    Delivery::Delivered
                } else {
                    Delivery::DroppedLate
                };
            }
            events.extend(complete_cleanup_locked(&mut state, &id)?);
        }
        self.emit(events);
        Ok(delivery)
    }

    pub(crate) fn driver_stopped(
        &self,
        correlation: RequestCorrelation,
    ) -> Result<(), CancellationError> {
        let mut events = Vec::new();
        {
            let mut state = self.lock()?;
            let id = String::from(correlation.request_id);
            let request = state
                .requests
                .get_mut(&id)
                .ok_or(CancellationError::UnknownRequest)?;
            if request.correlation != correlation {
                return Err(CancellationError::UnknownRequest);
            }
            request.driver = DriverState::Stopped;
            events.extend(complete_cleanup_locked(&mut state, &id)?);
        }
        self.emit(events);
        Ok(())
    }

    pub(crate) fn clear_in_flight(
        &self,
        correlation: RequestCorrelation,
    ) -> Result<(), CancellationError> {
        let mut events = Vec::new();
        {
            let mut state = self.lock()?;
            let id = String::from(correlation.request_id);
            let request = state
                .requests
                .get_mut(&id)
                .ok_or(CancellationError::UnknownRequest)?;
            if request.correlation != correlation {
                return Err(CancellationError::UnknownRequest);
            }
            request.handoff_registered = false;
            events.extend(complete_cleanup_locked(&mut state, &id)?);
        }
        self.emit(events);
        Ok(())
    }

    pub(crate) fn resume_session(&self, session: SessionIdentity) -> Result<(), CancellationError> {
        let mut state = self.lock()?;
        let current_state = state
            .session
            .as_ref()
            .filter(|current| current.identity == session)
            .map(|current| current.state)
            .ok_or(CancellationError::SessionUnavailable)?;
        if current_state == SessionState::Isolated || current_state == SessionState::Revoked {
            return Err(if current_state == SessionState::Isolated {
                CancellationError::Isolated
            } else {
                CancellationError::SessionUnavailable
            });
        }
        if state.requests.values().any(|request| {
            request.correlation.session == session
                && (!request.handoff_registered
                    && request
                        .terminal
                        .is_some_and(|terminal| terminal.cleanup == CleanupStatus::Pending))
                || (request.correlation.session == session && request.handoff_registered)
        }) {
            return Err(CancellationError::NotDrained);
        }
        state
            .session
            .as_mut()
            .ok_or(CancellationError::SessionUnavailable)?
            .state = SessionState::Accepting;
        Ok(())
    }

    pub(crate) fn terminal(
        &self,
        correlation: RequestCorrelation,
    ) -> Option<(TerminalOutcome, CleanupStatus)> {
        self.state.lock().ok().and_then(|state| {
            state
                .requests
                .get(&String::from(correlation.request_id))
                .filter(|request| request.correlation == correlation)
                .and_then(|request| {
                    request
                        .terminal
                        .map(|terminal| (terminal.outcome, terminal.cleanup))
                })
        })
    }

    pub(crate) fn can_reuse_session(&self, session: SessionIdentity) -> bool {
        self.state.lock().ok().is_some_and(|state| {
            state.session.as_ref().is_some_and(|current| {
                current.identity == session
                    && current.state != SessionState::Isolated
                    && current.state != SessionState::Revoked
                    && state.requests.values().all(|request| {
                        request.correlation.session != session
                            || (request.terminal.is_some()
                                && !request.handoff_registered
                                && request.terminal.is_some_and(|terminal| {
                                    terminal.cleanup != CleanupStatus::Pending
                                }))
                    })
            })
        })
    }

    pub(super) fn trigger(
        &self,
        correlation: RequestCorrelation,
        category: FailureCategory,
    ) -> Result<(), CancellationError> {
        let mut events = Vec::new();
        let action = {
            let mut state = self.lock()?;
            let id = String::from(correlation.request_id);
            let request = state
                .requests
                .get(&id)
                .ok_or(CancellationError::UnknownRequest)?;
            if request.correlation != correlation {
                return Err(CancellationError::UnknownRequest);
            }
            let action = trigger_locked(&mut state, &id, category, (self.now)(), &mut events)?;
            events.extend(complete_cleanup_locked(&mut state, &id)?);
            action
        };
        execute_actions(action.into_iter().collect());
        self.emit(events);
        Ok(())
    }

    fn emit(&self, events: Vec<AuditEvent>) {
        for event in events {
            (self.sink)(event);
        }
    }
}

struct TriggerAction {
    cancellation: Option<CancellationToken>,
}

fn trigger_locked(
    state: &mut CoordinatorState,
    id: &str,
    category: FailureCategory,
    now: Instant,
    events: &mut Vec<AuditEvent>,
) -> Result<Option<TriggerAction>, CancellationError> {
    let request = state
        .requests
        .get_mut(id)
        .ok_or(CancellationError::UnknownRequest)?;
    if request.terminal.is_some() {
        return Ok(None);
    }
    let running = request.phase == Phase::Running;
    let outcome = TerminalOutcome::Failure(category);
    let cleanup = if running {
        CleanupStatus::Pending
    } else {
        CleanupStatus::NotRequired
    };
    let terminal_events = set_terminal_locked(request, outcome, cleanup, now);
    events.extend(terminal_events.iter().copied());
    if !terminal_events.is_empty() {
        if running {
            request.protocol.cancel_sent = true;
            request.driver = DriverState::StopRequested;
            if let Some(session) = state.session.as_mut() {
                if session.identity == request.correlation.session
                    && session.state == SessionState::Accepting
                {
                    session.state = SessionState::Draining;
                }
            }
            if let Some(terminal) = request.terminal.as_mut() {
                terminal.cleanup_deadline = Some(now + CANCEL_GRACE);
            }
            return Ok(Some(TriggerAction {
                cancellation: Some(request.cancellation.clone()),
            }));
        }
    }
    Ok(None)
}

fn set_terminal_locked(
    request: &mut RequestRecord,
    outcome: TerminalOutcome,
    cleanup: CleanupStatus,
    now: Instant,
) -> Vec<AuditEvent> {
    if request.terminal.is_some() {
        return Vec::new();
    }
    let cleanup_deadline = (cleanup == CleanupStatus::Pending).then(|| now + CANCEL_GRACE);
    request.terminal = Some(TerminalRecord {
        outcome,
        cleanup,
        cleanup_deadline,
    });
    vec![AuditEvent::Attempt(TerminalProjection {
        correlation: request.correlation,
        outcome,
        cleanup,
    })]
}

fn complete_cleanup_locked(
    state: &mut CoordinatorState,
    id: &str,
) -> Result<Vec<AuditEvent>, CancellationError> {
    let request = state
        .requests
        .get_mut(id)
        .ok_or(CancellationError::UnknownRequest)?;
    let Some(terminal) = request.terminal.as_mut() else {
        return Ok(Vec::new());
    };
    let complete = terminal.cleanup == CleanupStatus::Pending
        && !request.handoff_registered
        && request.driver == DriverState::Stopped
        && (!request.protocol.cancel_sent
            || (request.protocol.cancel_ack && request.protocol.original_terminal));
    if !complete || request.cleanup_confirmed_event {
        return Ok(Vec::new());
    }
    terminal.cleanup = CleanupStatus::Confirmed;
    request.cleanup_confirmed_event = true;
    Ok(vec![AuditEvent::CleanupConfirmed(request.correlation)])
}

fn execute_actions(actions: Vec<TriggerAction>) {
    for action in actions {
        if let Some(cancellation) = action.cancellation {
            cancellation.cancel();
        }
    }
}

#[cfg(test)]
mod tests;
