//! 合成宿主配置、凭据与驱动准入。生产代次权威来源待第 08 项裁决。

use std::{
    collections::HashMap,
    num::NonZeroU64,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Instant,
};

use thiserror::Error;
use tokio_util::sync::CancellationToken;

use super::{
    host_audit::FailureCategory,
    host_handoff::{
        AdmittedRead, HandoffError, HostHandoff, IssuedRead, RequestCorrelation, SessionIdentity,
        TransportIdentity,
    },
    host_policy::{ConnectionVersion, FrozenReadScope},
};
use crate::database_agent_protocol::Request;

// 两个来源各自分配代次。重建合成来源也不能让旧快照重新匹配。
static NEXT_CONFIG_GENERATION: AtomicU64 = AtomicU64::new(1);
static NEXT_CREDENTIAL_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
pub(crate) struct SyntheticConfig {
    pub(crate) host: &'static str,
    pub(crate) port: u16,
    pub(crate) account: &'static str,
    pub(crate) namespace: &'static str,
    pub(crate) tls_required: bool,
    pub(crate) credentials_ref: u64,
}

pub(crate) enum SyntheticCredentialFault {
    Missing,
    Corrupt,
    Locked,
    Unavailable,
}

/// 秘密缓冲只在合成来源和本次执行之间共享，避免按请求复制。
struct Secret(Vec<u8>);

struct ConfigEntry {
    generation: NonZeroU64,
    value: SyntheticConfig,
}

struct CredentialEntry {
    generation: NonZeroU64,
    value: Result<Arc<Secret>, SyntheticCredentialFault>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum ExecutionError {
    #[error("宿主连接配置代次已失效")]
    ConfigurationInvalidated,
    #[error("宿主凭据代次已失效")]
    CredentialInvalidated,
    #[error("宿主凭据不可用")]
    AuthenticationFailed,
    #[error("宿主请求未获准执行")]
    Denied,
    #[error("宿主会话已停止接单")]
    Revoked,
    #[error("宿主执行预算已耗尽")]
    DeadlineExpired,
    #[error("宿主适配器执行失败")]
    DriverFailure,
    #[error("宿主执行状态不可用")]
    Unavailable,
}

impl ExecutionError {
    pub(crate) fn audit_category(&self) -> FailureCategory {
        match self {
            Self::ConfigurationInvalidated | Self::CredentialInvalidated => {
                FailureCategory::ConfigurationInvalidated
            }
            Self::AuthenticationFailed => FailureCategory::AuthenticationFailed,
            Self::Denied => FailureCategory::Denied,
            Self::Revoked => FailureCategory::Revoked,
            Self::DeadlineExpired => FailureCategory::OperationTimeout,
            Self::DriverFailure | Self::Unavailable => FailureCategory::DriverFailure,
        }
    }
}

impl From<HandoffError> for ExecutionError {
    fn from(error: HandoffError) -> Self {
        match error {
            HandoffError::Closed | HandoffError::SessionMismatch => Self::Revoked,
            HandoffError::DeadlineExpired => Self::DeadlineExpired,
            HandoffError::Internal => Self::Unavailable,
            _ => Self::Denied,
        }
    }
}

#[derive(Default)]
struct ExecutionState {
    configs: HashMap<i64, ConfigEntry>,
    credentials: HashMap<u64, CredentialEntry>,
    in_flight: HashMap<String, (RequestCorrelation, CancellationToken)>,
    #[cfg(test)]
    reads: usize,
}

impl ExecutionState {
    fn entries(
        &self,
        connection_id: i64,
        expected: Option<ConnectionVersion>,
    ) -> Result<(&ConfigEntry, &CredentialEntry), ExecutionError> {
        let config = self
            .configs
            .get(&connection_id)
            .filter(|entry| {
                expected.is_none_or(|version| entry.generation == version.config_generation)
            })
            .ok_or(ExecutionError::ConfigurationInvalidated)?;
        let credential = self
            .credentials
            .get(&config.value.credentials_ref)
            .filter(|entry| {
                expected.is_none_or(|version| entry.generation == version.credential_generation)
            })
            .ok_or_else(|| {
                if expected.is_some() {
                    ExecutionError::CredentialInvalidated
                } else {
                    ExecutionError::AuthenticationFailed
                }
            })?;
        Ok((config, credential))
    }

