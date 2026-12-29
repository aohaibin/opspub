//! 数据库 Agent 宿主审计模型。DAO 只接收固定类型的字段，独立于生产 AuditService。

use std::{path::Path, time::Instant};

use thiserror::Error;

use crate::{
    database_agent_protocol::RequestId, models::ResourceCategory,
    services::database_connection_ref::ReadOperation,
};

use super::host_handoff::RequestCorrelation;

mod sqlite;
use sqlite::SqliteAuditDao;
#[cfg(all(
    feature = "mqtt-observation",
    any(windows, target_os = "linux", target_os = "macos")
))]
pub(crate) mod mqtt;

/// 由可信宿主提供。主体使用内部数字标识，拒绝发生在解析前时可缺省相应字段。
pub(crate) struct AuditFields {
    pub(crate) subject_id: Option<i64>,
    pub(crate) connection_id: Option<i64>,
    pub(crate) resource_type: Option<ResourceCategory>,
    pub(crate) action: Option<ReadOperation>,
}

pub(crate) struct AuditAttempt {
    request_id: RequestId,
    session_generation: Option<u64>,
    fields: AuditFields,
}

impl AuditAttempt {
    pub(crate) fn bound(correlation: RequestCorrelation, fields: AuditFields) -> Self {
        Self {
            request_id: correlation.request_id,
            session_generation: Some(correlation.session.generation),
            fields,
        }
    }

    pub(crate) fn before_session(request_id: RequestId, fields: AuditFields) -> Self {
        Self {
            request_id,
            session_generation: None,
            fields,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureCategory {
    Denied,
    AuthenticationFailed,
    ConfigurationInvalidated,
    Cancelled,
    ConnectTimeout,
    OperationTimeout,
    DriverFailure,
    AgentCrashed,
    ProtocolFailure,
    Revoked,
}

impl FailureCategory {
    fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::AuthenticationFailed => "authentication_failed",
            Self::ConfigurationInvalidated => "configuration_invalidated",
            Self::Cancelled => "cancelled",
            Self::ConnectTimeout => "connect_timeout",
            Self::OperationTimeout => "operation_timeout",
            Self::DriverFailure => "driver_failure",
            Self::AgentCrashed => "agent_crashed",
            Self::ProtocolFailure => "protocol_failure",
            Self::Revoked => "revoked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CleanupStatus {
    NotRequired,
    Pending,
    Confirmed,
}

impl CleanupStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
        }
    }
}

/// 调用方在宿主执行边界将底层故障归类。结果数据仅用于本次交付。
pub(crate) struct Completion<T> {
    pub(crate) result: Result<T, FailureCategory>,
    pub(crate) cleanup: CleanupStatus,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum AuditError {
    #[error("宿主请求审计不可用")]
    Unavailable,
    #[error("宿主请求审计入口已关闭")]
    Closed,
    #[error("宿主请求已有审计记录")]
    DuplicateRequest,
    #[error("宿主请求缺少执行所需的审计字段")]
    IncompleteAttempt,
    #[error("宿主请求没有可确认的清理状态")]
    CleanupNotPending,
    #[error("宿主请求结束：{0:?}")]
    Operation(FailureCategory),
}

#[derive(Clone, Copy)]
enum Success {
    Executed,
    #[cfg(feature = "mqtt-observation")]
    Collected,
}

impl Success {
    fn as_str(self) -> &'static str {
        match self {
            Self::Executed => "success",
            #[cfg(feature = "mqtt-observation")]
            Self::Collected => "collected",
        }
    }
}

#[derive(Clone, Copy)]
struct Terminal {
    result: Result<Success, FailureCategory>,
    elapsed_ms: i64,
    cleanup: CleanupStatus,
}

/// 合成入口由单个所有者串行调用，使审计故障、执行准入和结果交付有确定顺序。
pub(crate) struct HostAudit {
    dao: SqliteAuditDao,
    open: bool,
    unwritten_terminal: Option<(RequestId, Terminal)>,
}

impl HostAudit {
    #[cfg(test)]
    pub(super) fn connection_for_test(&self) -> &rusqlite::Connection {
        self.dao.connection()
    }

