use rusqlite::TransactionBehavior;

use super::{mcp_asset_scope, Database};
use crate::{error::AppError, models::server_import::ImportServerRow};

impl Database {
    pub fn insert_imported_server(
        &self,
        row: &ImportServerRow,
        auth: &str,
        policy: &str,
    ) -> Result<i64, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| AppError::Custom("服务器数据库忙，请重试".into()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO servers (alias,hostname,port,username,auth_type,tags,`group`,ai_policy,os_type,protocol) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            rusqlite::params![row.alias, row.hostname, row.port, row.username, auth, serde_json::to_string(&row.tags)?, row.group, policy, row.os_type, row.protocol],
        )?;
        let id = tx.last_insert_rowid();
        if row.protocol == "ssh" {
            mcp_asset_scope::invalidate_server_identities(&tx, &[id])?;
        }
        tx.commit()?;
        Ok(id)
    }
}
