use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::Database;
use crate::error::AppError;

pub(super) mod restore;

pub(crate) const APPROVAL_MODE_KEY: &str = "security.approvalMode";
pub(crate) const GATE_POLICY_KEY: &str = "security.gatePolicy";
pub(crate) const APPROVAL_REVISION_KEY: &str = "security.approvalRevision";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ApprovalRows {
    pub mode: Option<String>,
    pub gate: Option<String>,
    pub revision: Option<String>,
}

pub(crate) struct PolicyUpdate {
    pub mode: &'static str,
    pub gate: String,
    pub revision: String,
    pub actor: String,
    pub summary: String,
}

pub(super) fn read_rows(conn: &Connection) -> Result<ApprovalRows, AppError> {
    Ok(conn.query_row(
        "SELECT (SELECT value FROM app_config WHERE key=?1 AND deleted_at IS NULL),
                (SELECT value FROM app_config WHERE key=?2 AND deleted_at IS NULL),
                (SELECT value FROM app_config WHERE key=?3 AND deleted_at IS NULL)",
        [APPROVAL_MODE_KEY, GATE_POLICY_KEY, APPROVAL_REVISION_KEY],
        |row| {
            Ok(ApprovalRows {
                mode: row.get(0)?,
                gate: row.get(1)?,
                revision: row.get(2)?,
            })
        },
    )?)
}

fn record_change(
    conn: &Connection,
    request: &str,
    actor: &str,
    command: &str,
    result: &str,
) -> Result<(), AppError> {
    // 专用事件带后端生成的关联编号；通用 add_audit_log 不能写入这两个关联列。
    let written = conn.execute(
        "INSERT INTO audit_logs(server_alias, command, user, result, task_id, event_type)
         VALUES ('OpsPub',?1,?2,?3,?4,'approval_policy_change')",
        params![command, actor, result, request],
    )?;
    let present: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_logs WHERE id=last_insert_rowid()
            AND server_alias='OpsPub' AND command=?1 AND user=?2 AND result=?3
            AND task_id=?4 AND event_type='approval_policy_change')",
        params![command, actor, result, request],
        |row| row.get(0),
    )?;
    if written != 1 || !present {
        return Err(AppError::Custom("审批策略审计未写入".into()));
    }
    Ok(())
}

fn write_change(conn: &Connection, update: PolicyUpdate) -> Result<(), AppError> {
    for (key, value) in [
        (APPROVAL_MODE_KEY, update.mode),
        (GATE_POLICY_KEY, &update.gate),
        (APPROVAL_REVISION_KEY, &update.revision),
    ] {
        if conn.execute(
            "INSERT INTO app_config(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, deleted_at=NULL,
                 updated_at=datetime('now','localtime')",
            [key, value],
        )? != 1
        {
            return Err(AppError::Custom("审批策略写入不完整".into()));
        }
    }
    record_change(
        conn,
        &update.revision,
        &update.actor,
        &update.summary,
        "success",
    )?;
    let saved = read_rows(conn)?;
    if saved.mode.as_deref() != Some(update.mode)
        || saved.gate.as_ref() != Some(&update.gate)
        || saved.revision.as_ref() != Some(&update.revision)
    {
        return Err(AppError::Custom("审批策略回读不一致".into()));
    }
    Ok(())
}

