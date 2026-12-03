use rusqlite::TransactionBehavior;

use super::{mcp_asset_scope, server_identity::new_asset_instance_id, Database};
use crate::{error::AppError, models::server_import::ImportServerRow};

impl Database {
    #[cfg(test)]
    pub fn insert_imported_server(
        &self,
        row: &ImportServerRow,
        auth: &str,
        policy: &str,
    ) -> Result<i64, AppError> {
        self.insert_imported_server_with_credential(row, auth, policy, |_| Ok(()), |_| {})
    }

    pub(crate) fn insert_imported_server_with_credential(
        &self,
        row: &ImportServerRow,
        auth: &str,
        policy: &str,
        save: impl FnOnce(i64) -> Result<(), AppError>,
        cleanup: impl FnOnce(i64),
    ) -> Result<i64, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| AppError::Custom("服务器数据库忙，请重试".into()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO servers (alias,hostname,port,username,auth_type,tags,`group`,ai_policy,os_type,protocol,asset_instance_id) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            rusqlite::params![row.alias, row.hostname, row.port, row.username, auth, serde_json::to_string(&row.tags)?, row.group, policy, row.os_type, row.protocol, new_asset_instance_id()],
        )?;
        let id = tx.last_insert_rowid();
        // 保存失败时提交同事务内的删除，保留已分配的 ID，避免残留凭据关联到后续导入。
        if let Err(error) = save(id) {
            cleanup(id);
            tx.execute("DELETE FROM servers WHERE id = ?1", [id])?;
            tx.commit()?;
            return Err(error);
        }
        let published = (|| {
            if row.protocol == "ssh" {
                mcp_asset_scope::invalidate_server_identities(&tx, &[id])?;
            }
            // 保持写锁直到失败分支清理完成，其他签发事务只看到已发布资产。
            tx.execute_batch("COMMIT")?;
            Ok(())
        })();
        if let Err(error) = published {
            cleanup(id);
            return Err(error);
        }
        Ok(id)
    }
}
