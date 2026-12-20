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
use crate::{
    database_agent_protocol::Request, services::database_connection_ref::ConnectionRefError,
};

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
pub(super) struct Secret(Vec<u8>);

impl Secret {
    pub(super) fn new(bytes: Vec<u8>) -> Result<Self, CredentialUnavailable> {
        if bytes.is_empty() {
            return Err(CredentialUnavailable);
        }
        Ok(Self(bytes))
    }
}

pub(super) struct CredentialUnavailable;

/// 代次查询只读取元数据。来源由宿主独占，轮换与准入在同一把宿主锁下排序。
pub(super) trait CredentialProvider: Send {
    fn generation(&self, credentials_ref: u64) -> Option<NonZeroU64>;

    fn read_expected(
        &mut self,
        credentials_ref: u64,
        expected: NonZeroU64,
    ) -> Result<Arc<Secret>, CredentialUnavailable>;
}

struct ConfigEntry {
    generation: NonZeroU64,
    value: SyntheticConfig,
}

struct CredentialEntry {
    generation: NonZeroU64,
    value: Result<Arc<Secret>, SyntheticCredentialFault>,
}

#[derive(Default)]
pub(crate) struct SyntheticCredentials {
    entries: HashMap<u64, CredentialEntry>,
}

impl CredentialProvider for SyntheticCredentials {
    fn generation(&self, credentials_ref: u64) -> Option<NonZeroU64> {
        self.entries
            .get(&credentials_ref)
            .map(|entry| entry.generation)
    }

    fn read_expected(
        &mut self,
        credentials_ref: u64,
        expected: NonZeroU64,
    ) -> Result<Arc<Secret>, CredentialUnavailable> {
        self.entries
            .get(&credentials_ref)
            .filter(|entry| entry.generation == expected)
            .and_then(|entry| entry.value.as_ref().ok())
            .map(Arc::clone)
            .ok_or(CredentialUnavailable)
    }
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
    #[error("宿主连接引用已过期")]
    ReferenceExpired,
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
            Self::Denied | Self::ReferenceExpired => FailureCategory::Denied,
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
            HandoffError::Reference(ConnectionRefError::Expired) => Self::ReferenceExpired,
            HandoffError::Internal => Self::Unavailable,
            _ => Self::Denied,
        }
    }
}

struct ExecutionState<P> {
    configs: HashMap<i64, ConfigEntry>,
    credentials: P,
    in_flight: HashMap<String, (RequestCorrelation, CancellationToken)>,
    #[cfg(test)]
    reads: usize,
}

