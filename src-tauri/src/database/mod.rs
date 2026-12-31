mod action_plan;
pub(crate) mod approval_policy;
mod copilot_policy;
mod device_channel;
pub(crate) mod mcp_asset_scope;
mod mcp_task;
#[cfg(any(test, feature = "mqtt-observation"))]
mod mqtt_snapshot;
#[cfg(feature = "mqtt-observation")]
pub(crate) use mqtt_snapshot::MqttEpoch;
mod policy_rules;
mod saved_connection;
pub mod schema;
mod server_form;
mod server_import;
// SSH 绑定读取由后续凭据门禁批接入。
#[allow(dead_code)]
pub(crate) mod server_identity;

use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

use rusqlite::{backup::Backup, Connection, OptionalExtension, TransactionBehavior};

use crate::error::AppError;
use crate::models::{
    AppConfig, AuditLog, DatabaseConnection, McpToken, ResourceCapabilities, SensitiveEntry, Server,
};

/// 数据库封装，线程安全
pub struct Database {
    conn: Mutex<Connection>,
    path: PathBuf,
    #[cfg(feature = "mqtt-observation")]
    mqtt_epochs: mqtt_snapshot::MqttEpochs,
}

/// servers 表的完整列清单
///
/// 集中定义的原因：Server 有 15 个字段，若每个 SELECT 各写一遍列清单，
/// 一旦新增列就容易漏改某处，导致 row.get 索引静默错位（编译期不报错、运行期取错值）。
/// 注意 `group` 是 SQLite 关键字，必须用反引号包裹。
const SERVER_COLUMNS: &str =
    "id, alias, hostname, port, username, auth_type, tags, `group`, ai_policy, os_type, \
     favorite, arch, last_used_at, host_key_fingerprint, last_connection_status, \
     last_connection_message, last_connected_at, allow_sudo, use_local_proxy, bastion_id, \
     ai_username, created_at, updated_at, protocol, connection_options";

const DATABASE_CONNECTION_COLUMNS: &str =
    "id, name, server_id, engine, host, port, username, database_name, db_index, \
     is_prod_protect, prod_databases, prod_db_list, ssh_tunnel, ai_tier, created_at, updated_at, \
     category, connection_mode, capabilities_json, driver, namespace, credentials_ref, tls_config";

const MCP_TOKEN_COLUMNS: &str =
    "id, name, client, server_scope, tool_scope, expires_at, status, token_hint, created_at, revoked_at";

const SENSITIVE_ENTRY_COLUMNS: &str =
    "id, server_id, server_alias, detected_at, secret_type, label, masked_value, source, status, \
     value_hash, match_count, created_at, updated_at";

/// 将一行查询结果映射为 Server
///
/// 列顺序必须与 `SERVER_COLUMNS` 严格一一对应，改动列清单时两处必须同步。
fn map_server_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Server> {
    Ok(Server {
        id: row.get(0)?,
        alias: row.get(1)?,
        hostname: row.get(2)?,
        port: row.get(3)?,
        username: row.get(4)?,
        auth_type: row.get(5)?,
        tags: row.get(6)?,
        group: row.get(7)?,
        ai_policy: row.get(8)?,
        os_type: row.get(9)?,
        favorite: row.get(10)?,
        arch: row.get(11)?,
        last_used_at: row.get(12)?,
        host_key_fingerprint: row.get(13)?,
        last_connection_status: row.get(14)?,
        last_connection_message: row.get(15)?,
        last_connected_at: row.get(16)?,
        allow_sudo: row.get::<_, i32>(17)? != 0,
        use_local_proxy: row.get::<_, i32>(18)? != 0,
        bastion_id: row.get(19)?,
        ai_username: row.get(20)?,
        created_at: row.get(21)?,
        updated_at: row.get(22)?,
        protocol: row.get(23)?,
        connection_options: serde_json::from_str(&row.get::<_, String>(24)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(24, rusqlite::types::Type::Text, Box::new(e))
        })?,
    })
}

fn map_database_connection_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DatabaseConnection> {
    let engine: String = row.get(3)?;
    let category: String = row.get(16)?;
    let connection_mode: String = row.get(17)?;
    let capabilities_json: String = row.get(18)?;
    let capabilities = match serde_json::from_str::<serde_json::Value>(&capabilities_json) {
        Ok(serde_json::Value::Object(fields)) if fields.is_empty() => {
            let legacy_engine = engine.trim().to_ascii_lowercase();
            ResourceCapabilities::for_engine(match legacy_engine.as_str() {
                "sql_server" | "sql-server" => "sqlserver",
                _ => &legacy_engine,
            })
        }
        Ok(value @ serde_json::Value::Object(_)) => {
            serde_json::from_value(value).unwrap_or_default()
        }
        _ if capabilities_json.trim().is_empty() => ResourceCapabilities::for_engine(&engine),
        _ => ResourceCapabilities::default(),
    };
    Ok(DatabaseConnection {
        id: row.get(0)?,
        name: row.get(1)?,
        server_id: row.get(2)?,
        engine,
        category: serde_json::from_value(serde_json::Value::String(category)).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                16,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?,
        connection_mode: serde_json::from_value(serde_json::Value::String(connection_mode))
            .map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    17,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?,
        capabilities,
        host: row.get(4)?,
        port: row.get(5)?,
        username: row.get(6)?,
        database_name: row.get(7)?,
        db_index: row.get(8)?,
        is_prod_protect: row.get::<_, i32>(9)? != 0,
        prod_databases: row.get(10)?,
        prod_db_list: row.get(11)?,
        ssh_tunnel: row.get::<_, i32>(12)? != 0,
        ai_tier: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        driver: row.get(19)?,
        namespace: row.get(20)?,
        credentials_ref: {
            let value: String = row.get(21)?;
            if value.trim().is_empty() {
                format!("database-{}", row.get::<_, i64>(0)?)
            } else {
                value
            }
        },
        tls_config: row.get(22)?,
    })
}

fn load_database_connection(
    conn: &Connection,
    id: i64,
) -> Result<Option<DatabaseConnection>, AppError> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {} FROM database_connections WHERE id=?1",
                DATABASE_CONNECTION_COLUMNS
            ),
            [id],
            map_database_connection_row,
        )
        .optional()?)
}

