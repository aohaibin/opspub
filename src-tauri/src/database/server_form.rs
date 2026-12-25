use super::{
    mcp_asset_scope,
    server_identity::{
        commit_ssh_binding, new_asset_instance_id, read_ssh_route_in_transaction, CommitSshBinding,
        SshRouteRead,
    },
    Database,
};
use crate::{error::AppError, models::server_form::ServerFormRequest};
use rusqlite::TransactionBehavior;
use std::cell::Cell;

impl Database {
    /// 资产与连接选项在同一事务写入；凭据保存失败时不留下半条服务器记录。
    pub fn save_server_form(
        &self,
        input: &ServerFormRequest,
        fingerprint: &str,
        verified: bool,
        persist_credential: impl FnOnce(i64) -> Result<(), AppError>,
    ) -> Result<i64, AppError> {
        self.save_server_form_with_commit(input, fingerprint, verified, |id, _, commit| {
            persist_credential(id)?;
            commit(None)
        })
    }

    pub(crate) fn save_server_form_with_commit(
        &self,
        input: &ServerFormRequest,
        fingerprint: &str,
        verified: bool,
        persist_credential: impl FnOnce(
            i64,
            Option<SshRouteRead>,
            CommitSshBinding<'_>,
        ) -> Result<(), AppError>,
    ) -> Result<i64, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let duplicate: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM servers WHERE lower(alias)=lower(?1) AND id != ?2)",
            rusqlite::params![input.alias, input.id.unwrap_or(0)],
            |r| r.get(0),
        )?;
        if duplicate {
            return Err(AppError::InvalidInput(
                "此别名已存在，请使用其他别名".into(),
            ));
        }
        let id = if let Some(id) = input.id {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM servers WHERE id=?1)",
                [id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(AppError::NotFound("服务器不存在".into()));
            }
            id
        } else {
            tx.execute("INSERT INTO servers(alias,hostname,port,username,auth_type,tags,`group`,ai_policy,os_type,asset_instance_id) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                rusqlite::params![input.alias,input.hostname,input.port,input.username,input.auth_type,input.tags,input.group,input.ai_policy,input.os_type,new_asset_instance_id()])?;
            tx.last_insert_rowid()
        };
        let connection_options = serde_json::to_string(&input.connection_options)?;
        let update = || {
            tx.execute("UPDATE servers SET alias=?1,hostname=?2,port=?3,username=?4,auth_type=?5,tags=?6,`group`=?7,ai_policy=?8,os_type=?9,allow_sudo=?10,use_local_proxy=?11,bastion_id=?12,ai_username=?13,protocol=?14,connection_options=?15,host_key_fingerprint=?16,
            last_connection_status=CASE WHEN ?18 THEN 'verified' WHEN ?16='' OR username!=?4 OR auth_type!=?5 THEN 'unknown' ELSE last_connection_status END,
            last_connection_message=CASE WHEN ?18 THEN 'SSH 连接验证成功' WHEN ?16='' OR username!=?4 OR auth_type!=?5 THEN '' ELSE last_connection_message END,
            last_connected_at=CASE WHEN ?18 THEN datetime('now','localtime') WHEN ?16='' THEN NULL ELSE last_connected_at END,
            arch=?19,updated_at=datetime('now','localtime') WHERE id=?17",
            rusqlite::params![input.alias,input.hostname,input.port,input.username,input.auth_type,input.tags,input.group,input.ai_policy,input.os_type,input.allow_sudo,input.use_local_proxy,input.bastion_id,input.ai_username,input.protocol,connection_options,fingerprint,id,verified,input.arch])
        };
        if input.id.is_some() {
            mcp_asset_scope::update_server_identity(&tx, id, update)?;
        } else {
            update()?;
            if input.protocol == "ssh" {
                mcp_asset_scope::invalidate_server_identities(&tx, &[id])?;
            }
        }
        let route = if input.protocol == "ssh" {
            Some(read_ssh_route_in_transaction(&tx, id, None)?)
        } else {
            None
        };
        let committed = Cell::new(false);
        let commit = Box::new(|generation| {
            commit_ssh_binding(tx, id, generation)?;
            committed.set(true);
            Ok(())
        });
        persist_credential(id, route, commit)?;
        if !committed.get() {
            return Err(AppError::Custom("服务器保存事务未提交".into()));
        }
        Ok(id)
    }
}
