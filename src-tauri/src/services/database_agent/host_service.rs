//! 单所有者的合成宿主入口。传输、时钟、配置、凭据和行数据均为进程内替身。

use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    database_agent_protocol::{Capability, Cursor, Request, RequestId},
    models::ResourceCategory,
    services::database_connection_ref::AuthorizationScope,
};

use super::{
    host_audit::HostAudit,
    host_audit::{
        AuditAttempt, AuditError, AuditFields, CleanupStatus, Completion, FailureCategory,
    },
    host_broker::reference::{with_reference, CurrentAccess, ReferenceChannel, ReferenceFrame},
    host_broker::{
        project_reply, AdapterCell, AdapterColumn, AdapterData, AdapterOutput, BrokerReply,
    },
    host_cancellation::{
        CancelAck, CancellationCoordinator, ProtocolTerminal, SessionState, TerminalOutcome,
    },
    host_execution::{ExecutionError, HostExecution, SyntheticConfig},
    host_handoff::{RequestCorrelation, ReservedRead, SessionIdentity, TransportIdentity},
    host_policy::{
        evaluate, AdapterReadCapabilities, AuthenticatedSubject, ConnectionSnapshot,
        FrozenReadScope, ReadRequest, ResourcePolicy, VerifiedCursorContext,
    },
    transport::allocate_request_id,
};

const CAPABILITIES: &[Capability] = &[Capability::ReadRows];
const ROWS: &[[Option<&str>; 2]] = &[
    [Some("synthetic-row-one"), None],
    [None, Some("synthetic-row-two")],
    [Some("synthetic-row-three"), Some("synthetic-cell")],
];
const ROTATED_SECRET: &[u8] = b"DB36B_HOST_F_ROTATED_SECRET";

/// 这些输入由合成宿主夹具持有，读请求只携带结构化动作和目标。
struct Trust<'a> {
    subject_id: i64,
    subject: AuthenticatedSubject<'a>,
    scope: &'a AuthorizationScope,
}

#[derive(Clone, Copy)]
struct Session {
    identity: SessionIdentity,
    transport: TransportIdentity,
}

/// 合成通道也必须走独立的编解码，不把内部驱动帧发给助手。
struct SyntheticChannel<'a> {
    runtime: &'a Runtime,
    scenario: Scenario,
}

impl ReferenceChannel for SyntheticChannel<'_> {
    fn binding(&self) -> (SessionIdentity, TransportIdentity) {
        (
            self.runtime.session.identity,
            self.runtime.session.transport,
        )
    }

    fn exchange(
        &mut self,
        offer: &[u8],
        _deadline: Instant,
        stop: &CancellationToken,
    ) -> Result<[u8; ReferenceFrame::SIZE], FailureCategory> {
        let frame = ReferenceFrame::decode(offer)?;
        self.runtime
            .rotate_at(self.scenario, Scenario::RotateBeforeConsume)?;
        match self.scenario {
            Scenario::CancelExchange => stop.cancel(),
            Scenario::ExpireExchange => self.runtime.simulated_now.advance(1000),
            Scenario::MalformedExchange => return Ok([0; ReferenceFrame::SIZE]),
            Scenario::RevokeCapability => self.runtime.verified.set(&[]),
            _ => {}
        }
        frame
            .encode()?
            .try_into()
            .map_err(|_| FailureCategory::ProtocolFailure)
    }
}

struct CursorBinding {
    cursor: Cursor,
    origin: Arc<FrozenReadScope>,
    expires: Instant,
    offset: usize,
}

#[derive(Debug)]
struct ReadPage {
    reply: BrokerReply,
    next: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Normal,
    DriverError,
    CancelQueued,
    CancelExchange,
    ExpireExchange,
    MalformedExchange,
    RevokeCapability,
    Cancel,
    Timeout,
    Revoke,
    MissingAck,
    MissingOriginalTerminal,
    MissingStop,
    SensitiveResult,
    RotateBeforeConsume,
    RotateBeforeRead,
    RotateAfterRead,
    ReplaceConfigAfterRead,
    RotateRunning,
    #[cfg(test)]
    Interrupt,
}

struct HostService {
    audit: HostAudit,
    runtime: Runtime,
    cursor: Option<CursorBinding>,
}

struct Runtime {
    execution: HostExecution,
    cancellation: CancellationCoordinator,
    session: Session,
    connection_id: i64,
    config: SyntheticConfig,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    simulated_now: SimulatedClock,
    isolated: Cell<bool>,
    verified: Cell<&'static [Capability]>,
    #[cfg(test)]
    driver_calls: Cell<usize>,
    #[cfg(test)]
    frames: std::cell::RefCell<Vec<String>>,
}

