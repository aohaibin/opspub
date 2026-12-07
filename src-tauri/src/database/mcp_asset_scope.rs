use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{Local, NaiveDateTime};
use ring::hmac;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;

use super::{map_mcp_token_row, placeholders, Database, MCP_TOKEN_COLUMNS};
use crate::{
    error::AppError,
    models::{
        server_form::ServerConnectionOptions, McpToken, McpTokenScopePreview, McpTokenScopeServer,
    },
};

pub(crate) const TOKEN_TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

pub(crate) enum McpAssetSelection<'a> {
    ServerIds(&'a [i64]),
    AllCurrentSsh,
}

impl McpAssetSelection<'_> {
    fn server_ids(&self, tx: &Transaction<'_>) -> Result<Vec<i64>, AppError> {
        match self {
            Self::ServerIds(ids) => {
                let mut ids = ids.to_vec();
                ids.sort_unstable();
                ids.dedup();
                Ok(ids)
            }
            Self::AllCurrentSsh => {
                let mut query = tx.prepare(
                    "SELECT id FROM servers WHERE protocol = 'ssh' AND id > 0 ORDER BY id",
                )?;
                let ids = query
                    .query_map([], |row| row.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(ids)
            }
        }
    }
}

pub(crate) struct McpTokenMetadata<'a> {
    pub(crate) name: &'a str,
    pub(crate) client: &'a str,
    /// 兼容旧界面与审计的展示文本。
    pub(crate) server_scope: &'a str,
    pub(crate) tool_scope: &'a str,
    pub(crate) expires_at: Option<&'a str>,
    pub(crate) token_hint: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum McpAssetScopeSource {
    LegacyV17Snapshot,
    Confirmed,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct McpAssetGrant {
    pub(crate) server_id: i64,
    pub(crate) generation: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct McpAssetScope {
    pub(crate) source: McpAssetScopeSource,
    pub(crate) grants: Vec<McpAssetGrant>,
}

impl Database {
    pub(crate) fn preview_mcp_token_scope(
        &self,
        selection: McpAssetSelection<'_>,
    ) -> Result<McpTokenScopePreview, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction()?;
        let ids = selection.server_ids(&tx)?;
        let members = read_scope_confirmation_members(&tx, &ids)?;
        let key = scope_confirmation_key(&tx)?;
        let bytes = scope_confirmation_bytes(&selection, &members)?;
        let scope_confirmation = URL_SAFE_NO_PAD.encode(hmac::sign(&key, &bytes));
        tx.commit()?;
        Ok(McpTokenScopePreview {
            scope_confirmation,
            servers: members.into_iter().map(|member| member.display).collect(),
        })
    }

    #[cfg(test)]
    pub(crate) fn add_confirmed_mcp_token(
        &self,
        token: McpTokenMetadata<'_>,
        selection: McpAssetSelection<'_>,
    ) -> Result<i64, AppError> {
        self.insert_mcp_token_with_scope(token, selection, None)
            .map(|(id, _)| id)
    }

    /// 在凭据保存前预留令牌 ID，并原子写入来源和资产代次。
    pub(crate) fn add_pending_mcp_token(
        &self,
        token: McpTokenMetadata<'_>,
        selection: McpAssetSelection<'_>,
        confirmation: &str,
    ) -> Result<(i64, usize), AppError> {
        self.insert_mcp_token_with_scope(token, selection, Some(confirmation))
    }

    fn insert_mcp_token_with_scope(
        &self,
        token: McpTokenMetadata<'_>,
        selection: McpAssetSelection<'_>,
        confirmation: Option<&str>,
    ) -> Result<(i64, usize), AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !expiry_is_current(token.expires_at) {
            return Err(AppError::InvalidInput("令牌有效期无效或已过期".into()));
        }

        let ids = selection.server_ids(&tx)?;
        let token_id = if let Some(confirmation) = confirmation {
            let members = verify_scope_confirmation(&tx, &selection, &ids, confirmation)?;
            let aliases = members
                .iter()
                .map(|member| member.display.alias.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let token_id = insert_mcp_token_metadata(
                &tx,
                McpTokenMetadata {
                    server_scope: &aliases,
                    ..token
                },
            )?;
            tx.execute(
                "UPDATE mcp_tokens SET status = 'pending' WHERE id = ?1",
                [token_id],
            )?;
            token_id
        } else {
            #[cfg(not(test))]
            return Err(scope_confirmation_changed());
            #[cfg(test)]
            {
                if ids.is_empty() {
                    return Err(empty_scope());
                }
                for &id in &ids {
                    if !has_resolved_ssh_route(&tx, id)? {
                        return Err(invalid_route());
                    }
                }
                insert_mcp_token_metadata(&tx, token)?
            }
        };
        tx.execute(
            "INSERT INTO mcp_token_asset_scopes (token_id, source) VALUES (?1, 'confirmed')",
            [token_id],
        )?;
        let asset_count = ids.len();
        for server_id in ids {
            // 既有未授权资产在首次确认时建立身份。异常孤儿成员不能恢复成有效授权。
            tx.execute(
                "INSERT INTO mcp_asset_identities (server_id, generation)
                 SELECT id, 1 FROM servers
                 WHERE id = ?1 AND id > 0 AND protocol = 'ssh'
                   AND NOT EXISTS (SELECT 1 FROM mcp_token_asset_grants WHERE server_id = ?1)
                 ON CONFLICT(server_id) DO NOTHING",
                [server_id],
            )?;
            let inserted = tx.execute(
                "INSERT INTO mcp_token_asset_grants (token_id, server_id, asset_generation)
                 SELECT ?1, asset.server_id, asset.generation
                 FROM mcp_asset_identities AS asset
                 JOIN servers AS server ON server.id = asset.server_id
                 WHERE server.id = ?2 AND server.id > 0 AND server.protocol = 'ssh'",
                params![token_id, server_id],
            )?;
            if inserted != 1 {
                return Err(AppError::InvalidInput(
                    "授权范围包含无效或非 SSH 服务器".into(),
                ));
            }
        }
        tx.commit()?;
        Ok((token_id, asset_count))
    }

    pub(crate) fn activate_pending_mcp_token(
        &self,
        id: i64,
        hint: &str,
        asset_count: usize,
    ) -> Result<McpToken, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE mcp_tokens SET status = 'active'
             WHERE id = ?1 AND token_hint = ?2 AND status = 'pending' AND revoked_at IS NULL",
            params![id, hint],
        )?;
        let token = if updated == 1 {
            read_http_authorization(&tx, id)?
                .filter(|(_, scope)| scope.grants.len() == asset_count)
                .map(|(token, _)| token)
        } else {
            None
        }
        .ok_or_else(|| {
            AppError::InvalidInput("签发期间令牌有效期或资产范围已失效，请重新选择".into())
        })?;
        tx.commit()?;
        Ok(token)
    }

    pub(crate) fn discard_pending_mcp_token(&self, id: i64, hint: &str) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        conn.execute(
            "DELETE FROM mcp_tokens WHERE id = ?1 AND token_hint = ?2 AND status = 'pending'",
            params![id, hint],
        )?;
        Ok(())
    }

    /// 认证返回的元数据和资产范围来自同一 SQLite 读事务。
    pub(crate) fn read_mcp_http_authorization(
        &self,
        id: i64,
    ) -> Result<Option<(McpToken, McpAssetScope)>, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction()?;
        let authorization = read_http_authorization(&tx, id)?;
        tx.commit()?;
        Ok(authorization)
    }

    /// 用于资产范围读取。返回已证空范围时，所有目标仍默认拒绝。
    #[allow(dead_code)] // 供后续资产授权调用方复用。
    pub(crate) fn read_mcp_asset_scope(
        &self,
        token_id: i64,
    ) -> Result<Option<McpAssetScope>, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction()?;
        let scope = read_scope(&tx, token_id, None)?;
        tx.commit()?;
        Ok(scope)
    }

    /// 供审批或任务的现有事务调用。判定与依赖该判定的写入应处于同一写事务。
    pub(crate) fn mcp_asset_allowed_in_transaction(
        tx: &Transaction<'_>,
        token_id: i64,
        server_id: i64,
    ) -> Result<bool, AppError> {
        Ok(
            read_scope(tx, token_id, Some(server_id))?
                .is_some_and(|scope| !scope.grants.is_empty()),
        )
    }

    pub(crate) fn mcp_approval_token_allows_target(
        &self,
        token_id: i64,
        server_id: i64,
    ) -> Result<bool, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|error| AppError::Custom(error.to_string()))?;
        let tx = conn.transaction()?;
        let allowed = Self::mcp_approval_token_allows_target_in_transaction(
            &tx, token_id, server_id,
        )?;
        tx.commit()?;
        Ok(allowed)
    }

    pub(super) fn mcp_approval_token_allows_target_in_transaction(
        tx: &Transaction<'_>,
        token_id: i64,
        server_id: i64,
    ) -> Result<bool, AppError> {
        if !Self::mcp_asset_allowed_in_transaction(tx, token_id, server_id)? {
            return Ok(false);
        }
        let tool_scope: String = tx.query_row(
            "SELECT tool_scope FROM mcp_tokens WHERE id=?1",
            [token_id],
            |row| row.get(0),
        )?;
        Ok(tool_scope.split(',').any(|tool| tool.trim() == "request_approval"))
    }
}

