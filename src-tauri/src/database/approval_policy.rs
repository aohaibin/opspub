use rusqlite::{OptionalExtension, TransactionBehavior};

use super::Database;
use crate::error::AppError;

impl Database {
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