    /// 打开隔离库，先调和上次运行的未结记录，再开启执行入口。
    pub(crate) fn open(path: &Path) -> Result<Self, AuditError> {
        Self::from_dao(SqliteAuditDao::open(path)?)
    }

    pub(crate) fn open_in_memory() -> Result<Self, AuditError> {
        Self::from_dao(SqliteAuditDao::open_in_memory()?)
    }

    fn from_dao(dao: SqliteAuditDao) -> Result<Self, AuditError> {
        let mut audit = Self {
            dao,
            open: false,
            unwritten_terminal: None,
        };
        audit.recover()?;
        Ok(audit)
    }

    pub(crate) fn execute<T>(
        &mut self,
        attempt: AuditAttempt,
        execute: impl FnOnce() -> Completion<T>,
    ) -> Result<T, AuditError> {
        if !self.open {
            return Err(AuditError::Closed);
        }
        let fields = &attempt.fields;
        if attempt.session_generation.is_none()
            || fields.subject_id.is_none()
            || fields.connection_id.is_none()
            || fields.resource_type.is_none()
            || fields.action.is_none()
        {
            return Err(AuditError::IncompleteAttempt);
        }

        let started_at = self.begin(&attempt)?;
        let completion = execute();
        let category = completion
            .result
            .as_ref()
            .map(|_| Success::Executed)
            .map_err(|error| *error);
        self.end(attempt.request_id, started_at, category, completion.cleanup)?;
        completion.result.map_err(AuditError::Operation)
    }

    pub(crate) fn record_denial(&mut self, attempt: AuditAttempt) -> Result<(), AuditError> {
        self.record_rejection(attempt, FailureCategory::Denied)
    }

    pub(super) fn record_rejection(
        &mut self,
        attempt: AuditAttempt,
        category: FailureCategory,
    ) -> Result<(), AuditError> {
        let started_at = self.begin(&attempt)?;
        self.end(
            attempt.request_id,
            started_at,
            Err(category),
            CleanupStatus::NotRequired,
        )
    }

    fn begin(&mut self, attempt: &AuditAttempt) -> Result<Instant, AuditError> {
        if !self.open {
            return Err(AuditError::Closed);
        }
        let started_at = Instant::now();
        // 先锁闭，首写报错或执行回调异常退出时，入口仍处于关闭状态。
        self.open = false;
        if !self.dao.insert_attempt(attempt)? {
            self.open = true;
            return Err(AuditError::DuplicateRequest);
        }
        Ok(started_at)
    }

    fn end(
        &mut self,
        request_id: RequestId,
        started_at: Instant,
        result: Result<Success, FailureCategory>,
        cleanup: CleanupStatus,
    ) -> Result<(), AuditError> {
        let terminal = Terminal {
            result,
            elapsed_ms: started_at.elapsed().as_millis().min(i64::MAX as u128) as i64,
            cleanup,
        };
        // 补写只保留固定终态字段。调用结果从未进入恢复状态。
        self.unwritten_terminal = Some((request_id, terminal));
        if !self.dao.finish(request_id, terminal)? {
            return Err(AuditError::Unavailable);
        }
        self.unwritten_terminal = None;
        self.open = true;
        Ok(())
    }

    /// 同一进程优先补写已知终因。重启后的孤立 attempt 只能确认为中断。
    pub(crate) fn recover(&mut self) -> Result<(), AuditError> {
        self.open = false;
        if let Some((request_id, terminal)) = self.unwritten_terminal {
            self.dao.finish(request_id, terminal)?;
            self.unwritten_terminal = None;
        }
        self.dao.interrupt_unfinished()?;
        self.open = true;
        Ok(())
    }

    pub(crate) fn pending_cleanup(&mut self) -> Result<Vec<RequestId>, AuditError> {
        self.dao
            .pending_cleanup()
            .inspect_err(|_| self.open = false)
    }

    /// 仅由确认回收的宿主调用，经过恢复后仍可按原请求 ID 重试。
    pub(crate) fn confirm_cleanup(&mut self, request_id: RequestId) -> Result<(), AuditError> {
        match self.dao.confirm_cleanup(request_id) {
            Ok(true) => Ok(()),
            Ok(false) => Err(AuditError::CleanupNotPending),
            Err(error) => {
                self.open = false;
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests;