    fn read_credential(
        &mut self,
        expected: ConnectionVersion,
    ) -> Result<Arc<Secret>, ExecutionError> {
        let (_, credential) = self.entries(expected.id, Some(expected))?;
        let secret = credential
            .value
            .as_ref()
            .map(Arc::clone)
            .map_err(|_| ExecutionError::AuthenticationFailed);
        #[cfg(test)]
        {
            self.reads += 1;
        }
        secret
    }
}

/// 与 Host-B 联合检查时先锁代次来源，再锁会话。驱动回调在两把锁释放后运行。
pub(crate) struct HostExecution {
    handoff: HostHandoff,
    state: Mutex<ExecutionState>,
}

impl HostExecution {
    pub(crate) fn new(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self {
            handoff: HostHandoff::new(now),
            state: Mutex::new(ExecutionState::default()),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, ExecutionState>, ExecutionError> {
        self.state.lock().map_err(|_| ExecutionError::Unavailable)
    }

    pub(crate) fn handoff(&self) -> &HostHandoff {
        &self.handoff
    }

    #[cfg(test)]
    pub(super) fn credential_reads(&self) -> usize {
        self.lock().expect("synthetic execution state").reads
    }

    pub(crate) fn replace_config(
        &self,
        id: i64,
        value: SyntheticConfig,
    ) -> Result<(), ExecutionError> {
        let mut state = self.lock()?;
        let generation = next_generation(&NEXT_CONFIG_GENERATION)?;
        state.configs.insert(id, ConfigEntry { generation, value });
        Ok(())
    }

    pub(crate) fn remove_config(&self, id: i64) -> Result<(), ExecutionError> {
        self.lock()?.configs.remove(&id);
        Ok(())
    }

    pub(crate) fn replace_credential(
        &self,
        credentials_ref: u64,
        value: Result<Vec<u8>, SyntheticCredentialFault>,
    ) -> Result<(), ExecutionError> {
        let mut state = self.lock()?;
        let generation = next_generation(&NEXT_CREDENTIAL_GENERATION)?;
        let value = value.and_then(|secret| {
            if secret.is_empty() {
                Err(SyntheticCredentialFault::Corrupt)
            } else {
                Ok(Arc::new(Secret(secret)))
            }
        });
        state
            .credentials
            .insert(credentials_ref, CredentialEntry { generation, value });
        Ok(())
    }

    pub(crate) fn remove_credential(&self, credentials_ref: u64) -> Result<(), ExecutionError> {
        self.lock()?.credentials.remove(&credentials_ref);
        Ok(())
    }

    /// 为 Host-A 提供同一时点的代次元数据，冻结范围时无需读取秘密。
    pub(crate) fn version(&self, id: i64) -> Result<ConnectionVersion, ExecutionError> {
        let state = self.lock()?;
        let (config, credential) = state.entries(id, None)?;
        Ok(ConnectionVersion {
            id,
            config_generation: config.generation,
            credential_generation: credential.generation,
        })
    }

    pub(crate) fn consume<'a>(
        &'a self,
        session: SessionIdentity,
        transport: TransportIdentity,
        issued: &'a IssuedRead,
    ) -> Result<PendingRead<'a>, ExecutionError> {
        let state = self.lock()?;
        let admitted = self
            .handoff
            .handoff_checked(session, transport, issued, |frozen| {
                let version = frozen.binding().connection;
                state.entries(version.id, Some(version)).map(|_| ())
            })?;
        Ok(PendingRead {
            host: self,
            transport,
            admitted,
        })
    }

    /// 供后续取消编排取得已登记的占位句柄。
    pub(crate) fn cancellation_handle(
        &self,
        correlation: RequestCorrelation,
    ) -> Result<Option<CancellationToken>, ExecutionError> {
        Ok(self
            .lock()?
            .in_flight
            .get(&String::from(correlation.request_id))
            .filter(|(registered, _)| *registered == correlation)
            .map(|(_, token)| token.clone()))
    }
}

fn next_generation(counter: &AtomicU64) -> Result<NonZeroU64, ExecutionError> {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        })
        .ok()
        .and_then(NonZeroU64::new)
        .ok_or(ExecutionError::Unavailable)
}

#[must_use]
pub(crate) struct PendingRead<'a> {
    host: &'a HostExecution,
    transport: TransportIdentity,
    admitted: AdmittedRead<'a>,
}

impl<'a> PendingRead<'a> {
    pub(crate) fn execute(self, adapter: impl SyntheticAdapter) -> Result<Request, ExecutionError> {
        self.read_credential()?.execute(adapter)
    }

    pub(super) fn read_credential(self) -> Result<CredentialedRead<'a>, ExecutionError> {
        let mut state = self.host.lock()?;
        let version = self.admitted.frozen().binding().connection;
        let secret = self
            .admitted
            .while_ready(|| state.read_credential(version))??;
        Ok(CredentialedRead {
            pending: self,
            secret,
        })
    }
}

/// 假适配器仅借用秘密并返回固定形状的结果。
pub(crate) trait SyntheticAdapter {
    fn execute(
        self,
        scope: &FrozenReadScope,
        config: &SyntheticConfig,
        secret: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<(), ()>;
}

pub(super) struct CredentialedRead<'a> {
    pending: PendingRead<'a>,
    secret: Arc<Secret>,
}

impl CredentialedRead<'_> {
    fn execute(self, adapter: impl SyntheticAdapter) -> Result<Request, ExecutionError> {
        self.execute_with(
            CancellationToken::new(),
            |_, scope, config, secret, cancellation| {
                adapter.execute(scope, config, secret, cancellation)
            },
        )
    }

    /// 组合入口把同一取消令牌交给准入登记和取消协调器，并可观测关联后的帧。
    pub(super) fn execute_with(
        self,
        cancellation: CancellationToken,
        adapter: impl FnOnce(
            &Request,
            &FrozenReadScope,
            &SyntheticConfig,
            &[u8],
            &CancellationToken,
        ) -> Result<(), ()>,
    ) -> Result<Request, ExecutionError> {
        let Self {
            mut pending,
            secret,
        } = self;
        let correlation = pending.admitted.correlation();
        let request_id = String::from(correlation.request_id);
        let (request, config) = {
            let mut state = pending.host.lock()?;
            let version = pending.admitted.frozen().binding().connection;
            let (config, _) = state.entries(version.id, Some(version))?;
            let config = config.value;
            let request = pending.admitted.take_request_with(pending.transport, || {
                state
                    .in_flight
                    .insert(request_id.clone(), (correlation, cancellation.clone()));
            })?;
            (request, config)
        };
        let _task = InFlight {
            host: pending.host,
            request_id,
        };
        // 准入先发生时，取消句柄已经可见。秘密在本次回调退出时释放。
        let secret = secret;
        adapter(
            &request,
            pending.admitted.frozen(),
            &config,
            &secret.0,
            &cancellation,
        )
        .map_err(|()| ExecutionError::DriverFailure)?;
        Ok(request)
    }
}

struct InFlight<'a> {
    host: &'a HostExecution,
    request_id: String,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.host.state.lock() {
            state.in_flight.remove(&self.request_id);
        }
    }
}

#[cfg(test)]
mod tests;
