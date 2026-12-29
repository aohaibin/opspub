//! MQTT 采集沿用独占宿主审计库的首写、故障锁闭和中断恢复。
//! 这里的同步落库由宿主持有，不能在有硬截止要求的协议 future 中调用。

use super::{
    AuditAttempt, AuditError, AuditFields, CleanupStatus, FailureCategory, HostAudit,
    ReadOperation, RequestId, ResourceCategory, Success,
};
use std::{path::Path, sync::Arc, time::Instant};
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;

/// 只允许独占文件库生成准入证明，内存库不能提供重启恢复。
pub(crate) struct Journal(HostAudit);

pub(crate) struct Pending<'a> {
    audit: &'a mut HostAudit,
    request: RequestId,
    admission: Arc<Uuid>,
    start: Instant,
    _owner: DropGuard,
}

pub(crate) struct Permit {
    admission: Arc<Uuid>,
    subject: i64,
    connection: i64,
    action: ReadOperation,
    lost: CancellationToken,
}

pub(crate) struct Receipt {
    admission: Arc<Uuid>,
    collection: Result<(), FailureCategory>,
}

impl Journal {
    pub(crate) fn open(path: &Path) -> Result<Self, AuditError> {
        if !path.is_absolute() {
            return Err(AuditError::Unavailable);
        }
        Ok(Self(HostAudit::open(path)?))
    }

    pub(crate) fn begin(
        &mut self,
        id: Uuid,
        subject: i64,
        connection: i64,
        action: ReadOperation,
    ) -> Result<(Pending<'_>, Permit), AuditError> {
        if subject <= 0
            || connection <= 0
            || !matches!(
                action,
                ReadOperation::TestConnection | ReadOperation::InspectObject
            )
        {
            return Err(AuditError::IncompleteAttempt);
        }
        if !self.0.pending_cleanup()?.is_empty() {
            return Err(AuditError::Closed);
        }
        let request =
            RequestId::try_from(id.to_string()).map_err(|_| AuditError::IncompleteAttempt)?;
        let start = self.0.begin(&AuditAttempt::before_session(
            request,
            AuditFields {
                subject_id: Some(subject),
                connection_id: Some(connection),
                resource_type: Some(ResourceCategory::MessageQueue),
                action: Some(action),
            },
        ))?;
        // 首写已持久化。宿主失去所有权会撤销协议；Drop 本身不等待 SQLite。
        let lost = CancellationToken::new();
        // 不同文件库可出现相同请求 ID。只接受同一次首写产生的终态回执。
        let admission = Arc::new(id);
        Ok((
            Pending {
                audit: &mut self.0,
                request,
                admission: Arc::clone(&admission),
                start,
                _owner: lost.clone().drop_guard(),
            },
            Permit {
                admission,
                subject,
                connection,
                action,
                lost,
            },
        ))
    }

    pub(crate) fn recover(&mut self) -> Result<Vec<RequestId>, AuditError> {
        self.0.recover()?;
        self.0.pending_cleanup()
    }

    pub(crate) fn confirm_cleanup(&mut self, id: RequestId) -> Result<(), AuditError> {
        self.0.confirm_cleanup(id)
    }
}

impl Pending<'_> {
    /// 此终态只描述采集是否完成。即使后续交付授权被撤销，也没有交付成功的含义。
    pub(crate) fn finish(self, result: Result<(), FailureCategory>) -> Result<Receipt, AuditError> {
        self.audit.end(
            self.request,
            self.start,
            result.map(|_| Success::Collected),
            CleanupStatus::Confirmed,
        )?;
        Ok(Receipt {
            admission: self.admission,
            collection: result,
        })
    }
}

impl Permit {
    pub(crate) fn allows(
        &self,
        id: Uuid,
        subject: i64,
        connection: i64,
        action: ReadOperation,
    ) -> bool {
        *self.admission == id
            && self.subject == subject
            && self.connection == connection
            && self.action == action
            && !self.lost.is_cancelled()
    }

    pub(crate) async fn closed(&self) {
        self.lost.cancelled().await;
    }
}

impl Receipt {
    pub(crate) fn matches(&self, permit: &Permit, collection: Result<(), FailureCategory>) -> bool {
        Arc::ptr_eq(&self.admission, &permit.admission) && self.collection == collection
    }
}