impl<P: CredentialProvider> ExecutionState<P> {
    fn entries(
        &self,
        connection_id: i64,
        expected: Option<ConnectionVersion>,
    ) -> Result<(&ConfigEntry, NonZeroU64), ExecutionError> {
        let config = self
            .configs
            .get(&connection_id)
            .filter(|entry| {
                expected.is_none_or(|version| entry.generation == version.config_generation)
            })
            .ok_or(ExecutionError::ConfigurationInvalidated)?;
        let credential = self
            .credentials
            .generation(config.value.credentials_ref)
            .filter(|generation| {
                expected.is_none_or(|version| *generation == version.credential_generation)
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
        let (config, generation) = self.entries(expected.id, Some(expected))?;
        let secret = self
            .credentials
            .read_expected(config.value.credentials_ref, generation)
            .map_err(|_| ExecutionError::AuthenticationFailed);
        #[cfg(test)]
        {
            self.reads += 1;
        }
        secret
    }
}

/// 与 Host-B 联合检查时先锁代次来源，再锁会话。驱动回调在两把锁释放后运行。
pub(super) struct HostExecution<P = SyntheticCredentials> {
    handoff: HostHandoff,
    state: Mutex<ExecutionState<P>>,
}

impl HostExecution {
    pub(crate) fn new(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self::with_provider(now, SyntheticCredentials::default())
    }

    pub(crate) fn replace_credential(
        &self,
        credentials_ref: u64,
        value: Result<Vec<u8>, SyntheticCredentialFault>,
    ) -> Result<(), ExecutionError> {
        let mut state = self.lock()?;
        let generation = next_generation(&NEXT_CREDENTIAL_GENERATION)?;
        let value = value.and_then(|bytes| {
            Secret::new(bytes)
                .map(Arc::new)
                .map_err(|_| SyntheticCredentialFault::Corrupt)
        });
        state
            .credentials
            .entries
            .insert(credentials_ref, CredentialEntry { generation, value });
        Ok(())
    }

    pub(crate) fn remove_credential(&self, credentials_ref: u64) -> Result<(), ExecutionError> {
        self.lock()?.credentials.entries.remove(&credentials_ref);
        Ok(())
    }
}

impl<P: CredentialProvider> HostExecution<P> {
    pub(super) fn with_provider(
        now: impl Fn() -> Instant + Send + Sync + 'static,
        credentials: P,
    ) -> Self {
        Self {
            handoff: HostHandoff::new(now),
            state: Mutex::new(ExecutionState {
                configs: HashMap::new(),
                credentials,
                in_flight: HashMap::new(),
                #[cfg(test)]
                reads: 0,
            }),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, ExecutionState<P>>, ExecutionError> {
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

    /// 为 Host-A 提供同一时点的代次元数据，冻结范围时无需读取秘密。
    pub(crate) fn version(&self, id: i64) -> Result<ConnectionVersion, ExecutionError> {
        let state = self.lock()?;
        let (config, credential) = state.entries(id, None)?;
        Ok(ConnectionVersion {
            id,
            config_generation: config.generation,
            credential_generation: credential,
        })
    }

    pub(crate) fn consume<'a>(
        &'a self,
        session: SessionIdentity,
        transport: TransportIdentity,
        issued: &'a IssuedRead,
    ) -> Result<PendingRead<'a, P>, ExecutionError> {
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
pub(super) struct PendingRead<'a, P = SyntheticCredentials> {
    host: &'a HostExecution<P>,
    transport: TransportIdentity,
    admitted: AdmittedRead<'a>,
}

impl<'a, P: CredentialProvider> PendingRead<'a, P> {
    pub(crate) fn execute(self, adapter: impl SyntheticAdapter) -> Result<Request, ExecutionError> {
        self.read_credential()?.execute(adapter)
    }

    pub(super) fn read_credential(self) -> Result<CredentialedRead<'a, P>, ExecutionError> {
        self.read_credential_unless_cancelled(&CancellationToken::new())
    }

    pub(super) fn read_credential_unless_cancelled(
        self,
        stop: &CancellationToken,
    ) -> Result<CredentialedRead<'a, P>, ExecutionError> {
        let mut state = self.host.lock()?;
        let version = self.admitted.frozen().binding().connection;
        let secret = self.admitted.while_ready(|| {
            // 等待会话锁期间，桌面所有者可能已经开始关闭。
            if stop.is_cancelled() {
                return Err(ExecutionError::Revoked);
            }
            state.read_credential(version)
        })??;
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

pub(super) struct CredentialedRead<'a, P = SyntheticCredentials> {
    pending: PendingRead<'a, P>,
    secret: Arc<Secret>,
}

impl<P: CredentialProvider> CredentialedRead<'_, P> {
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
        let (request, result) = self.run_with(cancellation, adapter, |_| Ok(()))?;
        result.map_err(|()| ExecutionError::DriverFailure)?;
        Ok(request)
    }

    pub(super) fn execute_projected<T>(
        self,
        adapter: impl FnOnce(&FrozenReadScope, &SyntheticConfig, &[u8], &CancellationToken) -> T,
    ) -> Result<T, ExecutionError> {
        self.execute_projected_with(|_, scope, config, secret, cancellation| {
            adapter(scope, config, secret, cancellation)
        })
    }

    pub(super) fn execute_projected_with<T>(
        self,
        adapter: impl FnOnce(
            &Request,
            &FrozenReadScope,
            &SyntheticConfig,
            &[u8],
            &CancellationToken,
        ) -> T,
    ) -> Result<T, ExecutionError> {
        self.execute_projected_cancellable(CancellationToken::new(), adapter)
    }

    pub(super) fn execute_projected_cancellable<T>(
        self,
        cancellation: CancellationToken,
        adapter: impl FnOnce(
            &Request,
            &FrozenReadScope,
            &SyntheticConfig,
            &[u8],
            &CancellationToken,
        ) -> T,
    ) -> Result<T, ExecutionError> {
        let (_, result) = self.run_with(cancellation, adapter, |pending| {
            // 在仍持有在途登记时复核，丢弃预算耗尽、撤销或轮换后的结果。
            let state = pending.host.lock()?;
            let version = pending.admitted.frozen().binding().connection;
            pending
                .admitted
                .while_ready(|| state.entries(version.id, Some(version)).map(|_| ()))?
        })?;
        Ok(result)
    }

    fn run_with<T>(
        self,
        cancellation: CancellationToken,
        adapter: impl FnOnce(
            &Request,
            &FrozenReadScope,
            &SyntheticConfig,
            &[u8],
            &CancellationToken,
        ) -> T,
        complete: impl FnOnce(&PendingRead<'_, P>) -> Result<(), ExecutionError>,
    ) -> Result<(Request, T), ExecutionError> {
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
        let result = adapter(
            &request,
            pending.admitted.frozen(),
            &config,
            &secret.0,
            &cancellation,
        );
        drop(secret);
        complete(&pending)?;
        Ok((request, result))
    }
}

struct InFlight<'a, P> {
    host: &'a HostExecution<P>,
    request_id: String,
}

impl<P> Drop for InFlight<'_, P> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.host.state.lock() {
            state.in_flight.remove(&self.request_id);
        }
    }
}

#[cfg(test)]
mod tests;
