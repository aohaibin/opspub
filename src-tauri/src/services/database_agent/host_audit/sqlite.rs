use std::path::{self, Path};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

use super::{AuditAttempt, AuditError, RequestId, ResourceCategory, Terminal};
use crate::services::database_connection_ref::ReadOperation;

/// 隔离适配器只绑定数字、宿主请求 ID 和枚举常量。SQLite 错误统一收敛为固定类别。
pub(super) struct SqliteAuditDao {
    connection: Connection,
}

impl SqliteAuditDao {
    pub(super) fn open(path: &Path) -> Result<Self, AuditError> {
        // SQLite URI 的 cache 参数可覆盖打开标志。传入绝对文件路径避免 URI 解析。
        let absolute_path = path::absolute(path).map_err(|_| AuditError::Unavailable)?;
        let connection = Connection::open_with_flags(absolute_path, private_cache_flags())
            .map_err(|_| AuditError::Unavailable)?;
        Self::initialize(connection)
    }

    pub(super) fn open_in_memory() -> Result<Self, AuditError> {
        let connection = Connection::open_in_memory_with_flags(private_cache_flags())
            .map_err(|_| AuditError::Unavailable)?;
        Self::initialize(connection)
    }

    fn initialize(connection: Connection) -> Result<Self, AuditError> {
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(|_| AuditError::Unavailable)?;
        // 持有隔离库的写锁直到连接关闭，避免第二个恢复者把活跃请求标记为中断。
        connection
            .pragma_update(None, "locking_mode", "EXCLUSIVE")
            .map_err(|_| AuditError::Unavailable)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS host_audit_attempt (
                    request_id TEXT PRIMARY KEY NOT NULL,
                    subject_id INTEGER CHECK (subject_id > 0),
                    connection_id INTEGER CHECK (connection_id > 0),
                    resource_type TEXT,
                    action TEXT,
                    session_generation INTEGER CHECK (session_generation > 0),
                    elapsed_ms INTEGER CHECK (elapsed_ms >= 0),
                    result_category TEXT,
                    cleanup_status TEXT CHECK (cleanup_status IN ('not_required', 'pending', 'confirmed')),
                    CHECK ((result_category IS NULL) = (cleanup_status IS NULL)),
                    CHECK ((elapsed_ms IS NULL) =
                        (result_category IS NULL OR result_category = 'interrupted'))
                ) STRICT;",
            )
            .map_err(|_| AuditError::Unavailable)?;
        Ok(Self { connection })
    }

    pub(super) fn insert_attempt(&self, attempt: &AuditAttempt) -> Result<bool, AuditError> {
        let request_id = String::from(attempt.request_id);
        let fields = &attempt.fields;
        let changed = self
            .connection
            .execute(
                "INSERT INTO host_audit_attempt
                    (request_id, subject_id, connection_id, resource_type, action, session_generation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(request_id) DO NOTHING",
                params![
                    request_id,
                    fields.subject_id,
                    fields.connection_id,
                    fields.resource_type.map(resource_type),
                    fields.action.map(action),
                    attempt.session_generation,
                ],
            )
            .map_err(|_| AuditError::Unavailable)?;
        if changed == 1 {
            return Ok(true);
        }
        self.terminal_exists(&request_id)?
            .map(|_| false)
            .ok_or(AuditError::Unavailable)
    }

    /// 重复终态保留首次写入的结果和耗时。返回值区分本次写入与既存终态。
    pub(super) fn finish(
        &self,
        request_id: RequestId,
        terminal: Terminal,
    ) -> Result<bool, AuditError> {
        let request_id = String::from(request_id);
        let changed = self
            .connection
            .execute(
                "UPDATE host_audit_attempt
                 SET elapsed_ms = ?2, result_category = ?3, cleanup_status = ?4
                 WHERE request_id = ?1 AND result_category IS NULL",
                params![
                    request_id,
                    terminal.elapsed_ms,
                    terminal
                        .result
                        .map_or_else(super::FailureCategory::as_str, super::Success::as_str),
                    terminal.cleanup.as_str(),
                ],
            )
            .map_err(|_| AuditError::Unavailable)?;
        if changed == 1 {
            return Ok(true);
        }
        match self.terminal_exists(&request_id)? {
            Some(true) => Ok(false),
            _ => Err(AuditError::Unavailable),
        }
    }

    fn terminal_exists(&self, request_id: &str) -> Result<Option<bool>, AuditError> {
        self.connection
            .query_row(
                "SELECT result_category IS NOT NULL FROM host_audit_attempt WHERE request_id = ?1",
                [request_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| AuditError::Unavailable)
    }

    pub(super) fn interrupt_unfinished(&self) -> Result<(), AuditError> {
        self.connection
            .execute(
                "UPDATE host_audit_attempt
                 SET result_category = 'interrupted', cleanup_status = 'pending'
                 WHERE result_category IS NULL",
                [],
            )
            .map_err(|_| AuditError::Unavailable)?;
        let unfinished: bool = self
            .connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM host_audit_attempt WHERE result_category IS NULL)",
                [],
                |row| row.get(0),
            )
            .map_err(|_| AuditError::Unavailable)?;
        if unfinished {
            return Err(AuditError::Unavailable);
        }
        Ok(())
    }

    pub(super) fn pending_cleanup(&self) -> Result<Vec<RequestId>, AuditError> {
        let mut stmt = self
            .connection
            .prepare("SELECT request_id FROM host_audit_attempt WHERE cleanup_status = 'pending'")
            .map_err(|_| AuditError::Unavailable)?;
        let mut rows = stmt.query([]).map_err(|_| AuditError::Unavailable)?;
        let mut requests = Vec::new();
        while let Some(row) = rows.next().map_err(|_| AuditError::Unavailable)? {
            let raw_id = row
                .get::<_, String>(0)
                .map_err(|_| AuditError::Unavailable)?;
            requests.push(RequestId::try_from(raw_id).map_err(|_| AuditError::Unavailable)?);
        }
        Ok(requests)
    }

    pub(super) fn confirm_cleanup(&self, request_id: RequestId) -> Result<bool, AuditError> {
        let request_id = String::from(request_id);
        self.connection
            .execute(
                "UPDATE host_audit_attempt SET cleanup_status = 'confirmed'
                 WHERE request_id = ?1 AND cleanup_status = 'pending'",
                [&request_id],
            )
            .map_err(|_| AuditError::Unavailable)?;
        self.connection
            .query_row(
                "SELECT cleanup_status IS 'confirmed' FROM host_audit_attempt WHERE request_id = ?1",
                [&request_id],
                |row| row.get(0),
            )
            .optional()
            .map(|status| status.unwrap_or(false))
            .map_err(|_| AuditError::Unavailable)
    }

    #[cfg(test)]
    pub(super) fn connection(&self) -> &Connection {
        &self.connection
    }
}

fn private_cache_flags() -> OpenFlags {
    // 共享页缓存中的连接可以共用文件锁，无法以排他锁区分两个所有者。
    OpenFlags::default() | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE
}

fn resource_type(category: ResourceCategory) -> &'static str {
    match category {
        ResourceCategory::Sql => "sql",
        ResourceCategory::KeyValue => "key-value",
        ResourceCategory::Document => "document",
        ResourceCategory::Search => "search",
        ResourceCategory::MessageQueue => "message-queue",
        ResourceCategory::ObjectStorage => "object-storage",
    }
}

fn action(operation: ReadOperation) -> &'static str {
    match operation {
        ReadOperation::TestConnection => "test_connection",
        ReadOperation::ListNamespaces => "list_namespaces",
        ReadOperation::ListObjects => "list_objects",
        ReadOperation::InspectObject => "inspect_object",
        ReadOperation::ReadRows => "read_rows",
    }
}