#[derive(Clone)]
struct SimulatedClock {
    origin: Instant,
    elapsed_ms: Arc<std::sync::atomic::AtomicU64>,
}

impl SimulatedClock {
    fn now(&self) -> Instant {
        use std::sync::atomic::Ordering;
        self.origin + Duration::from_millis(self.elapsed_ms.load(Ordering::Relaxed))
    }

    fn advance(&self, delta_ms: u64) {
        use std::sync::atomic::Ordering;
        self.elapsed_ms.fetch_add(delta_ms, Ordering::Relaxed);
    }
}

impl HostService {
    fn new(
        mut audit: HostAudit,
        connection_id: i64,
        config: SyntheticConfig,
    ) -> Result<Self, AuditError> {
        // 重启后未确认的旧工作只由恢复方清理，入口不会载入原请求。
        if !audit.pending_cleanup()?.is_empty() {
            return Err(AuditError::Closed);
        }
        let simulated_now = SimulatedClock {
            origin: Instant::now(),
            elapsed_ms: Arc::default(),
        };
        let source = simulated_now.clone();
        let clock: Arc<dyn Fn() -> Instant + Send + Sync> = Arc::new(move || source.now());
        let execution_clock = Arc::clone(&clock);
        let execution = HostExecution::new(move || execution_clock());
        execution
            .replace_config(connection_id, config)
            .map_err(|_| AuditError::Unavailable)?;
        let (identity, transport) = execution
            .handoff()
            .begin()
            .map_err(|_| AuditError::Unavailable)?;
        execution
            .handoff()
            .ready(identity, transport, CAPABILITIES)
            .map_err(|_| AuditError::Unavailable)?;
        let cancellation_clock = Arc::clone(&clock);
        let cancellation = CancellationCoordinator::new(move || cancellation_clock(), |_| {});
        cancellation
            .begin_session(identity)
            .map_err(|_| AuditError::Unavailable)?;
        Ok(Self {
            audit,
            runtime: Runtime {
                execution,
                cancellation,
                session: Session {
                    identity,
                    transport,
                },
                connection_id,
                config,
                clock,
                simulated_now,
                isolated: Cell::new(false),
                verified: Cell::new(CAPABILITIES),
                #[cfg(test)]
                driver_calls: Cell::new(0),
                #[cfg(test)]
                frames: std::cell::RefCell::default(),
            },
            cursor: None,
        })
    }

    fn execute(
        &mut self,
        trust: &Trust<'_>,
        request: ReadRequest,
        scenario: Scenario,
    ) -> Result<ReadPage, AuditError> {
        self.execute_stoppable(trust, request, scenario, &CancellationToken::new())
    }

    fn execute_stoppable(
        &mut self,
        trust: &Trust<'_>,
        request: ReadRequest,
        scenario: Scenario,
        stop: &CancellationToken,
    ) -> Result<ReadPage, AuditError> {
        let runtime = &self.runtime;
        if !runtime.can_reuse() {
            return Err(AuditError::Closed);
        }
        let fields = AuditFields {
            subject_id: (trust.subject_id > 0).then_some(trust.subject_id),
            connection_id: (request.connection_id > 0).then_some(request.connection_id),
            resource_type: Some(ResourceCategory::Sql),
            action: Some(request.operation),
        };
        let prepared = runtime.reserve(trust, request, self.cursor.as_ref());
        let result = match prepared {
            Ok((reserved, offset)) => {
                if offset != 0 {
                    // 成功预留后消费续页。执行失败或取消后也不能复用原游标。
                    self.cursor = None;
                }
                let attempt = AuditAttempt::bound(reserved.correlation(), fields);
                self.audit.execute(attempt, || {
                    runtime.run(&reserved, offset, scenario, trust, stop)
                })
            }
            Err(category) => {
                let id = allocate_request_id().map_err(|_| AuditError::Unavailable)?;
                let attempt = AuditAttempt::before_session(id, fields);
                // 元数据缺失同样经过 Host-E 首写与终写，两者之间没有敏感调用。
                self.audit
                    .record_rejection(attempt, category)
                    .and(Err(AuditError::Operation(category)))
            }
        };
        match result {
            Ok((page, next)) => {
                self.cursor = next;
                Ok(page)
            }
            Err(error) => {
                if !matches!(error, AuditError::Operation(_)) {
                    runtime.isolate();
                }
                if !runtime.can_reuse() {
                    self.cursor = None;
                }
                Err(error)
            }
        }
    }
}