fn read_http_authorization(
    tx: &Transaction<'_>,
    id: i64,
) -> Result<Option<(McpToken, McpAssetScope)>, AppError> {
    let Some(scope) = read_scope(tx, id, None)? else {
        return Ok(None);
    };
    if scope.grants.is_empty() {
        return Ok(None);
    }
    let stored_count: usize = tx.query_row(
        "SELECT COUNT(*) FROM mcp_token_asset_grants WHERE token_id = ?1",
        [id],
        |row| row.get(0),
    )?;
    if scope.grants.len() != stored_count {
        return Ok(None);
    }
    let token = tx.query_row(
        &format!("SELECT {MCP_TOKEN_COLUMNS} FROM mcp_tokens WHERE id = ?1"),
        [id],
        map_mcp_token_row,
    )?;
    Ok(Some((token, scope)))
}

pub(super) fn insert_mcp_token_metadata(
    conn: &Connection,
    token: McpTokenMetadata<'_>,
) -> Result<i64, AppError> {
    conn.execute(
        "INSERT INTO mcp_tokens (name, client, server_scope, tool_scope, expires_at, token_hint)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            token.name,
            token.client,
            token.server_scope,
            token.tool_scope,
            token.expires_at,
            token.token_hint
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub(crate) fn expiry_is_current(expires_at: Option<&str>) -> bool {
    expires_at.map_or(true, |value| {
        NaiveDateTime::parse_from_str(value, TOKEN_TIME_FORMAT)
            .is_ok_and(|expiry| expiry > Local::now().naive_local())
    })
}

#[derive(Serialize)]
struct ScopeConfirmationMember {
    display: McpTokenScopeServer,
    route: Vec<ScopeConfirmationHop>,
}

#[derive(Serialize)]
struct ScopeConfirmationHop {
    id: i64,
    generation: Option<i64>,
    identity: ServerIdentity,
}

fn scope_confirmation_changed() -> AppError {
    AppError::InvalidInput("SSH 授权范围或连接身份已变化，请重新核对".into())
}

fn empty_scope() -> AppError {
    AppError::InvalidInput("请选择至少一台 SSH 服务器".into())
}

fn invalid_route() -> AppError {
    AppError::InvalidInput("授权范围包含无效的 SSH 服务器或无法解析的跳板机链".into())
}

fn read_scope_confirmation_members(
    tx: &Transaction<'_>,
    ids: &[i64],
) -> Result<Vec<ScopeConfirmationMember>, AppError> {
    if ids.is_empty() {
        return Err(empty_scope());
    }
    let mut aliases = tx.prepare_cached("SELECT alias FROM servers WHERE id = ?1")?;
    let mut generations =
        tx.prepare_cached("SELECT generation FROM mcp_asset_identities WHERE server_id = ?1")?;
    ids.iter()
        .map(|&id| {
            let ids = resolved_ssh_route(tx, id)?.ok_or_else(invalid_route)?;
            let mut route = Vec::with_capacity(ids.len());
            for hop in ids {
                let identity = server_identity(tx, hop)?.ok_or_else(invalid_route)?;
                let generation = generations.query_row([hop], |row| row.get(0)).optional()?;
                if generation.is_some_and(|value| value <= 0) {
                    return Err(invalid_route());
                }
                route.push(ScopeConfirmationHop {
                    id: hop,
                    generation,
                    identity,
                });
            }
            let root = &route.first().ok_or_else(invalid_route)?.identity;
            let display = McpTokenScopeServer {
                id,
                alias: aliases.query_row([id], |row| row.get(0))?,
                hostname: root.hostname.clone(),
                port: root.port,
                username: root.username.clone(),
            };
            Ok(ScopeConfirmationMember { display, route })
        })
        .collect()
}

fn scope_confirmation_bytes(
    selection: &McpAssetSelection<'_>,
    members: &[ScopeConfirmationMember],
) -> Result<Vec<u8>, AppError> {
    let all_current_ssh = matches!(selection, McpAssetSelection::AllCurrentSsh);
    Ok(serde_json::to_vec(&(all_current_ssh, members))?)
}

fn verify_scope_confirmation(
    tx: &Transaction<'_>,
    selection: &McpAssetSelection<'_>,
    ids: &[i64],
    confirmation: &str,
) -> Result<Vec<ScopeConfirmationMember>, AppError> {
    if confirmation.len() != 43 {
        return Err(scope_confirmation_changed());
    }
    let tag = URL_SAFE_NO_PAD
        .decode(confirmation)
        .map_err(|_| scope_confirmation_changed())?;
    let members = read_scope_confirmation_members(tx, ids).map_err(|error| match error {
        AppError::InvalidInput(_) => scope_confirmation_changed(),
        _ => error,
    })?;
    let key = scope_confirmation_key(tx)?;
    let bytes = scope_confirmation_bytes(selection, &members)?;
    hmac::verify(&key, &bytes, &tag).map_err(|_| scope_confirmation_changed())?;
    Ok(members)
}

fn scope_confirmation_key(tx: &Transaction<'_>) -> Result<hmac::Key, AppError> {
    // 连接内随机密钥随恢复事务失效，不进入工作区快照或 IPC。
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS mcp_scope_confirmation_key (
            id INTEGER PRIMARY KEY CHECK (id = 1), secret BLOB NOT NULL
         );
         INSERT OR IGNORE INTO temp.mcp_scope_confirmation_key VALUES (1, randomblob(32));",
    )?;
    let secret: Vec<u8> = tx.query_row(
        "SELECT secret FROM temp.mcp_scope_confirmation_key WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    Ok(hmac::Key::new(hmac::HMAC_SHA256, &secret))
}

pub(super) fn invalidate_scope_confirmations(tx: &Transaction<'_>) -> Result<(), AppError> {
    tx.execute_batch("DROP TABLE IF EXISTS temp.mcp_scope_confirmation_key;")?;
    Ok(())
}

/// 和服务器表单使用同样的五跳上限。历史资产也必须在当前事务内解析完整链路。
fn has_resolved_ssh_route(tx: &Transaction<'_>, server_id: i64) -> Result<bool, AppError> {
    Ok(resolved_ssh_route(tx, server_id)?.is_some())
}

fn resolved_ssh_route(tx: &Transaction<'_>, server_id: i64) -> Result<Option<Vec<i64>>, AppError> {
    let mut query = tx.prepare_cached(
        "SELECT bastion_id FROM servers WHERE id = ?1 AND id > 0 AND protocol = 'ssh'",
    )?;
    let mut visited = [0; 6];
    let mut current = server_id;
    for depth in 0..visited.len() {
        if visited[..depth].contains(&current) {
            return Ok(None);
        }
        visited[depth] = current;
        match query
            .query_row([current], |row| row.get::<_, Option<i64>>(0))
            .optional()?
        {
            Some(None) => return Ok(Some(visited[..=depth].to_vec())),
            Some(Some(bastion_id)) => current = bastion_id,
            None => return Ok(None),
        }
    }
    Ok(None)
}

fn read_scope(
    tx: &Transaction<'_>,
    token_id: i64,
    server_id: Option<i64>,
) -> Result<Option<McpAssetScope>, AppError> {
    let token = tx
        .query_row(
            "SELECT scope.source, token.expires_at
         FROM mcp_tokens AS token
         JOIN mcp_token_asset_scopes AS scope ON scope.token_id = token.id
         WHERE token.id = ?1 AND token.id > 0 AND token.status = 'active'
           AND token.revoked_at IS NULL AND scope.restore_disabled = 0",
            [token_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    let Some((source, expiry)) = token else {
        return Ok(None);
    };
    let source = match source.as_str() {
        "legacy_v17_snapshot" => McpAssetScopeSource::LegacyV17Snapshot,
        "confirmed" => McpAssetScopeSource::Confirmed,
        _ => return Ok(None),
    };
    if !expiry_is_current(expiry.as_deref()) {
        return Ok(None);
    }

    let mut query = tx.prepare(
        "SELECT server.id, asset.generation
         FROM mcp_token_asset_grants AS grant_row
         JOIN mcp_asset_identities AS asset ON asset.server_id = grant_row.server_id
         JOIN servers AS server ON server.id = grant_row.server_id
         WHERE grant_row.token_id = ?1 AND (?2 IS NULL OR grant_row.server_id = ?2)
           AND server.id > 0 AND server.protocol = 'ssh'
           AND typeof(asset.generation) = 'integer' AND asset.generation > 0
           AND asset.generation = grant_row.asset_generation
         ORDER BY server.id",
    )?;
    let mut grants = Vec::new();
    let rows = query.query_map(params![token_id, server_id], |row| {
        Ok(McpAssetGrant {
            server_id: row.get(0)?,
            generation: row.get(1)?,
        })
    })?;
    for grant in rows {
        let grant = grant?;
        if has_resolved_ssh_route(tx, grant.server_id)? {
            grants.push(grant);
        }
    }
    Ok(Some(McpAssetScope { source, grants }))
}

#[derive(PartialEq, Eq, Serialize)]
struct ServerIdentity {
    hostname: String,
    port: i64,
    username: String,
    auth_type: String,
    protocol: String,
    fingerprint: String,
    ai_username: String,
    use_local_proxy: bool,
    bastion_id: Option<i64>,
    connection_proxy: Result<String, String>,
}

fn server_identity(tx: &Transaction<'_>, id: i64) -> Result<Option<ServerIdentity>, AppError> {
    tx.prepare_cached(
        "SELECT hostname, port, username, auth_type, protocol, host_key_fingerprint, ai_username,
                use_local_proxy, bastion_id, connection_options
         FROM servers WHERE id = ?1",
    )?
    .query_row([id], |row| {
        let raw: String = row.get(9)?;
        let connection_proxy = serde_json::from_str::<ServerConnectionOptions>(&raw)
            .map(|options| options.connection_proxy)
            .map_err(|_| raw);
        Ok(ServerIdentity {
            hostname: row.get(0)?,
            port: row.get(1)?,
            username: row.get(2)?,
            auth_type: row.get(3)?,
            protocol: row.get(4)?,
            fingerprint: row.get(5)?,
            ai_username: row.get(6)?,
            use_local_proxy: row.get(7)?,
            bastion_id: row.get(8)?,
            connection_proxy,
        })
    })
    .optional()
    .map_err(AppError::from)
}

pub(super) fn update_server_identity(
    tx: &Transaction<'_>,
    server_id: i64,
    update: impl FnOnce() -> rusqlite::Result<usize>,
) -> Result<(), AppError> {
    let before = server_identity(tx, server_id)?;
    if update()? > 0 && before != server_identity(tx, server_id)? {
        invalidate_server_identities(tx, &[server_id])?;
    }
    Ok(())
}

pub(super) fn invalidate_server_identities(
    tx: &Transaction<'_>,
    server_ids: &[i64],
) -> Result<(), AppError> {
    // 新 SSH 资产也可能使旧库的悬空跳板引用生效。UNION 去重并防止循环引用重复展开。
    let sql = format!(
        "WITH RECURSIVE affected(id) AS (
            SELECT id FROM servers WHERE id IN ({})
            UNION
            SELECT server.id FROM servers AS server JOIN affected ON server.bastion_id = affected.id
         )
         UPDATE mcp_asset_identities SET generation = generation + 1
         WHERE server_id IN (SELECT id FROM affected)",
        placeholders(server_ids.len(), 1)
    );
    tx.execute(&sql, rusqlite::params_from_iter(server_ids))?;
    Ok(())
}

#[cfg(test)]
mod tests;