fn read_written_database_connection(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    credentials_ref: &str,
) -> Result<DatabaseConnection, AppError> {
    // 直接比对落盘的引用，避免旧数据的空值回退掩盖未写入的引用。
    Ok(tx.query_row(
        &format!(
            "SELECT {} FROM database_connections WHERE id=?1 AND credentials_ref=?2",
            DATABASE_CONNECTION_COLUMNS
        ),
        rusqlite::params![id, credentials_ref],
        map_database_connection_row,
    )?)
}

fn map_mcp_token_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<McpToken> {
    Ok(McpToken {
        id: row.get(0)?,
        name: row.get(1)?,
        client: row.get(2)?,
        server_scope: row.get(3)?,
        tool_scope: row.get(4)?,
        expires_at: row.get(5)?,
        status: row.get(6)?,
        token_hint: row.get(7)?,
        created_at: row.get(8)?,
        revoked_at: row.get(9)?,
    })
}

fn map_sensitive_entry_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SensitiveEntry> {
    Ok(SensitiveEntry {
        id: row.get(0)?,
        server_id: row.get(1)?,
        server_alias: row.get(2)?,
        detected_at: row.get(3)?,
        secret_type: row.get(4)?,
        label: row.get(5)?,
        masked_value: row.get(6)?,
        source: row.get(7)?,
        status: row.get(8)?,
        value_hash: row.get(9)?,
        match_count: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

/// 把历史遗留的 tags 文本还原成标签数组
///
/// 早期版本存在两种写法：`[]`（JSON 数组）与 `a,b`（逗号分隔），
/// 因此读取时必须容错，否则老数据会在前端解析时报错。
fn parse_tags(raw: &str) -> Vec<String> {
    if let Ok(list) = serde_json::from_str::<Vec<String>>(raw) {
        return list;
    }
    raw.split(&[',', '，'][..])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 生成 n 个占位符，起始编号可指定（用于把新增值放在参数列表最前）
fn placeholders(count: usize, start: usize) -> String {
    (start..start + count)
        .map(|i| format!("?{}", i))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Database {
    /// 初始化数据库（创建或打开 + 自动迁移）
    pub fn init(db_path: &str) -> Result<Self, AppError> {
        let conn = Connection::open(db_path)?;
        // 先拦截来自新版的数据库，避免旧客户端改写它的日志模式。
        schema::compatible_version(&conn)?;

        // 启用 WAL 模式提升并发性能
        conn.pragma_update(None, "journal_mode", "WAL")?;

        // 设置忙等待超时，防止并发写入死锁
        conn.busy_timeout(std::time::Duration::from_secs(5))?;

        // 执行 Schema 迁移
        schema::migrate(&conn)?;
        // 服务器或令牌删除时，在同一语句级联清理 v26 授权数据。
        conn.pragma_update(None, "foreign_keys", true)?;

        Ok(Self {
            conn: Mutex::new(conn),
            path: PathBuf::from(db_path),
            #[cfg(feature = "mqtt-observation")]
            mqtt_epochs: Default::default(),
        })
    }

    /// 将当前 SQLite 文件安全地快照出来。凭据本身不在 SQLite 中，而是由系统凭据管理器托管。
    pub fn export_snapshot(&self) -> Result<Vec<u8>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let snapshot_path = self
            .path
            .with_extension(format!("snapshot-{}.db", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut destination = Connection::open(&snapshot_path)?;
            {
                let backup = Backup::new(&conn, &mut destination)?;
                backup.run_to_completion(16, std::time::Duration::from_millis(20), None)?;
            }
            drop(destination);
            std::fs::read(&snapshot_path).map_err(AppError::from)
        })();
        let _ = std::fs::remove_file(&snapshot_path);
        result
    }

    /// 将已解密的 SQLite 快照恢复到当前工作区，并保留现有连接句柄。
    pub fn restore_snapshot(&self, bytes: &[u8]) -> Result<(), AppError> {
        // 备份能把两个持久版本一起回退。先撤销全部旧绑定，即使校验或复制失败也不复用。
        #[cfg(feature = "mqtt-observation")]
        let _restore = self.mqtt_epochs.begin_restore()?;
        if !bytes.starts_with(b"SQLite format 3\0") {
            return Err(AppError::InvalidInput(
                "备份文件不是有效的 SQLite 工作区快照".into(),
            ));
        }

        // 每次恢复使用独立的临时文件，避免两个请求在校验和读取之间覆盖同一份快照。
        let parent = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut snapshot = tempfile::Builder::new()
            .prefix("restore-")
            .suffix(".db")
            .tempfile_in(parent)?;
        snapshot.write_all(bytes)?;
        let snapshot = snapshot.into_temp_path();
        let source = Connection::open(&snapshot)?;
        let integrity: String = source.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        if integrity != "ok" {
            return Err(AppError::InvalidInput(format!(
                "备份数据库完整性校验失败: {integrity}"
            )));
        }
        schema::migrate(&source)?;
        let tables = {
            let mut stmt = source.prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            )?;
            let names = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            names
        };
        drop(source);

        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        conn.execute(
            "ATTACH DATABASE ?1 AS backup_db",
            [snapshot.to_string_lossy().as_ref()],
        )?;
        let copy_result = (|| {
            // 整表替换时保留快照中的外键关系，避免逐表删除触发级联。
            conn.pragma_update(None, "foreign_keys", false)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let local_policy = approval_policy::restore::capture(&tx)?;
            // 凭据槽以数字 ID 命名，旧快照不能倒退序列并把槽分配给新的签发。
            let token_sequence: i64 = tx.query_row(
                "SELECT COALESCE(MAX(value), 0) FROM (
                    SELECT seq AS value FROM main.sqlite_sequence WHERE name = 'mcp_tokens'
                    UNION ALL SELECT MAX(id) FROM main.mcp_tokens
                    UNION ALL SELECT seq FROM backup_db.sqlite_sequence WHERE name = 'mcp_tokens'
                    UNION ALL SELECT MAX(id) FROM backup_db.mcp_tokens
                    UNION ALL SELECT 0
                )",
                [],
                |row| row.get(0),
            )?;
            // 在覆盖资产前保存本地的代次证据。快照只提供待对照的值。
            tx.execute_batch(
                "CREATE TEMP TABLE restore_ssh_credential_generations (
                    asset_instance_id TEXT PRIMARY KEY NOT NULL,
                    generation TEXT NOT NULL,
                    auth_type TEXT NOT NULL
                 );",
            )?;
            tx.execute(
                "INSERT INTO temp.restore_ssh_credential_generations
                 SELECT asset_instance_id, ssh_credential_generation, auth_type
                 FROM main.servers
                 WHERE protocol = 'ssh' AND auth_type IN ('password', 'key')
                   AND ssh_credential_generation != ?1",
                [server_identity::SSH_CREDENTIAL_REBIND_REQUIRED],
            )?;
            for table in tables {
                let identifier = table.replace('"', "\"\"");
                // 旧库补列会改变物理列顺序，按源列名映射目标，防止结果与时间静默错位。
                // 目标独有列沿用默认值；未知源列或缺少必填列由 SQLite 拒绝并回滚整次恢复。
                let columns = {
                    let mut stmt = tx.prepare(
                        "SELECT name FROM pragma_table_info(?1, 'backup_db') ORDER BY cid",
                    )?;
                    let names = stmt.query_map([&table], |row| row.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    names.into_iter()
                        .map(|name| format!("\"{}\"", name.replace('"', "\"\"")))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                tx.execute_batch(&format!(
                    "DELETE FROM main.\"{identifier}\";
                     INSERT INTO main.\"{identifier}\" ({columns})
                     SELECT {columns} FROM backup_db.\"{identifier}\";"
                ))?;
            }
            tx.execute(
                "UPDATE main.servers AS restored
                 SET ssh_credential_generation = ?1
                 WHERE restored.protocol != 'ssh' OR NOT EXISTS (
                     SELECT 1 FROM temp.restore_ssh_credential_generations AS live
                     WHERE live.asset_instance_id = restored.asset_instance_id COLLATE BINARY
                       AND live.generation = restored.ssh_credential_generation COLLATE BINARY
                       AND live.auth_type = restored.auth_type
                 )",
                [server_identity::SSH_CREDENTIAL_REBIND_REQUIRED],
            )?;
            tx.execute_batch(
                "DROP TABLE temp.restore_ssh_credential_generations;
                 DELETE FROM main.sqlite_sequence;
                 INSERT INTO main.sqlite_sequence SELECT * FROM backup_db.sqlite_sequence
                 WHERE name <> 'mcp_tokens';
                 UPDATE main.mcp_token_asset_scopes SET restore_disabled = 1
                 WHERE restore_disabled = 0;
                 UPDATE main.mcp_tokens SET status = 'restored_disabled'
                 WHERE status IN ('active', 'pending');",
            )?;
            tx.execute(
                "INSERT INTO main.sqlite_sequence (name, seq) VALUES ('mcp_tokens', ?1)",
                [token_sequence],
            )?;
            mcp_asset_scope::invalidate_scope_confirmations(&tx)?;
            approval_policy::restore::finish(&tx, local_policy)?;
            tx.commit()?;
            Ok::<(), AppError>(())
        })();

        // 事务已提交或回滚，连接清理的错误不能把已成功的恢复报告为失败。
        if let Err(error) = conn.pragma_update(None, "foreign_keys", true) {
            log::error!("恢复后无法重新启用 SQLite 外键检查: {error}");
        }
        if let Err(error) = conn.execute_batch("DETACH DATABASE backup_db;") {
            log::error!("恢复后无法分离 SQLite 快照: {error}");
        }
        copy_result
    }

    // ─── 配置 DAO ────────────────────────────────────

    /// 获取所有配置（排除已软删除的）
    pub fn get_all_config(&self) -> Result<Vec<AppConfig>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let mut stmt = conn
            .prepare("SELECT key, value FROM app_config WHERE deleted_at IS NULL ORDER BY key")?;
        let configs = stmt
            .query_map([], |row| {
                Ok(AppConfig {
                    key: row.get(0)?,
                    value: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(configs)
    }

    /// 获取单个配置（排除已软删除的）
    pub fn get_config(&self, key: &str) -> Result<Option<String>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let mut stmt =
            conn.prepare("SELECT value FROM app_config WHERE key = ?1 AND deleted_at IS NULL")?;
        let result = stmt.query_row([key], |row| row.get::<_, String>(0)).ok();
        Ok(result)
    }

    /// 设置配置（upsert）
    pub fn set_config(&self, key: &str, value: &str) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        conn.execute(
            "INSERT INTO app_config (key, value, updated_at)
             VALUES (?1, ?2, datetime('now', 'localtime'))
             ON CONFLICT(key) DO UPDATE SET
               value = excluded.value,
               updated_at = excluded.updated_at",
            [key, value],
        )?;
        Ok(())
    }

    /// 软删除配置（设置 deleted_at 而非物理删除）
    pub fn delete_config(&self, key: &str) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let affected = conn.execute(
            "UPDATE app_config SET deleted_at = datetime('now', 'localtime') WHERE key = ?1 AND deleted_at IS NULL",
            [key],
        )?;
        Ok(affected > 0)
    }

    /// 物理删除配置（永久删除，不可恢复）
    #[allow(dead_code)]
    pub fn hard_delete_config(&self, key: &str) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let affected = conn.execute("DELETE FROM app_config WHERE key = ?1", [key])?;
        Ok(affected > 0)
    }

    /// 恢复已软删除的配置
    #[allow(dead_code)]
    pub fn restore_config(&self, key: &str) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let affected = conn.execute(
            "UPDATE app_config SET deleted_at = NULL WHERE key = ?1 AND deleted_at IS NOT NULL",
            [key],
        )?;
        Ok(affected > 0)
    }

    // ─── 服务器 DAO ──────────────────────────────────

    /// 获取所有服务器
    pub fn get_all_servers(&self) -> Result<Vec<Server>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM servers ORDER BY alias",
            SERVER_COLUMNS
        ))?;
        let servers = stmt
            .query_map([], map_server_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(servers)
    }

    /// 按 ID 获取单台服务器
    pub fn get_server_by_id(&self, id: i64) -> Result<Option<Server>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM servers WHERE id = ?1",
            SERVER_COLUMNS
        ))?;
        let mut rows = stmt.query_map([id], map_server_row)?;
        rows.next().transpose().map_err(AppError::from)
    }

    /// 添加服务器
    #[allow(clippy::too_many_arguments)]
    pub fn add_server(
        &self,
        alias: &str,
        hostname: &str,
        port: i32,
        username: &str,
        auth_type: &str,
        tags: &str,
        group: &str,
        ai_policy: &str,
        os_type: &str,
        arch: &str,
        allow_sudo: bool,
        use_local_proxy: bool,
        bastion_id: Option<i64>,
        ai_username: &str,
    ) -> Result<i64, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO servers (alias, hostname, port, username, auth_type, tags, `group`, ai_policy, os_type, arch, allow_sudo, use_local_proxy, bastion_id, ai_username, created_at, updated_at, asset_instance_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            rusqlite::params![alias, hostname, port, username, auth_type, tags, group, ai_policy, os_type, arch, allow_sudo as i32, use_local_proxy as i32, bastion_id, ai_username, now, now, server_identity::new_asset_instance_id()],
        )?;
        let id = tx.last_insert_rowid();
        mcp_asset_scope::invalidate_server_identities(&tx, &[id])?;
        tx.commit()?;
        Ok(id)
    }

    /// 更新服务器
    #[allow(clippy::too_many_arguments)]
    pub fn update_server(
        &self,
        id: i64,
        alias: &str,
        hostname: &str,
        port: i32,
        username: &str,
        auth_type: &str,
        tags: &str,
        group: &str,
        ai_policy: &str,
        os_type: &str,
        arch: &str,
        allow_sudo: bool,
        use_local_proxy: bool,
        bastion_id: Option<i64>,
        ai_username: &str,
    ) -> Result<(), AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        mcp_asset_scope::update_server_identity(&tx, id, || {
            tx.execute(
                "UPDATE servers SET alias=?1, hostname=?2, port=?3, username=?4, auth_type=?5, tags=?6, `group`=?7, ai_policy=?8, os_type=?9, arch=?10, allow_sudo=?11, use_local_proxy=?12, bastion_id=?13, ai_username=?14, updated_at=datetime('now','localtime')
                 WHERE id=?15",
                rusqlite::params![alias, hostname, port, username, auth_type, tags, group, ai_policy, os_type, arch, allow_sudo as i32, use_local_proxy as i32, bastion_id, ai_username, id],
            )
        })?;
        tx.commit()?;
        Ok(())
    }

    /// 删除服务器
    pub fn delete_server(&self, id: i64) -> Result<bool, AppError> {
        Ok(self.batch_delete_servers(&[id])? > 0)
    }

    /// 批量删除服务器，返回实际删除行数
    pub fn batch_delete_servers(&self, ids: &[i64]) -> Result<usize, AppError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        mcp_asset_scope::invalidate_server_identities(&tx, ids)?;
        let sql = format!(
            "DELETE FROM servers WHERE id IN ({})",
            placeholders(ids.len(), 1)
        );
        let affected = tx.execute(&sql, rusqlite::params_from_iter(ids.iter()))?;
        tx.commit()?;
        Ok(affected)
    }

    /// 批量设置 AI 策略档位，返回实际更新行数
    pub fn batch_update_policy(&self, ids: &[i64], ai_policy: &str) -> Result<usize, AppError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        // 新增值固定占 ?1，id 列表从 ?2 开始，避免在参数迭代里混入不同类型
        let sql = format!(
            "UPDATE servers SET ai_policy = ?1, updated_at = datetime('now','localtime') \
             WHERE id IN ({})",
            placeholders(ids.len(), 2)
        );
        let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
        params.push(&ai_policy);
        for id in ids {
            params.push(id);
        }
        let affected = conn.execute(&sql, params.as_slice())?;
        Ok(affected)
    }

    /// 批量追加标签（与已有标签取并集，不覆盖），返回实际处理行数
    ///
    /// 用事务包住整个循环：标签是读-改-写，中途失败若只写了一半，
    /// 会出现「部分机器贴上了标签、部分没贴」的不一致状态，很难排查。
    pub fn batch_add_tags(&self, ids: &[i64], new_tags: &[String]) -> Result<usize, AppError> {
        if ids.is_empty() || new_tags.is_empty() {
            return Ok(0);
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction()?;
        let mut handled = 0usize;

        for id in ids {
            let existing: Option<String> = tx
                .query_row("SELECT tags FROM servers WHERE id = ?1", [id], |row| {
                    row.get(0)
                })
                .ok();

            // 机器可能已被他人删除，跳过而不是报错中断整批
            let Some(existing) = existing else {
                continue;
            };

            let mut merged = parse_tags(&existing);
            for tag in new_tags {
                if !merged.contains(tag) {
                    merged.push(tag.clone());
                }
            }

            tx.execute(
                "UPDATE servers SET tags = ?1, updated_at = datetime('now','localtime') WHERE id = ?2",
                rusqlite::params![serde_json::to_string(&merged)?, id],
            )?;
            handled += 1;
        }

        tx.commit()?;
        Ok(handled)
    }

    /// 切换收藏状态
    pub fn set_favorite(&self, id: i64, favorite: bool) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let affected = conn.execute(
            "UPDATE servers SET favorite = ?1, updated_at = datetime('now','localtime') WHERE id = ?2",
            rusqlite::params![favorite, id],
        )?;
        Ok(affected > 0)
    }

    /// 刷新「最近探活」时间（成功连通后调用），供「最近用过」分组排序
    pub fn touch_last_used(&self, id: i64) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        conn.execute(
            "UPDATE servers SET last_used_at = datetime('now','localtime') WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    /// 记录 SSH 验证结果。
    ///
    /// fingerprint 与 arch 传空串时保留旧值，避免一次失败覆盖已确认的主机身份。
    pub fn record_ssh_result(
        &self,
        id: i64,
        status: &str,
        message: &str,
        fingerprint: &str,
        arch: &str,
    ) -> Result<(), AppError> {
        self.record_ssh_result_transaction(id, status, message, fingerprint, arch, |tx| {
            Ok(tx.commit()?)
        })
    }

    pub(crate) fn record_ssh_result_with_binding(
        &self,
        id: i64,
        status: &str,
        message: &str,
        fingerprint: &str,
        arch: &str,
        publish: impl FnOnce(
            server_identity::SshRouteRead,
            server_identity::CommitSshBinding<'_>,
        ) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        self.record_ssh_result_transaction(id, status, message, fingerprint, arch, |tx| {
            let route = server_identity::read_ssh_route_in_transaction(&tx, id, None)?;
            let committed = std::cell::Cell::new(false);
            publish(
                route,
                Box::new(|generation| {
                    server_identity::commit_ssh_binding(tx, id, generation)?;
                    committed.set(true);
                    Ok(())
                }),
            )?;
            if !committed.get() {
                return Err(AppError::Custom("SSH 验证结果未提交".into()));
            }
            Ok(())
        })
    }

    fn record_ssh_result_transaction(
        &self,
        id: i64,
        status: &str,
        message: &str,
        fingerprint: &str,
        arch: &str,
        finish: impl FnOnce(rusqlite::Transaction<'_>) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        mcp_asset_scope::update_server_identity(&tx, id, || {
            tx.execute(
                "UPDATE servers SET
                    last_connection_status = ?1,
                    last_connection_message = ?2,
                    host_key_fingerprint = CASE WHEN ?3 = '' THEN host_key_fingerprint ELSE ?3 END,
                    arch = CASE WHEN ?4 = '' THEN arch ELSE ?4 END,
                    last_connected_at = CASE WHEN ?1 = 'verified' THEN datetime('now','localtime') ELSE last_connected_at END,
                    last_used_at = CASE WHEN ?1 = 'verified' THEN datetime('now','localtime') ELSE last_used_at END,
                    updated_at = datetime('now','localtime')
                 WHERE id = ?5",
                rusqlite::params![status, message, fingerprint, arch, id],
            )
        })?;
        finish(tx)
    }

    // ─── 数据库连接 DAO ────────────────────────────────────────────────

    pub fn get_all_database_connections(&self) -> Result<Vec<DatabaseConnection>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM database_connections ORDER BY name",
            DATABASE_CONNECTION_COLUMNS
        ))?;
        let result = stmt
            .query_map([], map_database_connection_row)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::from);
        result
    }

    pub fn list_database_connections_page(
        &self,
        before_id: Option<i64>,
        limit: u16,
    ) -> Result<Vec<DatabaseConnection>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        // 主键游标在连接改名后仍然有效，LIMIT 包含用于判断是否有下一页的一行。
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM database_connections WHERE id <= ?1 ORDER BY id DESC LIMIT ?2",
            DATABASE_CONNECTION_COLUMNS
        ))?;
        let last_id = before_id.map_or(i64::MAX, |id| id.saturating_sub(1));
        let result = stmt
            .query_map([last_id, i64::from(limit)], map_database_connection_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(result)
    }

    // ─── MCP Token DAO ───────────────────────────────────────────────

    pub fn get_all_mcp_tokens(&self) -> Result<Vec<McpToken>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM mcp_tokens ORDER BY created_at DESC, id DESC",
            MCP_TOKEN_COLUMNS
        ))?;
        let result = stmt
            .query_map([], map_mcp_token_row)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::from);
        result
    }

    #[cfg(test)]
    pub fn add_mcp_token(
        &self,
        name: &str,
        client: &str,
        server_scope: &str,
        tool_scope: &str,
        expires_at: Option<&str>,
        token_hint: &str,
    ) -> Result<i64, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        mcp_asset_scope::insert_mcp_token_metadata(
            &conn,
            mcp_asset_scope::McpTokenMetadata {
                name,
                client,
                server_scope,
                tool_scope,
                expires_at,
                token_hint,
            },
        )
    }

    pub fn revoke_mcp_token(&self, id: i64) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let affected = conn.execute(
            "UPDATE mcp_tokens SET status='revoked', revoked_at=datetime('now','localtime') WHERE id=?1 AND status IN ('active', 'pending')",
            [id],
        )?;
        Ok(affected > 0)
    }

    pub fn get_mcp_token(&self, id: i64) -> Result<Option<McpToken>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        conn.query_row(
            &format!("SELECT {} FROM mcp_tokens WHERE id=?1", MCP_TOKEN_COLUMNS),
            [id],
            map_mcp_token_row,
        )
        .optional()
        .map_err(AppError::from)
    }

    pub fn get_database_connection(&self, id: i64) -> Result<Option<DatabaseConnection>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        load_database_connection(&conn, id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_database_connection(
        &self,
        name: &str,
        server_id: i64,
        engine: &str,
        host: &str,
        port: i32,
        username: &str,
        database_name: &str,
        db_index: i32,
        is_prod_protect: bool,
        prod_databases: &str,
        prod_db_list: &str,
        ssh_tunnel: bool,
        ai_tier: &str,
        category: &str,
        connection_mode: &str,
        capabilities_json: &str,
        driver: &str,
        namespace: &str,
        tls_config: &str,
        request_id: Option<uuid::Uuid>,
        credential_account: impl FnOnce(i64) -> String,
        prepare_credential: impl FnOnce(&str) -> Result<(), AppError>,
    ) -> Result<DatabaseConnection, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        // 先获取写事务，两个连接或进程不会同时把同一个请求判定为首次保存。
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let request_id = request_id.map(|id| id.to_string());
        if let Some(request_id) = &request_id {
            let existing = tx
                .query_row(
                    "SELECT connection_id FROM resource_connection_save_requests WHERE request_id=?1",
                    [request_id],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .optional()?;
            if let Some(connection_id) = existing {
                let missing = || AppError::NotFound("此保存请求对应的资源连接已删除".into());
                let id = connection_id.ok_or_else(missing)?;
                let connection = load_database_connection(&tx, id)?.ok_or_else(missing)?;
                tx.commit()?;
                return Ok(connection);
            }
        }
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let inserted = tx.execute(
            "INSERT INTO database_connections
             (name, server_id, engine, host, port, username, database_name, db_index,
              is_prod_protect, prod_databases, prod_db_list, ssh_tunnel, ai_tier, created_at, updated_at,
              category, connection_mode, capabilities_json, driver, namespace, credentials_ref, tls_config)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?15, ?16, ?17, ?18, ?19, '', ?20)",
            rusqlite::params![
                name, server_id, engine, host, port, username, database_name, db_index,
                is_prod_protect as i32, prod_databases, prod_db_list, ssh_tunnel as i32,
                ai_tier, now, category, connection_mode, capabilities_json, driver, namespace,
                tls_config
            ],
        )?;
        if inserted != 1 {
            return Err(AppError::Custom("数据库连接未插入".into()));
        }
        let id = tx.last_insert_rowid();
        let credentials_ref = credential_account(id);
        tx.execute(
            "UPDATE database_connections SET credentials_ref=?1 WHERE id=?2",
            rusqlite::params![credentials_ref, id],
        )?;
        // 在提交前解码响应并准备凭据，任一步失败均由事务回滚连接行。
        let connection = read_written_database_connection(&tx, id, &credentials_ref)?;
        if let Some(request_id) = request_id {
            tx.execute(
                "INSERT INTO resource_connection_save_requests (request_id, connection_id) VALUES (?1, ?2)",
                rusqlite::params![request_id, id],
            )?;
        }
        prepare_credential(&credentials_ref)?;
        #[cfg(feature = "mqtt-observation")]
        self.mqtt_epochs.revoke(id)?;
        tx.commit()?;
        Ok(connection)
    }

    pub fn delete_database_connection(&self, id: i64) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        #[cfg(feature = "mqtt-observation")]
        self.mqtt_epochs.revoke(id)?;
        let affected = conn.execute("DELETE FROM database_connections WHERE id = ?1", [id])?;
        Ok(affected > 0)
    }

    pub fn update_database_connection(
        &self,
        id: i64,
        name: &str,
        server_id: i64,
        engine: &str,
        host: &str,
        port: i32,
        username: &str,
        database_name: &str,
        db_index: i32,
        is_prod_protect: bool,
        prod_databases: &str,
        prod_db_list: &str,
        ssh_tunnel: bool,
        ai_tier: &str,
        category: &str,
        connection_mode: &str,
        capabilities_json: &str,
        driver: &str,
        namespace: &str,
        credentials_ref: &str,
        tls_config: &str,
    ) -> Result<Option<DatabaseConnection>, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let tx = conn.transaction()?;
        let affected = tx.execute(
            "UPDATE database_connections SET name=?1, server_id=?2, engine=?3, host=?4,
             port=?5, username=?6, database_name=?7, db_index=?8, is_prod_protect=?9,
             prod_databases=?10, prod_db_list=?11, ssh_tunnel=?12, ai_tier=?13,
             category=?14, connection_mode=?15, capabilities_json=?16,
             driver=?17, namespace=?18, credentials_ref=?19, tls_config=?20,
             updated_at=?21 WHERE id=?22",
            rusqlite::params![
                name,
                server_id,
                engine,
                host,
                port,
                username,
                database_name,
                db_index,
                is_prod_protect as i32,
                prod_databases,
                prod_db_list,
                ssh_tunnel as i32,
                ai_tier,
                category,
                connection_mode,
                capabilities_json,
                driver,
                namespace,
                credentials_ref,
                tls_config,
                now,
                id
            ],
        )?;
        if affected == 0 {
            return Ok(None);
        }
        let connection = read_written_database_connection(&tx, id, credentials_ref)?;
        // 持有连接锁，提交前关闭旧通道，避免提交后至通知前仍能交付。提交失败也需重签。
        #[cfg(feature = "mqtt-observation")]
        self.mqtt_epochs.revoke(id)?;
        tx.commit()?;
        Ok(Some(connection))
    }

    // ─── 审核日志 DAO ────────────────────────────────

    /// 添加审核日志
    pub fn add_audit_log(
        &self,
        server_alias: &str,
        command: &str,
        user: &str,
        result: &str,
    ) -> Result<i64, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        conn.execute(
            "INSERT INTO audit_logs (server_alias, command, user, result, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![server_alias, command, user, result, now],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 删除超过保留期的审计日志，避免长期运行导致本地数据库无限增长。
    pub fn purge_audit_logs(&self, keep_days: i64) -> Result<usize, AppError> {
        if !(1..=3650).contains(&keep_days) {
            return Err(AppError::InvalidInput(
                "审计日志保留期必须是 1 到 3650 天".into(),
            ));
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        Ok(conn.execute(
            "DELETE FROM audit_logs WHERE created_at < datetime('now','localtime', ?1)",
            [format!("-{keep_days} days")],
        )?)
    }

    /// 获取审核日志（最近 N 条）
    pub fn get_audit_logs(&self, limit: i32) -> Result<Vec<AuditLog>, AppError> {
        let limit = limit.clamp(1, 500);
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let mut stmt = conn.prepare(
            "SELECT id, server_alias, command, user, result, created_at
             FROM audit_logs ORDER BY created_at DESC LIMIT ?1",
        )?;
        let logs = stmt
            .query_map(rusqlite::params![limit], |row| {
                Ok(AuditLog {
                    id: row.get(0)?,
                    server_alias: row.get(1)?,
                    command: row.get(2)?,
                    user: row.get(3)?,
                    result: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(logs)
    }

    /// 获取一页审计日志和当前保留期内的记录总数。
    pub fn get_audit_logs_page(
        &self,
        limit: i32,
        offset: i32,
    ) -> Result<(Vec<AuditLog>, i64), AppError> {
        let limit = limit.clamp(1, 100);
        let offset = offset.clamp(0, 1_000_000);
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM audit_logs", [], |row| row.get(0))?;
        let mut stmt = conn.prepare(
            "SELECT id, server_alias, command, user, result, created_at
             FROM audit_logs ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2",
        )?;
        let logs = stmt
            .query_map(rusqlite::params![limit, offset], |row| {
                Ok(AuditLog {
                    id: row.get(0)?,
                    server_alias: row.get(1)?,
                    command: row.get(2)?,
                    user: row.get(3)?,
                    result: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((logs, total))
    }

    // ─── 敏感库 DAO ─────────────────────────────────────────────────────────

    pub(crate) fn get_sensitive_entries(
        &self,
        server_id: Option<i64>,
        status: Option<&str>,
        secret_type: Option<&str>,
    ) -> Result<Vec<(SensitiveEntry, bool)>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {}, source_projected FROM sensitive_entries
             WHERE (?1 IS NULL OR server_id = ?1)
               AND (?2 IS NULL OR status = ?2)
               AND (?3 IS NULL OR secret_type = ?3)
             ORDER BY detected_at DESC, id DESC",
            SENSITIVE_ENTRY_COLUMNS
        ))?;
        let rows = stmt
            .query_map(
                rusqlite::params![server_id, status, secret_type],
                |row| Ok((map_sensitive_entry_row(row)?, row.get("source_projected")?)),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub(crate) fn add_sensitive_entry(
        &self,
        server_id: Option<i64>,
        server_alias: &str,
        detected_at: &str,
        secret_type: &str,
        label: &str,
        masked_value: &str,
        projected_source: &str,
        value_hash: &str,
        match_count: i64,
    ) -> Result<SensitiveEntry, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        conn.execute(
            "INSERT INTO sensitive_entries
             (server_id, server_alias, detected_at, secret_type, label, masked_value, source, status, value_hash, match_count, source_projected)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, 1)
             ON CONFLICT(server_id, source, value_hash, status) DO UPDATE SET
               match_count = sensitive_entries.match_count + excluded.match_count,
               detected_at = excluded.detected_at,
               source_projected = excluded.source_projected,
               updated_at = datetime('now', 'localtime')",
            rusqlite::params![
                server_id,
                server_alias,
                detected_at,
                secret_type,
                label,
                masked_value,
                projected_source,
                value_hash,
                match_count
            ],
        )?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM sensitive_entries
             WHERE server_id IS ?1 AND source = ?2 AND value_hash = ?3 AND status = 'pending'
               AND source_projected = 1 ORDER BY id DESC LIMIT 1",
            SENSITIVE_ENTRY_COLUMNS
        ))?;
        stmt.query_row(
            rusqlite::params![server_id, projected_source, value_hash],
            map_sensitive_entry_row,
        )
        .map_err(AppError::from)
    }

    pub fn update_sensitive_status(&self, id: i64, status: &str) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let affected = conn.execute(
            "UPDATE sensitive_entries SET status = ?1, updated_at = datetime('now', 'localtime') WHERE id = ?2",
            rusqlite::params![status, id],
        )?;
        Ok(affected > 0)
    }

    pub fn delete_sensitive_entry(&self, id: i64) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let affected = conn.execute("DELETE FROM sensitive_entries WHERE id = ?1", [id])?;
        Ok(affected > 0)
    }
}

#[cfg(test)]
mod backup_snapshot_tests {
    use super::Database;

    const FINISHED_AT: i64 = 1_797_059_705;
    const TERMINAL_RESULT: &str = "fixture terminal output distinct from timestamp";

    fn approval_snapshot(partial_v28: bool) -> Vec<u8> {
        approval_snapshot_with_schema(partial_v28, "")
    }

    fn approval_snapshot_with_schema(partial_v28: bool, changes: &str) -> Vec<u8> {
        let directory = tempfile::tempdir().expect("source directory");
        let path = directory.path().join("source.db");
        let database = Database::init(path.to_str().expect("source path")).expect("source database");
        {
            let conn = database.conn.lock().expect("source connection");
            conn.execute_batch(
                "INSERT INTO mcp_tokens(id,name,client,token_hint) VALUES(1,'fixture','custom','masked');
                 INSERT INTO mcp_operation_tasks
                 (id,token_id,source_client,idempotency_key,request_sha256,summary,status,
                  created_at,updated_at,expires_at)
                 VALUES('restore-task',1,'custom','restore-request','hash','fixture','succeeded',
                        1797059600,1797059705,1797060000);",
            ).expect("terminal task fixture");
            conn.execute(
                "INSERT INTO ai_approvals
                 (id,server_id,server_alias,action,command,status,requested_at,expires_at,finished_at,result)
                 VALUES(1,1,'fixture','mcp_readonly','fixture command','completed',1797059600,1797060000,?1,?2)",
                rusqlite::params![FINISHED_AT, TERMINAL_RESULT],
            ).expect("completed approval");
            conn.execute_batch(
                "INSERT INTO mcp_approval_bindings
                 (approval_id,task_id,token_id,source_client,created_at)
                 VALUES(1,'restore-task',1,'custom',1797059600);
                 INSERT INTO ai_approvals
                 (id,server_id,server_alias,action,command,status,requested_at,expires_at,result)
                 VALUES(2,1,'historical','legacy','legacy command','completed',100,200,'historical output');
                 INSERT INTO audit_logs(server_alias,command,user,result,task_id)
                 VALUES('historical','legacy command','copilot','historical audit','old-task');",
            ).expect("historical rows");
            if partial_v28 {
                conn.execute_batch(
                    "DROP TABLE mcp_execution_audits;
                     DROP INDEX idx_audit_logs_approval_event;
                     ALTER TABLE audit_logs DROP COLUMN approval_id;
                     ALTER TABLE audit_logs DROP COLUMN event_type;
                     ALTER TABLE ai_approvals DROP COLUMN finished_at;
                     ALTER TABLE mcp_operation_tasks DROP COLUMN audit_status;
                     ALTER TABLE mcp_operation_tasks DROP COLUMN execution_audit;
                     DROP TABLE ai_approval_votes;
                     DROP TABLE ai_approval_tickets;
                     PRAGMA user_version=28;",
                ).expect("partial v28 schema");
            }
            conn.execute_batch(changes).expect("apply fixture schema changes");
        }
        database.export_snapshot().expect("export approval snapshot")
    }

    fn assert_restored_approvals(database: &Database) {
        let approval = database.get_ai_approval(1).expect("typed approval read").expect("approval");
        assert_eq!(approval.result, TERMINAL_RESULT);
        assert_eq!(approval.finished_at, Some(FINISHED_AT));
        let historical = database.get_ai_approval(2).expect("historical read").expect("historical");
        assert_eq!(historical.result, "historical output");
        assert_eq!(historical.finished_at, None);
        let conn = database.conn.lock().expect("target connection");
        let timestamp_type: String = conn.query_row(
            "SELECT typeof(finished_at) FROM ai_approvals WHERE id=1", [], |row| row.get(0),
        ).expect("timestamp type");
        assert_eq!(timestamp_type, "integer");
        let historical_audit: (String, String) = conn.query_row(
            "SELECT task_id,result FROM audit_logs WHERE server_alias='historical'", [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).expect("historical audit");
        assert_eq!(historical_audit, ("old-task".into(), "historical audit".into()));
        let integrity: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .expect("integrity check");
        assert_eq!(integrity, "ok");
    }

    #[test]
    fn restore_snapshot_repairs_partial_v29_and_retries_audit() {
        for outbox_row in [
            "",
            "INSERT INTO mcp_execution_audits VALUES
             (1,'execution_finished','restore-task',1,'original-digest','success',1797059705,'failed');",
        ] {
            let bytes = approval_snapshot_with_schema(
                false,
                &format!(
                    "ALTER TABLE mcp_operation_tasks DROP COLUMN audit_status;
                     ALTER TABLE mcp_operation_tasks DROP COLUMN execution_audit;
                     DROP TABLE ai_approval_votes;
                     DROP TABLE ai_approval_tickets;
                     PRAGMA user_version=29;
                     {outbox_row}"
                ),
            );
            let directory = tempfile::tempdir().expect("target directory");
            let path = directory.path().join("target.db");
            let database = Database::init(path.to_str().expect("target path")).expect("target database");
            for _ in 0..2 {
                database.restore_snapshot(&bytes).expect("restore partial v29");
                assert_restored_approvals(&database);
                {
                    let conn = database.conn.lock().expect("target connection");
                    let state: (String, String, String, String) = conn
                        .query_row(
                            "SELECT t.status,t.audit_status,a.status,
                                    json_extract(t.execution_audit,'$.commandSha256')
                             FROM mcp_operation_tasks t JOIN mcp_execution_audits a ON a.task_id=t.id
                             WHERE a.approval_id=1 AND a.event_type='execution_finished'",
                            [],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                        )
                        .expect("read recovered retry marker and payload");
                    assert_eq!(state.0, "succeeded");
                    assert_eq!(state.1, if outbox_row.is_empty() { "pending" } else { "failed" });
                    assert_eq!(state.2, state.1);
                    if outbox_row.is_empty() {
                        use sha2::{Digest, Sha256};
                        assert_eq!(state.3, format!("{:x}", Sha256::digest(b"fixture command")));
                    } else {
                        assert_eq!(state.3, "original-digest");
                    }
                }
                for _ in 0..2 {
                    assert!(database.retry_mcp_execution_audit(1).expect("retry recovered audit"));
                }
                let conn = database.conn.lock().expect("target connection");
                let count: i64 = conn
                    .query_row(
                        "SELECT count(*) FROM audit_logs WHERE approval_id=1 AND event_type='execution_finished'",
                        [],
                        |row| row.get(0),
                    )
                    .expect("read written audit count");
                assert_eq!(count, 1);
            }
        }
    }

    #[test]
    fn restore_snapshot_rejects_incomplete_v29_outbox_and_preserves_target() {
        let invalid = approval_snapshot_with_schema(
            false,
            "DROP TABLE mcp_execution_audits;
             CREATE TABLE mcp_execution_audits (
                approval_id INTEGER NOT NULL, event_type TEXT NOT NULL,
                PRIMARY KEY (approval_id,event_type)
             );
             INSERT INTO mcp_execution_audits VALUES (1,'execution_finished');
             DROP TABLE ai_approval_votes;
             DROP TABLE ai_approval_tickets;
             PRAGMA user_version=29;",
        );
        let directory = tempfile::tempdir().expect("target directory");
        let path = directory.path().join("target.db");
        let database = Database::init(path.to_str().expect("target path")).expect("target database");
        database.set_config("restore-marker", "original workspace").expect("original config");
        let error = database.restore_snapshot(&invalid).expect_err("reject partial outbox");
        assert!(error.to_string().contains("mcp_execution_audits"));
        assert_eq!(database.get_config("restore-marker").expect("config").as_deref(), Some("original workspace"));
        assert!(database.get_ai_approval(1).expect("approval query").is_none());
        database.restore_snapshot(&approval_snapshot(false)).expect("retry with valid snapshot");
        assert_restored_approvals(&database);
    }

    #[test]
    fn restore_snapshot_preserves_partial_v28_approval_values_by_name() {
        let bytes = approval_snapshot(true);
        let directory = tempfile::tempdir().expect("target directory");
        let path = directory.path().join("target.db");
        let database = Database::init(path.to_str().expect("target path")).expect("target database");
        for _ in 0..2 {
            database.restore_snapshot(&bytes).expect("restore partial v28 snapshot");
            assert_restored_approvals(&database);
            super::schema::migrate(&database.conn.lock().expect("connection")).expect("repeat migration");
        }
        let migrated = database.export_snapshot().expect("export migrated snapshot");
        database.restore_snapshot(&migrated).expect("restore migrated snapshot");
        assert_restored_approvals(&database);
        drop(database);
        let reopened = Database::init(path.to_str().expect("target path")).expect("reopen target");
        assert_restored_approvals(&reopened);
    }

    #[test]
    fn restore_snapshot_preserves_current_approval_values() {
        let bytes = approval_snapshot(false);
        let directory = tempfile::tempdir().expect("target directory");
        let path = directory.path().join("target.db");
        let database = Database::init(path.to_str().expect("target path")).expect("target database");
        for _ in 0..2 {
            database.restore_snapshot(&bytes).expect("restore current snapshot");
            assert_restored_approvals(&database);
        }
    }

    #[test]
    fn restore_snapshot_copy_failure_rolls_back_and_can_retry_partial_v28() {
        let bytes = approval_snapshot(true);
        let directory = tempfile::tempdir().expect("target directory");
        let path = directory.path().join("target.db");
        let database = Database::init(path.to_str().expect("target path")).expect("target database");
        database.set_config("restore-marker", "original workspace").expect("original config");
        {
            let conn = database.conn.lock().expect("target connection");
            conn.execute_batch(
                "INSERT INTO ai_approvals
                 (id,server_id,server_alias,action,command,status,requested_at,expires_at,finished_at,result)
                 VALUES(77,1,'original','legacy','original command','completed',100,200,150,'original result');
                 CREATE TEMP TRIGGER reject_restored_approval BEFORE INSERT ON ai_approvals
                 WHEN NEW.id=1 BEGIN SELECT RAISE(ABORT,'fixture restore copy failure'); END;",
            ).expect("target rollback fixture");
        }
        assert!(database.restore_snapshot(&bytes).is_err());
        assert_eq!(database.get_config("restore-marker").expect("config").as_deref(), Some("original workspace"));
        let original = database.get_ai_approval(77).expect("original approval").expect("preserved");
        assert_eq!(original.result, "original result");
        assert_eq!(original.finished_at, Some(150));
        assert!(database.get_ai_approval(1).expect("restored approval absent").is_none());
        {
            let conn = database.conn.lock().expect("target connection");
            let foreign_keys: bool = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))
                .expect("foreign keys restored");
            assert!(foreign_keys);
            conn.execute_batch("DROP TRIGGER reject_restored_approval").expect("remove copy fault");
        }
        database.restore_snapshot(&bytes).expect("retry restore after rollback");
        assert_restored_approvals(&database);
    }

    #[test]
    fn restore_snapshot_restores_workspace_rows() {
        let path =
            std::env::temp_dir().join(format!("opspub-backup-test-{}.db", uuid::Uuid::new_v4()));
        let database =
            Database::init(path.to_str().expect("temp path")).expect("initialize database");
        database
            .set_config("backup-test", "before")
            .expect("write original value");
        let snapshot = database.export_snapshot().expect("export snapshot");
        database
            .set_config("backup-test", "after")
            .expect("write updated value");

        database
            .restore_snapshot(&snapshot)
            .expect("restore snapshot");
        assert_eq!(
            database
                .get_config("backup-test")
                .expect("read restored value")
                .as_deref(),
            Some("before")
        );
        drop(database);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }
}