impl Runtime {
    fn can_reuse(&self) -> bool {
        !self.isolated.get() && self.cancellation.can_reuse_session(self.session.identity)
    }

    fn isolate(&self) {
        self.isolated.set(true);
        let _ = self
            .execution
            .handoff()
            .close(self.session.identity, self.session.transport);
        if self.cancellation.session_state() != Some(SessionState::Isolated) {
            let _ = self.cancellation.revoke_session(self.session.identity);
        }
    }

    fn reserve(
        &self,
        trust: &Trust<'_>,
        request: ReadRequest,
        cursor: Option<&CursorBinding>,
    ) -> Result<(ReservedRead, usize), FailureCategory> {
        if trust.subject_id <= 0 || request.connection_id != self.connection_id {
            return Err(FailureCategory::Denied);
        }
        let access = self.current_access(trust)?;
        let continuation = cursor.filter(|_| {
            request
                .page
                .as_ref()
                .is_some_and(|page| page.cursor.is_some())
        });
        if let Some(binding) = continuation {
            let original_limit = binding.origin.page().map(|page| u16::from(page.limit));
            let requested_limit = request.page.as_ref().map(|page| u16::from(page.limit));
            if original_limit != requested_limit {
                return Err(FailureCategory::Denied);
            }
        }
        let verified = continuation.map(|binding| {
            VerifiedCursorContext::from_verified(binding.cursor, &binding.origin, binding.expires)
        });
        let frozen = evaluate(
            access.subject,
            &access.policy,
            &access.snapshot,
            &access.adapter,
            request,
            verified.as_ref(),
            access.now,
        )
        .map_err(|denial| match denial {
            super::host_policy::ReadDenial::BudgetExpired => FailureCategory::OperationTimeout,
            _ => FailureCategory::Denied,
        })?;
        let reserved = self
            .execution
            .handoff()
            .reserve(self.session.identity, self.session.transport, frozen)
            .map_err(|error| ExecutionError::from(error).audit_category())?;
        Ok((reserved, continuation.map_or(0, |binding| binding.offset)))
    }