impl Database {
    pub(crate) fn approval_rows(&self) -> Result<ApprovalRows, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        read_rows(&conn)
    }

    /// 在拿到写锁后才消费一次性许可。闭包不得等待系统对话框或再次获取数据库锁。
    pub(crate) fn commit_approval_change<E: From<AppError>>(
        &self,
        prepare: impl FnOnce(ApprovalRows) -> Result<PolicyUpdate, E>,
    ) -> Result<(), E> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(AppError::from)?;
        let update = prepare(read_rows(&tx)?)?;
        write_change(&tx, update)?;
        tx.commit().map_err(AppError::from)?;
        Ok(())
    }

    pub(crate) fn record_policy_failure(&self, request: &str, code: &str) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        record_change(&conn, request, "unverified", "审批策略变更未生效", code)
    }

    /// 两个键必须来自同一快照。仅未设置可使用默认值，读取或类型错误均向上传递。
    pub(crate) fn read_approval_config(
        &self,
        mode_key: &str,
        gate_key: &str,
    ) -> Result<(Option<String>, Option<String>), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        Ok(conn.query_row(
            "SELECT (SELECT value FROM app_config WHERE key = ?1 AND deleted_at IS NULL),
                    (SELECT value FROM app_config WHERE key = ?2 AND deleted_at IS NULL)",
            [mode_key, gate_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    /// 合并与写入共用写事务，防止通用配置编辑覆盖并发更新的审批偏好。
    pub(crate) fn update_gate_config(
        &self,
        key: &str,
        merge: impl FnOnce(Option<&str>) -> Result<String, AppError>,
    ) -> Result<(), AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<String> = tx
            .query_row(
                "SELECT value FROM app_config WHERE key = ?1 AND deleted_at IS NULL",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        let value = merge(current.as_deref())?;
        tx.execute(
            "INSERT INTO app_config (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value,
               deleted_at = NULL, updated_at = datetime('now', 'localtime')",
            [key, &value],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(db: &Database) -> Result<(), AppError> {
        db.commit_approval_change::<AppError>(|_| {
            Ok(PolicyUpdate {
                mode: "dual",
                gate: r#"{"productionDoubleApproval":true}"#.into(),
                revision: "test-revision".into(),
                actor: "synthetic".into(),
                summary: "synthetic".into(),
            })
        })
    }

    #[test]
    fn policy_commit_links_audit_to_revision() -> Result<(), AppError> {
        let db = Database::init(":memory:")?;
        write_fixture(&db)?;
        let row: (String, String) = db
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?
            .query_row("SELECT task_id,event_type FROM audit_logs", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        assert_eq!(row.0, "test-revision");
        assert_eq!(row.1, "approval_policy_change");
        Ok(())
    }

    #[test]
    fn policy_write_and_audit_roll_back_as_one_unit() -> Result<(), AppError> {
        for trigger in [
            "BEFORE INSERT ON audit_logs BEGIN SELECT RAISE(IGNORE); END",
            "BEFORE INSERT ON audit_logs BEGIN SELECT RAISE(ABORT,'failure'); END",
            "AFTER INSERT ON audit_logs BEGIN DELETE FROM audit_logs WHERE id=NEW.id; END",
            "BEFORE INSERT ON app_config WHEN NEW.key='security.approvalRevision' BEGIN SELECT RAISE(IGNORE); END",
            "AFTER INSERT ON audit_logs BEGIN UPDATE app_config SET value='invalid' WHERE key='security.approvalMode'; END"
        ] {
            let db=Database::init(":memory:")?;
            db.set_config(APPROVAL_MODE_KEY,"single")?;
            db.set_config(GATE_POLICY_KEY,"{}")?;
            let before=db.approval_rows()?;
            db.conn.lock().map_err(|e|AppError::Custom(e.to_string()))?
                .execute_batch(&format!("CREATE TEMP TRIGGER synthetic {trigger}"))?;
            assert!(write_fixture(&db).is_err());
            assert_eq!(db.approval_rows()?,before);
            assert!(db.get_audit_logs(1)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn unreadable_approval_policy_is_not_a_missing_value() -> Result<(), AppError> {
        let db = Database::init(":memory:")?;
        db.conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?
            .execute(
                "INSERT INTO app_config(key, value) VALUES (?1, ?2)",
                rusqlite::params!["gate", vec![255_u8]],
            )?;
        assert!(db.read_approval_config("mode", "gate").is_err());
        assert!(db.update_gate_config("gate", |_| Ok("{}".into())).is_err());
        assert!(db.read_approval_config("mode", "gate").is_err());
        Ok(())
    }
}