    fn current_access<'a>(
        &self,
        trust: &'a Trust<'_>,
    ) -> Result<CurrentAccess<'a>, FailureCategory> {
        let version = self
            .execution
            .version(self.connection_id)
            .map_err(|error| error.audit_category())?;
        Ok(CurrentAccess {
            subject: &trust.subject,
            policy: ResourcePolicy {
                subject_id: trust.subject.id,
                connection: version,
                scope: trust.scope,
                valid_until: trust.subject.valid_until,
            },
            snapshot: ConnectionSnapshot {
                version,
                saved_capabilities: CAPABILITIES,
                max_page_size: ROWS.len() as u16,
            },
            adapter: AdapterReadCapabilities {
                connection: version,
                verified: self.verified.get(),
            },
            now: (self.clock)(),
        })
    }

    fn run(
        &self,
        reserved: &ReservedRead,
        offset: usize,
        scenario: Scenario,
        trust: &Trust<'_>,
        stop: &CancellationToken,
    ) -> Completion<(ReadPage, Option<CursorBinding>)> {
        let correlation = reserved.correlation();
        let frozen = reserved.frozen();
        let result = self.run_driver(reserved, &frozen, offset, scenario, trust, stop);
        if let Err(category) = &result {
            if self.cancellation.terminal(correlation).is_none()
                && self.cancellation.trigger(correlation, *category).is_err()
            {
                self.isolate();
            }
            if *category == FailureCategory::ConfigurationInvalidated {
                self.isolate();
            }
        }
        let Some((terminal, cleanup)) = self.cancellation.terminal(correlation) else {
            self.isolate();
            return Completion {
                result: result.and(Err(FailureCategory::ProtocolFailure)),
                cleanup: CleanupStatus::Pending,
            };
        };
        if cleanup == CleanupStatus::Pending {
            self.simulated_now.advance(500);
            let _ = self.cancellation.timeout_now();
            self.isolate();
        } else if self.cancellation.session_state() == Some(SessionState::Draining)
            && self
                .cancellation
                .resume_session(self.session.identity)
                .is_err()
        {
            self.isolate();
        }
        match (terminal, result) {
            (TerminalOutcome::Success, Ok((reply, end)))
                if cleanup == CleanupStatus::Confirmed && self.can_reuse() =>
            {
                Completion {
                    result: self.make_page(reply, end, frozen),
                    cleanup,
                }
            }
            (TerminalOutcome::Failure(category), _) => Completion {
                result: Err(category),
                cleanup,
            },
            (TerminalOutcome::Success, _) => {
                self.isolate();
                Completion {
                    result: Err(FailureCategory::ProtocolFailure),
                    cleanup,
                }
            }
        }
    }

    fn run_driver(
        &self,
        reserved: &ReservedRead,
        frozen: &FrozenReadScope,
        offset: usize,
        scenario: Scenario,
        trust: &Trust<'_>,
        stop: &CancellationToken,
    ) -> Result<(BrokerReply, usize), FailureCategory> {
        let correlation = reserved.correlation();
        self.cancellation
            .register(correlation, frozen.binding().connection, frozen.deadline())
            .map_err(|_| FailureCategory::Revoked)?;
        if scenario == Scenario::CancelQueued {
            self.cancellation
                .cancel(correlation)
                .map_err(|_| FailureCategory::ProtocolFailure)?;
            return Err(FailureCategory::Cancelled);
        }
        self.cancellation
            .timeout_now()
            .map_err(|_| FailureCategory::ProtocolFailure)?;
        self.cancellation
            .admit(correlation)
            .map_err(|_| FailureCategory::OperationTimeout)?;
        let result = with_reference(
            &self.execution,
            reserved,
            &mut SyntheticChannel {
                runtime: self,
                scenario,
            },
            stop,
            || self.current_access(trust),
            || {
                self.cancellation
                    .register_in_flight(correlation)
                    .map_err(|_| FailureCategory::ProtocolFailure)?;
                self.rotate_at(scenario, Scenario::RotateBeforeRead)
            },
            |credentialed, verify| {
                self.rotate_at(scenario, Scenario::RotateAfterRead)?;
                if scenario == Scenario::ReplaceConfigAfterRead {
                    self.execution
                        .replace_config(
                            self.connection_id,
                            SyntheticConfig {
                                port: self.config.port.saturating_add(1),
                                ..self.config
                            },
                        )
                        .map_err(|error| error.audit_category())?;
                }
                let mut driver_result = None;
                let result = credentialed.execute_projected_cancellable(
                    stop.child_token(),
                    |frame, scope, _, secret, token| {
                        verify()?;
                        let driven = self.drive(correlation, frame, secret, token, scenario);
                        driver_result = Some(driven);
                        driven?;
                        if scenario == Scenario::DriverError {
                            return Err(FailureCategory::DriverFailure);
                        }
                        verify()?;
                        self.project_rows(frame.id(), scope, offset, scenario)
                    },
                );
                let result = result
                    .map_err(|error| error.audit_category())
                    .and_then(|result| result);
                if let Some(driven) = driver_result {
                    driven?;
                    if let Err(category) = &result {
                        // 投影错误走原驱动失败终态。投影后的代次或预算终检失败保留自己的终态。
                        if *category != FailureCategory::DriverFailure {
                            self.cancellation
                                .trigger(correlation, *category)
                                .map_err(|_| FailureCategory::ProtocolFailure)?;
                        }
                    }
                    self.confirm_completion(correlation, scenario, result.is_ok())?;
                }
                result
            },
        );
        // 先释放 C 持有的 B 在途登记，再通知 D。协议和停止确认各自到达。
        self.cancellation
            .clear_in_flight(correlation)
            .map_err(|_| FailureCategory::ProtocolFailure)?;
        result
    }

    fn rotate_at(&self, scenario: Scenario, checkpoint: Scenario) -> Result<(), FailureCategory> {
        if scenario == checkpoint {
            self.execution
                .replace_credential(self.config.credentials_ref, Ok(ROTATED_SECRET.to_vec()))
                .map_err(|error| error.audit_category())?;
        }
        Ok(())
    }

    fn drive(
        &self,
        correlation: RequestCorrelation,
        frame: &Request,
        secret: &[u8],
        token: &CancellationToken,
        scenario: Scenario,
    ) -> Result<(), FailureCategory> {
        if frame.id() != correlation.request_id || secret.is_empty() {
            return Err(FailureCategory::ProtocolFailure);
        }
        let driver = self
            .cancellation
            .start_driver_with_token(correlation, token.clone())
            .map_err(|_| FailureCategory::ProtocolFailure)?;
        #[cfg(test)]
        {
            self.driver_calls.set(self.driver_calls.get() + 1);
            self.frames
                .borrow_mut()
                .push(serde_json::to_string(frame).expect("synthetic frame"));
        }
        match scenario {
            Scenario::Cancel
            | Scenario::MissingAck
            | Scenario::MissingOriginalTerminal
            | Scenario::MissingStop => {
                self.cancellation
                    .cancel(correlation)
                    .map_err(|_| FailureCategory::ProtocolFailure)?;
            }
            Scenario::Timeout => {
                self.simulated_now.advance(60_000);
                self.cancellation
                    .timeout_now()
                    .map_err(|_| FailureCategory::ProtocolFailure)?;
            }
            Scenario::Revoke => self.isolate(),
            Scenario::RotateRunning => {
                self.rotate_at(scenario, Scenario::RotateRunning)?;
                let version = self
                    .execution
                    .version(self.connection_id)
                    .map_err(|error| error.audit_category())?;
                self.cancellation
                    .invalidate_generation(self.connection_id, version)
                    .map_err(|_| FailureCategory::ProtocolFailure)?;
                self.isolate();
            }
            #[cfg(test)]
            Scenario::Interrupt => panic!("synthetic host interrupted after attempt"),
            _ => {}
        }
        if driver.is_cancelled() != token.is_cancelled()
            || self.cancellation.terminal(correlation).is_some() != token.is_cancelled()
            || self.can_reuse()
        {
            return Err(FailureCategory::ProtocolFailure);
        }
        Ok(())
    }

    fn confirm_completion(
        &self,
        correlation: RequestCorrelation,
        scenario: Scenario,
        success: bool,
    ) -> Result<(), FailureCategory> {
        let coordinator = &self.cancellation;
        coordinator
            .timeout_now()
            .map_err(|_| FailureCategory::ProtocolFailure)?;
        let cancelled = coordinator.terminal(correlation).is_some();
        if scenario != Scenario::MissingOriginalTerminal {
            let protocol = if success {
                ProtocolTerminal::Success
            } else {
                ProtocolTerminal::Failure
            };
            coordinator
                .protocol_terminal(correlation, protocol)
                .map_err(|_| FailureCategory::ProtocolFailure)?;
        }
        if cancelled && scenario != Scenario::MissingAck {
            coordinator
                .protocol_ack(correlation, CancelAck::Requested)
                .map_err(|_| FailureCategory::ProtocolFailure)?;
        }
        if scenario != Scenario::MissingStop {
            coordinator
                .driver_stopped(correlation)
                .map_err(|_| FailureCategory::ProtocolFailure)?;
        }
        if coordinator.can_reuse_session(self.session.identity) {
            return Err(FailureCategory::ProtocolFailure);
        }
        Ok(())
    }

    fn project_rows(
        &self,
        request_id: RequestId,
        scope: &FrozenReadScope,
        offset: usize,
        scenario: Scenario,
    ) -> Result<(BrokerReply, usize), FailureCategory> {
        let limit = scope.page().ok_or(FailureCategory::ProtocolFailure)?.limit;
        let end = (offset + usize::from(u16::from(limit))).min(ROWS.len());
        let rows = ROWS
            .get(offset..end)
            .ok_or(FailureCategory::ProtocolFailure)?
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| match cell {
                        Some(value) => AdapterCell::Text((*value).to_owned()),
                        None => AdapterCell::Null,
                    })
                    .collect()
            })
            .collect();
        let data = AdapterData::Rows {
            columns: vec![AdapterColumn::Ordinary, AdapterColumn::Ordinary],
            rows,
        };
        let data = if scenario == Scenario::SensitiveResult {
            AdapterData::Sensitive
        } else {
            data
        };
        let output = AdapterOutput {
            target: scope.binding().target.clone(),
            data,
        };
        let reply =
            project_reply(scope, request_id, output).map_err(|_| FailureCategory::DriverFailure)?;
        Ok((reply, end))
    }

    fn make_page(
        &self,
        reply: BrokerReply,
        end: usize,
        frozen: Arc<FrozenReadScope>,
    ) -> Result<(ReadPage, Option<CursorBinding>), FailureCategory> {
        let next = if end < ROWS.len() {
            let cursor = Cursor::try_from(format!("cur_{}", Uuid::new_v4()))
                .map_err(|_| FailureCategory::ProtocolFailure)?;
            let expires = ((self.clock)() + Duration::from_secs(30))
                .min(frozen.binding().authorization_expires_at);
            Some(CursorBinding {
                cursor,
                origin: frozen,
                expires,
                offset: end,
            })
        } else {
            None
        };
        Ok((
            ReadPage {
                reply,
                next: next.as_ref().map(|binding| String::from(binding.cursor)),
            },
            next,
        ))
    }
}

#[cfg(test)]
mod tests;
