use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use keyring::{Entry, Error as KeyringError};
use mysql::prelude::Queryable;
use mysql::{OptsBuilder, SslOpts, Value as MysqlValue};
use rusqlite::{types::ValueRef, Connection as SqliteConnection};
use ssh2::ErrorCode as SshErrorCode;
use tiberius::{AuthMethod, Client as SqlServerClient, Config as SqlServerConfig, EncryptionLevel};
use tokio::net::TcpStream as TokioTcpStream;
use tokio_util::compat::TokioAsyncWriteCompatExt;
use zeroize::{Zeroize, Zeroizing};

use crate::database::Database;
use crate::error::{AppError, RemoteDatabaseFailure};
use crate::models::{ConnectionMode, ResourceCapabilities, ResourceCategory};
use crate::models::{
    DatabaseColumnInput, DatabaseColumnItem, DatabaseConnection, DatabaseConnectionInput,
    DatabaseProbeResult, DatabaseQueryRequest, DatabaseQueryResult, DatabaseTableItem,
    MongoCollectionItem, RedisKeyDetail, RedisKeyItem, RedisKeyPage, RedisScanPosition,
};
use crate::services::resource_connection::{
    effective_capabilities, normalize_engine, require_capability, sql_requirements,
    ResourceAdapter, ResourceParams, ResourceRoute, SshTarget, TlsMode,
};
use crate::services::mysql_compat::collect_rows;
use crate::services::server::ServerService;

#[cfg(feature = "consul-metadata")]
mod consul_metadata;
pub(crate) mod consul;
mod mongo_browser;
mod mongo_export;
mod minio_browser;
mod redis_browser;
mod search_browser;

#[cfg(test)]
mod credential_tests;

#[cfg(all(
    feature = "mqtt-observation",
    any(windows, target_os = "linux", target_os = "macos")
))]
#[allow(dead_code)]
pub(crate) mod mqtt_observation;
#[cfg(all(
    feature = "mqtt-observation",
    any(windows, target_os = "linux", target_os = "macos")
))]
#[allow(dead_code)]
mod mqtt_protocol;

pub use mongo_browser::{MongoBrowsePage, MongoBrowseTarget};
pub use mongo_export::{MongoExportPage, MongoExportTarget, MongoExports};
pub use minio_browser::{
    MinioBrowses, MinioBucket, MinioDownloadResult, MinioDownloadTarget, MinioObjectMetadata,
    MinioObjectPage,
};
pub use crate::models::{SearchIndexItem, SearchPage};

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
const DATABASE_CREDENTIAL_SERVICE: &str = "com.opsentr.yunwei.database";

/// Rustls 依赖同时包含多个 provider 时，连接建立前必须显式选择一个。
/// 该调用是幂等的：应用启动时已完成初始化时直接返回，不影响其他 TLS 客户端。
fn ensure_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[derive(serde::Deserialize)]
struct DatabaseCredential {
    password: DatabasePassword,
}

// 字段完成反序列化时即接管明文。其后出现重复字段或非法尾部也会执行 Drop。
#[derive(serde::Deserialize)]
#[serde(transparent)]
struct DatabasePassword(String);

impl Drop for DatabasePassword {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::ops::Deref for DatabasePassword {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for DatabasePassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

pub struct DatabaseConnectionService;

static DATABASE_CONNECTION_WRITES: Mutex<()> = Mutex::new(());

impl DatabaseConnectionService {
    pub fn list(db: &Database) -> Result<Vec<DatabaseConnection>, AppError> {
        let mut connections = db.get_all_database_connections()?;
        for connection in &mut connections {
            connection.capabilities = effective_capabilities(connection).unwrap_or_default();
        }
        Ok(connections)
    }

    pub fn create(
        db: &Database,
        input: DatabaseConnectionInput,
    ) -> Result<DatabaseConnection, AppError> {
        Self::create_with_request_id(db, input, None)
    }

    pub fn create_with_request_id(
        db: &Database,
        input: DatabaseConnectionInput,
        request_id: Option<uuid::Uuid>,
    ) -> Result<DatabaseConnection, AppError> {
        Self::create_with_credential_store(db, input, request_id, save_password, delete_password)
    }

    fn create_with_credential_store(
        db: &Database,
        input: DatabaseConnectionInput,
        request_id: Option<uuid::Uuid>,
        save: impl FnOnce(&str, &str) -> Result<(), AppError>,
        remove: impl Fn(&str) -> Result<(), AppError>,
    ) -> Result<DatabaseConnection, AppError> {
        let _write = DATABASE_CONNECTION_WRITES
            .lock()
            .map_err(|_| AppError::Custom("数据库连接写入锁不可用".into()))?;
        let record = input_to_record(&input)?;
        let capabilities_json = serde_json::to_string(&record.capabilities)?;
        let password = input.password.as_deref().filter(|value| !value.is_empty());
        let mut staged_account = None;
        let result = db.add_database_connection(
            record.name.trim(),
            record.server_id,
            &record.engine,
            record.host.trim(),
            record.port,
            record.username.trim(),
            record.database_name.trim(),
            record.db_index,
            record.is_prod_protect,
            record.prod_databases.trim(),
            record.prod_db_list.trim(),
            record.ssh_tunnel,
            record.ai_tier.trim(),
            resource_category_name(record.category),
            connection_mode_name(record.connection_mode),
            &capabilities_json,
            &record.driver,
            &record.namespace,
            &record.tls_config,
            request_id,
            |id| {
                // Consul 不接收 IPC 明文，先分配独立引用，由系统凭据管理器配置令牌。
                if password.is_some() || record.engine == "consul" {
                    // 事务回滚后 SQLite 可重用 ID，独立条目避免重试读到清理失败的凭据。
                    versioned_credential_account(id)
                } else {
                    owned_credential_account(id)
                }
            },
            |account| {
                if let Some(password) = password {
                    staged_account = Some(account.to_owned());
                    save(account, password)?;
                }
                Ok(())
            },
        );
        if let (Err(_), Some(account)) = (&result, staged_account) {
            cleanup_credential(&account, &remove);
        }
        // 幂等重放可能返回别的引擎的旧记录，也必须经过当前产品门禁。
        let mut saved = result?;
        if normalize_engine(&saved.engine) == "consul" || record.engine == "consul" {
            consul::ensure_same_target(&saved, &record)?;
            saved.capabilities = effective_capabilities(&saved)?;
        }
        Ok(saved)
    }

    pub fn update(
        db: &Database,
        id: i64,
        input: DatabaseConnectionInput,
    ) -> Result<DatabaseConnection, AppError> {
        Self::update_with_credential_store(db, id, input, save_password, delete_password)
    }

    fn update_with_credential_store(
        db: &Database,
        id: i64,
        input: DatabaseConnectionInput,
        save: impl FnOnce(&str, &str) -> Result<(), AppError>,
        remove: impl Fn(&str) -> Result<(), AppError>,
    ) -> Result<DatabaseConnection, AppError> {
        let _write = DATABASE_CONNECTION_WRITES
            .lock()
            .map_err(|_| AppError::Custom("数据库连接写入锁不可用".into()))?;
        let mut record = input_to_record(&input)?;
        let current = lookup_connection(db, id)?;
        // 引用、账号和 TLS 只属于原引擎与驱动。跨资源变更必须新建独立连接，
        // 即使带新密码也不能触发旧凭据轮换或清理。旧驱动的同引擎编辑保留原标识。
        if normalize_engine(&current.engine) != record.engine {
            return Err(AppError::ResourceInvalidConfig(
                "不能更换已保存连接的引擎，请新建连接".into(),
            ));
        }
        if current.driver != record.driver && record.engine != "dm" {
            // 只允许适配器认可的历史别名，不把未知驱动升级为可用驱动。
            ResourceAdapter::for_connection(&current)?;
            record.driver.clone_from(&current.driver);
        }
        if normalize_engine(&current.engine) == "consul" || record.engine == "consul" {
            consul::ensure_same_target(&current, &record)?;
        }
        if record.engine != "minio" || input.minio_tls_enabled.is_none() {
            record.tls_config.clone_from(&current.tls_config);
        }
        if record.engine == "dm" {
            // Editing a legacy DM row is CRUD-only. Preserve its original mode,
            // driver, and credential reference without enabling its old CLI path.
            record.connection_mode = current.connection_mode;
            record.driver.clone_from(&current.driver);
            record.ssh_tunnel = current.ssh_tunnel;
            record.capabilities = ResourceCapabilities::default();
        } else {
            ResourceParams::from_connection(&record).map_err(legacy_config_error)?;
        }
        if record.engine != "dm" {
            record.capabilities = effective_capabilities(&current)?;
        }
        let capabilities_json = serde_json::to_string(&record.capabilities)?;
        let reference = DatabaseCredentialRef::from_connection(&current)?;
        let new_account =
            if let Some(password) = input.password.as_deref().filter(|value| !value.is_empty()) {
                if !reference.owned {
                    return Err(AppError::ResourceInvalidConfig(
                        "请在系统凭据管理器中修改此连接引用的凭据".into(),
                    ));
                }
                // 写入独立条目后才提交 SQLite 引用。中途失败时，旧引用始终指向旧凭据。
                let account = versioned_credential_account(id);
                if let Err(error) = save(&account, password) {
                    cleanup_credential(&account, &remove);
                    return Err(error);
                }
                Some(account)
            } else {
                None
            };
        // 表单和 input_to_record 会归一化 DM 别名，编辑同一引擎时按原文回写，避免隐式迁移。
        let stored_engine = if record.engine == "dm" && normalize_engine(&current.engine) == "dm" {
            &current.engine
        } else {
            &record.engine
        };
        let updated = db.update_database_connection(
            id,
            record.name.trim(),
            record.server_id,
            stored_engine,
            record.host.trim(),
            record.port,
            record.username.trim(),
            record.database_name.trim(),
            record.db_index,
            record.is_prod_protect,
            record.prod_databases.trim(),
            record.prod_db_list.trim(),
            record.ssh_tunnel,
            record.ai_tier.trim(),
            resource_category_name(record.category),
            connection_mode_name(record.connection_mode),
            &capabilities_json,
            &record.driver,
            &record.namespace,
            new_account.as_deref().unwrap_or(&reference.account),
            &record.tls_config,
        );
        let result = updated.and_then(|record| {
            record.ok_or_else(|| {
                AppError::NotFound(format!("database connection {id} does not exist"))
            })
        });
        if let Some(account) = &new_account {
            if result.is_ok() {
                cleanup_credential(&reference.account, &remove);
            } else {
                cleanup_credential(account, &remove);
            }
        }
        result
    }

    pub fn delete(db: &Database, id: i64) -> Result<bool, AppError> {
        let _write = DATABASE_CONNECTION_WRITES
            .lock()
            .map_err(|_| AppError::Custom("数据库连接写入锁不可用".into()))?;
        let Some(connection) = db.get_database_connection(id)? else {
            return Ok(false);
        };
        if normalize_engine(&connection.engine) == "consul" {
            ResourceAdapter::for_engine("consul")?;
        }
        let deleted = db.delete_database_connection(id)?;
        // 连接只管理自己的条目。其他引用可能由多个资源共享。
        if deleted {
            if let Ok(reference) = DatabaseCredentialRef::from_connection(&connection) {
                if reference.owned {
                    cleanup_credential(&reference.account, &delete_password);
                }
            }
        }
        Ok(deleted)
    }

    pub fn test_draft(
        db: &Database,
        input: DatabaseConnectionInput,
    ) -> Result<DatabaseProbeResult, AppError> {
        Self::test_draft_with(db, input, read_draft_password, get_password, run_probe)
    }

    fn test_draft_with(
        db: &Database,
        input: DatabaseConnectionInput,
        draft_password: impl FnOnce(&str) -> Result<DatabasePassword, AppError>,
        saved_password: impl FnOnce(
            &Database,
            &DatabaseConnection,
        ) -> Result<Option<DatabasePassword>, AppError>,
        probe: impl FnOnce(&Database, &DatabaseConnection, Option<&str>) -> Result<String, AppError>,
    ) -> Result<DatabaseProbeResult, AppError> {
        let mut record = input_to_record(&input)?;
        let started = Instant::now();
        let saved = input
            .connection_id
            .map(|id| lookup_connection(db, id))
            .transpose()?;
        if record.engine == "consul" {
            return Err(AppError::ResourceUnsupported("请先保存 Consul 连接再测试".into()));
        }
        if record.engine == "dm" {
            return Err(AppError::ResourceUnsupported(
                "达梦受控 Agent/helper 当前不可用，无法测试连接；此操作不会回退到 SSH/disql".into(),
            ));
        }
        if let Some(saved) = &saved {
            // 旧版草稿允许携带 connectionId，必须在继承配置和访问任何凭据前核对引擎。
            let saved_engine = normalize_engine(&saved.engine);
            if saved_engine != record.engine {
                return Err(AppError::ResourceInvalidConfig(
                    "草稿引擎与已保存连接的引擎不一致，请检查连接 ID".into(),
                ));
            }
            if saved_engine == "consul" {
                return Err(AppError::ResourceUnsupported("Consul 不支持草稿测试".into()));
            }
            if saved_engine == "dm" {
                return Err(AppError::ResourceUnsupported("已保存的达梦连接不能用于草稿测试".into()));
            }
            // 草稿也会读取旧凭据，不能使用新驱动解释不受支持的旧快照。
            ResourceAdapter::for_connection(saved)?;
            if record.engine != "minio" || input.minio_tls_enabled.is_none() {
                record.tls_config.clone_from(&saved.tls_config);
            }
            if record.engine == "minio" && input.password.as_deref().is_none_or(str::is_empty)
            {
                return Err(AppError::ResourceInvalidConfig(
                    "请使用已保存连接测试 MinIO，或为草稿输入独立凭据".into(),
                ));
            }
            ResourceParams::from_connection(&record).map_err(legacy_config_error)?;
        }
        let password = match input.password.filter(|value| !value.is_empty()) {
            Some(password) if !is_sqlite_engine(&record.engine) => {
                Some(draft_password(&password)?)
            }
            _ => match saved {
                Some(connection) if !is_sqlite_engine(&record.engine) => {
                    saved_password(db, &connection)?
                }
                _ => None,
            },
        };
        let result = probe(db, &record, password.as_deref());
        Ok(probe_result(result, started.elapsed()))
    }

    pub async fn test_saved(db: &Arc<Database>, id: i64) -> Result<DatabaseProbeResult, AppError> {
        // 只限制首次本地查找的排队和取锁，驱动探测仍按各自的规则执行。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut connection = db
            .get_database_connection_until(id, deadline)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("数据库连接 {id} 不存在")))?;
        if normalize_engine(&connection.engine) == "consul" {
            return consul::probe(db, connection).await;
        }
        let db = Arc::clone(db);
        tokio::task::spawn_blocking(move || {
            connection.capabilities = effective_capabilities(&connection)?;
            apply_connection_params(&mut connection)?;
            require_capability(connection.capabilities.test_connection, "测试连接")?;
            let started = Instant::now();
            let result = run_probe(&db, &connection, get_password(&db, &connection)?.as_deref());
            Ok(probe_result(result, started.elapsed()))
        })
        .await
        .map_err(|_| AppError::Custom("数据库测试任务异常结束".into()))?
    }

    pub fn execute_query(
        db: &Database,
        request: DatabaseQueryRequest,
    ) -> Result<DatabaseQueryResult, AppError> {
        Self::execute_query_with(db, request, get_password, Self::dispatch_query)
    }

    fn execute_query_with(
        db: &Database,
        request: DatabaseQueryRequest,
        credential_provider: impl FnOnce(
            &Database,
            &DatabaseConnection,
        ) -> Result<Option<DatabasePassword>, AppError>,
        driver: impl FnOnce(
            &Database,
            &DatabaseConnection,
            Option<&str>,
            &str,
            Option<&str>,
        ) -> Result<DatabaseQueryResult, AppError>,
    ) -> Result<DatabaseQueryResult, AppError> {
        let sql = request.sql.trim();
        if sql.is_empty() {
            return Err(AppError::InvalidInput("SQL 语句不能为空".into()));
        }
        if sql.len() > 1_000_000 {
            return Err(AppError::InvalidInput("SQL 语句不能超过 1 MB".into()));
        }
        let connection = get_connection(db, request.connection_id)?;
        if !is_sql_engine(&connection.engine) {
            return Err(AppError::ResourceUnsupported(
                "当前连接不支持执行 SQL".into(),
            ));
        }
        let capabilities = &connection.capabilities;
        let required = sql_requirements(&connection.engine, sql, !capabilities.execute_write)?;
        if required.execute_read {
            require_capability(capabilities.execute_read, "查询")?;
        }
        if required.schema_mutation {
            require_capability(capabilities.schema_mutation, "修改结构")?;
        }
        if required.execute_write {
            require_capability(capabilities.execute_write, "写入")?;
        }
        let protected_database = if is_sqlite_engine(&connection.engine) {
            Some("main")
        } else {
            request.database_name.as_deref()
        };
        if connection.is_prod_protect
            && is_protected_database(&connection, protected_database)
            && (required.execute_write || required.schema_mutation)
        {
            return Err(AppError::InvalidInput(
                "当前数据库启用了生产保护，仅允许执行查询类 SQL（SELECT/SHOW/DESCRIBE/EXPLAIN）"
                    .into(),
            ));
        }
        // 批次的分类和全部能力检查通过后，才读取凭据并进入驱动。
        let password = credential_provider(db, &connection)?;
        driver(
            db,
            &connection,
            password.as_deref(),
            sql,
            request.database_name.as_deref(),
        )
    }

    fn dispatch_query(
        db: &Database,
        connection: &DatabaseConnection,
        password: Option<&str>,
        sql: &str,
        database_name: Option<&str>,
    ) -> Result<DatabaseQueryResult, AppError> {
        if is_sqlite_engine(&connection.engine) {
            let started = Instant::now();
            let (columns, rows, affected_rows) = execute_sqlite_query(connection, sql)?;
            return Ok(DatabaseQueryResult {
                columns,
                rows,
                affected_rows,
                time_ms: started.elapsed().as_millis() as u64,
            });
        }
        if is_mysql_engine(&connection.engine) {
            let started = Instant::now();
            let (columns, rows, affected_rows) =
                execute_mysql_query(db, connection, password, sql, database_name)?;
            return Ok(DatabaseQueryResult {
                columns,
                rows,
                affected_rows,
                time_ms: started.elapsed().as_millis() as u64,
            });
        }
        if is_oracle_engine(&connection.engine) || is_sqlserver_engine(&connection.engine) {
            let started = Instant::now();
            let (columns, rows, affected_rows) =
                execute_native_sql_query(db, connection, password, sql, database_name)?;
            return Ok(DatabaseQueryResult {
                columns,
                rows,
                affected_rows,
                time_ms: started.elapsed().as_millis() as u64,
            });
        }
        let started = Instant::now();
        let output = execute_remote_sql(db, connection, password, sql, database_name)?;
        let (columns, rows) = parse_tabular_output(&output, sql);
        Ok(DatabaseQueryResult {
            affected_rows: rows.len(),
            columns,
            rows,
            time_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// 列出 SQL 数据库中的库名。数据库名来自远端数据库服务，不再使用前端演示数据。
    pub fn list_sql_databases(db: &Database, id: i64) -> Result<Vec<String>, AppError> {
        let connection = get_connection(db, id)?;
        require_capability(connection.capabilities.list_namespaces, "列出命名空间")?;
        require_capability(connection.capabilities.execute_read, "查询")?;
        if !is_sql_engine(&connection.engine) {
            return Err(AppError::InvalidInput("当前连接不是 SQL 数据库".into()));
        }
        let sql = match normalize_engine(&connection.engine).as_str() {
            "sqlite" => return Ok(vec!["main".to_string()]),
            "oracle" => {
                let service_name = connection.database_name.trim();
                return Ok(if service_name.is_empty() {
                    Vec::new()
                } else {
                    vec![service_name.to_string()]
                });
            }
            "postgresql" => {
                "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname"
            }
            "sqlserver" => "SELECT name FROM sys.databases ORDER BY name",
            _ => "SHOW DATABASES",
        };
        if is_mysql_engine(&connection.engine) {
            let (_, rows, _) = execute_mysql_query(
                db,
                &connection,
                get_password(db, &connection)?.as_deref(),
                sql,
                None,
            )?;
            return Ok(rows
                .into_iter()
                .filter_map(|row| row.into_iter().next())
                .filter(|value| !value.trim().is_empty())
                .collect());
        }
        if is_sqlserver_engine(&connection.engine) {
            let (_, rows, _) = execute_native_sql_query(
                db,
                &connection,
                get_password(db, &connection)?.as_deref(),
                sql,
                None,
            )?;
            return Ok(rows
                .into_iter()
                .filter_map(|row| row.first().cloned())
                .collect());
        }
        let output = execute_remote_sql(
            db,
            &connection,
            get_password(db, &connection)?.as_deref(),
            sql,
            None,
        )?;
        Ok(parse_single_column_output(&output))
    }

    /// 获取当前数据库的表/视图列表，供结构面板展示。
    pub fn list_database_tables(
        db: &Database,
        id: i64,
        database_name: Option<&str>,
    ) -> Result<Vec<DatabaseTableItem>, AppError> {
        let connection = get_connection(db, id)?;
        require_capability(connection.capabilities.execute_read, "查询")?;
        require_capability(connection.capabilities.list_objects, "列出对象")?;
        if !is_sql_engine(&connection.engine) {
            return Err(AppError::InvalidInput("当前连接不是 SQL 数据库".into()));
        }
        let engine = normalize_engine(&connection.engine);
        let sql = match engine.as_str() {
            "sqlite" => "SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view', 'index', 'trigger') AND name NOT LIKE 'sqlite_%' ORDER BY name",
            "postgresql" => "SELECT table_name, table_type FROM information_schema.tables WHERE table_schema NOT IN ('pg_catalog', 'information_schema') UNION ALL SELECT routine_name, routine_type FROM information_schema.routines WHERE routine_schema NOT IN ('pg_catalog', 'information_schema') UNION ALL SELECT trigger_name, 'TRIGGER' FROM information_schema.triggers WHERE trigger_schema NOT IN ('pg_catalog', 'information_schema') UNION ALL SELECT indexname, 'INDEX' FROM pg_indexes WHERE schemaname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1",
            "mysql" | "mariadb" => "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() UNION ALL SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE() UNION ALL SELECT TRIGGER_NAME, 'TRIGGER' FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() UNION ALL SELECT DISTINCT INDEX_NAME, 'INDEX' FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() AND INDEX_NAME <> 'PRIMARY' ORDER BY 1",
            "tidb" => "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME",
            "oracle" => "SELECT object_name, object_type FROM user_objects WHERE object_type IN ('TABLE', 'VIEW', 'PROCEDURE', 'FUNCTION', 'TRIGGER', 'INDEX') ORDER BY object_name",
            "dm" => "SELECT OBJECT_NAME, OBJECT_TYPE FROM USER_OBJECTS WHERE OBJECT_TYPE IN ('TABLE', 'VIEW', 'PROCEDURE', 'FUNCTION', 'TRIGGER', 'INDEX') ORDER BY OBJECT_NAME",
            "sqlserver" => "SELECT TABLE_NAME, TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES UNION ALL SELECT name, CASE type WHEN 'TR' THEN 'TRIGGER' WHEN 'P' THEN 'PROCEDURE' WHEN 'FN' THEN 'FUNCTION' WHEN 'IF' THEN 'FUNCTION' WHEN 'TF' THEN 'FUNCTION' WHEN 'PK' THEN 'INDEX' WHEN 'UQ' THEN 'INDEX' ELSE type_desc END FROM sys.objects WHERE type IN ('TR', 'P', 'FN', 'IF', 'TF', 'PK', 'UQ') ORDER BY 1",
            "clickhouse" => "SHOW TABLES",
            _ => return Err(AppError::InvalidInput("当前连接不支持结构查询".into())),
        };
        if is_sqlite_engine(&connection.engine) {
            let (_, rows, _) = execute_sqlite_query(&connection, sql)?;
            return Ok(rows
                .into_iter()
                .filter_map(|row| {
                    let name = row.first()?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some(DatabaseTableItem {
                        name: name.to_string(),
                        table_type: row.get(1).cloned().unwrap_or_else(|| "table".to_string()),
                    })
                })
                .collect());
        }
        if is_mysql_engine(&connection.engine) {
            let (_, rows, _) = execute_mysql_query(
                db,
                &connection,
                get_password(db, &connection)?.as_deref(),
                sql,
                database_name,
            )?;
            return Ok(rows
                .into_iter()
                .filter_map(|row| {
                    let name = row.first()?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some(DatabaseTableItem {
                        name: name.to_string(),
                        table_type: row.get(1).cloned().unwrap_or_else(|| "TABLE".to_string()),
                    })
                })
                .collect());
        }
        if is_oracle_engine(&connection.engine) || is_sqlserver_engine(&connection.engine) {
            let (_, rows, _) = execute_native_sql_query(
                db,
                &connection,
                get_password(db, &connection)?.as_deref(),
                sql,
                database_name,
            )?;
            return Ok(rows
                .into_iter()
                .filter_map(|row| {
                    let name = row.first()?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some(DatabaseTableItem {
                        name: name.to_string(),
                        table_type: row.get(1).cloned().unwrap_or_else(|| "TABLE".to_string()),
                    })
                })
                .collect());
        }
        let output = execute_remote_sql(
            db,
            &connection,
            get_password(db, &connection)?.as_deref(),
            sql,
            database_name,
        )?;
        let (columns, rows) = parse_tabular_output(&output, sql);
        let name_index = columns
            .iter()
            .position(|column| {
                column.eq_ignore_ascii_case("table_name") || column.eq_ignore_ascii_case("name")
            })
            .unwrap_or(0);
        let type_index = columns
            .iter()
            .position(|column| column.eq_ignore_ascii_case("table_type"))
            .unwrap_or(usize::MAX);
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let name = row.get(name_index)?.trim();
                if name.is_empty() {
                    return None;
                }
                Some(DatabaseTableItem {
                    name: name.to_string(),
                    table_type: row
                        .get(type_index)
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "TABLE".to_string()),
                })
            })
            .collect())
    }

    /// Return column metadata for a table. Identifier values are validated before they are
    /// interpolated because SQL drivers cannot bind table or column names as parameters.
    pub fn list_database_columns(
        db: &Database,
        id: i64,
        database_name: Option<&str>,
        table_name: &str,
    ) -> Result<Vec<DatabaseColumnItem>, AppError> {
        let connection = get_connection(db, id)?;
        require_capability(connection.capabilities.execute_read, "查询")?;
        require_capability(connection.capabilities.inspect_object, "查看对象")?;
        validate_identifier(table_name)?;
        let engine = normalize_engine(&connection.engine);
        let database = database_name.filter(|value| !value.trim().is_empty());
        let query = match engine.as_str() {
            "sqlite" => format!(
                "PRAGMA table_info('{}')",
                table_name.replace('\'', "''")
            ),
            "mysql" | "mariadb" | "tidb" => format!(
                "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, EXTRA, COLUMN_COMMENT FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = {} ORDER BY ORDINAL_POSITION",
                sql_literal(table_name)
            ),
            "postgresql" => format!(
                "SELECT c.column_name, c.data_type, c.is_nullable, c.column_default, CASE WHEN EXISTS (SELECT 1 FROM information_schema.table_constraints tc JOIN information_schema.key_column_usage kcu ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema WHERE tc.constraint_type = 'PRIMARY KEY' AND kcu.table_schema = c.table_schema AND kcu.table_name = c.table_name AND kcu.column_name = c.column_name) THEN 'YES' ELSE 'NO' END, '', '' FROM information_schema.columns c WHERE c.table_schema = 'public' AND c.table_name = {} ORDER BY c.ordinal_position",
                sql_literal(table_name)
            ),
            "oracle" => format!(
                "SELECT c.COLUMN_NAME, c.DATA_TYPE, c.NULLABLE, c.DATA_DEFAULT, CASE WHEN EXISTS (SELECT 1 FROM user_cons_columns ucc JOIN user_constraints uc ON uc.CONSTRAINT_NAME = ucc.CONSTRAINT_NAME WHERE uc.CONSTRAINT_TYPE = 'P' AND ucc.TABLE_NAME = c.TABLE_NAME AND ucc.COLUMN_NAME = c.COLUMN_NAME) THEN 'YES' ELSE 'NO' END, '', cmt.COMMENTS FROM user_tab_columns c LEFT JOIN user_col_comments cmt ON cmt.TABLE_NAME = c.TABLE_NAME AND cmt.COLUMN_NAME = c.COLUMN_NAME WHERE c.TABLE_NAME = UPPER({}) ORDER BY c.COLUMN_ID",
                sql_literal(table_name)
            ),
            "dm" => format!(
                "SELECT c.COLUMN_NAME, c.DATA_TYPE, c.NULLABLE, c.DATA_DEFAULT, CASE WHEN EXISTS (SELECT 1 FROM USER_CONS_COLUMNS ucc JOIN USER_CONSTRAINTS uc ON uc.CONSTRAINT_NAME = ucc.CONSTRAINT_NAME WHERE uc.CONSTRAINT_TYPE = 'P' AND ucc.TABLE_NAME = c.TABLE_NAME AND ucc.COLUMN_NAME = c.COLUMN_NAME) THEN 'YES' ELSE 'NO' END, '', cmt.COMMENTS FROM USER_TAB_COLUMNS c LEFT JOIN USER_COL_COMMENTS cmt ON cmt.TABLE_NAME = c.TABLE_NAME AND cmt.COLUMN_NAME = c.COLUMN_NAME WHERE c.TABLE_NAME = UPPER({}) ORDER BY c.COLUMN_ID",
                sql_literal(table_name)
            ),
            "sqlserver" => format!(
                "SELECT c.name, t.name, CASE WHEN c.is_nullable = 1 THEN 'YES' ELSE 'NO' END, dc.definition, CASE WHEN pk.column_id IS NULL THEN 'NO' ELSE 'YES' END, '', '' FROM sys.columns c JOIN sys.types t ON c.user_type_id = t.user_type_id LEFT JOIN sys.default_constraints dc ON c.default_object_id = dc.object_id LEFT JOIN (SELECT ic.object_id, ic.column_id FROM sys.indexes i JOIN sys.index_columns ic ON i.object_id = ic.object_id AND i.index_id = ic.index_id WHERE i.is_primary_key = 1) pk ON pk.object_id = c.object_id AND pk.column_id = c.column_id WHERE c.object_id = OBJECT_ID({}) ORDER BY c.column_id",
                sql_literal(table_name)
            ),
            "clickhouse" => format!("DESCRIBE TABLE {}", quote_identifier(&engine, table_name)?),
            _ => return Err(AppError::InvalidInput("当前数据库暂不支持表结构查看".into())),
        };
        let (columns, rows, _) = if engine == "sqlite" {
            execute_sqlite_query(&connection, &query)?
        } else if is_mysql_engine(&connection.engine) {
            execute_mysql_query(
                db,
                &connection,
                get_password(db, &connection)?.as_deref(),
                &query,
                database,
            )?
        } else if is_oracle_engine(&connection.engine) || is_sqlserver_engine(&connection.engine) {
            execute_native_sql_query(
                db,
                &connection,
                get_password(db, &connection)?.as_deref(),
                &query,
                database,
            )?
        } else {
            let output = execute_remote_sql(
                db,
                &connection,
                get_password(db, &connection)?.as_deref(),
                &query,
                database,
            )?;
            let (columns, rows) = parse_tabular_output(&output, &query);
            (columns, rows, 0)
        };
        let index = |name: &str| {
            columns
                .iter()
                .position(|value| value.eq_ignore_ascii_case(name))
        };
        let name_index = index("name").or_else(|| index("column_name")).unwrap_or(1);
        let type_index = index("type").or_else(|| index("data_type")).unwrap_or(2);
        let nullable_index = index("notnull")
            .or_else(|| index("is_nullable"))
            .unwrap_or(3);
        let default_index = index("dflt_value").or_else(|| index("column_default"));
        let pk_index = index("pk").or_else(|| index("column_key"));
        let extra_index = index("extra");
        let comment_index = index("column_comment").or_else(|| index("comments"));
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let name = row.get(name_index)?.trim().to_string();
                if name.is_empty() {
                    return None;
                }
                let nullable_value = row.get(nullable_index).map(String::as_str).unwrap_or("YES");
                let primary_value = pk_index
                    .and_then(|i| row.get(i))
                    .map(String::as_str)
                    .unwrap_or("NO");
                let extra = extra_index
                    .and_then(|i| row.get(i))
                    .map(String::as_str)
                    .unwrap_or("");
                Some(DatabaseColumnItem {
                    name,
                    data_type: row
                        .get(type_index)
                        .cloned()
                        .unwrap_or_else(|| "TEXT".into()),
                    nullable: !matches!(
                        nullable_value.trim().to_ascii_uppercase().as_str(),
                        "NO" | "0"
                    ),
                    default_value: default_index
                        .and_then(|i| row.get(i))
                        .cloned()
                        .filter(|v| !v.trim().is_empty()),
                    primary_key: matches!(
                        primary_value.trim().to_ascii_uppercase().as_str(),
                        "YES" | "PRI" | "1"
                    ),
                    auto_increment: extra.to_ascii_lowercase().contains("auto_increment")
                        || extra.to_ascii_lowercase().contains("identity"),
                    comment: comment_index
                        .and_then(|i| row.get(i))
                        .cloned()
                        .filter(|v| !v.trim().is_empty()),
                })
            })
            .collect())
    }

    pub fn add_database_column(
        db: &Database,
        input: DatabaseColumnInput,
    ) -> Result<bool, AppError> {
        let connection = get_connection(db, input.connection_id)?;
        validate_identifier(&input.table_name)?;
        validate_identifier(&input.name)?;
        validate_type(&input.data_type)?;
        if input.name.eq_ignore_ascii_case("rowid") {
            return Err(AppError::InvalidInput("字段名不可使用 rowid".into()));
        }
        let engine = normalize_engine(&connection.engine);
        let table = quote_identifier(&engine, &input.table_name)?;
        let column = quote_identifier(&engine, &input.name)?;
        let nullable = if input.nullable { "NULL" } else { "NOT NULL" };
        let default_clause = input
            .default_value
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .map(|v| format!(" DEFAULT {}", sql_literal(v)))
            .unwrap_or_default();
        let sql = match engine.as_str() {
            "oracle" | "dm" => format!(
                "ALTER TABLE {table} ADD ({column} {} {nullable}{default_clause})",
                input.data_type.trim()
            ),
            _ => format!(
                "ALTER TABLE {table} ADD COLUMN {column} {} {nullable}{default_clause}",
                input.data_type.trim()
            ),
        };
        Self::execute_schema_change(db, &connection, sql, input.database_name.as_deref())
    }

    pub fn drop_database_column(
        db: &Database,
        connection_id: i64,
        database_name: Option<&str>,
        table_name: &str,
        column_name: &str,
    ) -> Result<bool, AppError> {
        let connection = get_connection(db, connection_id)?;
        validate_identifier(table_name)?;
        validate_identifier(column_name)?;
        let engine = normalize_engine(&connection.engine);
        let sql = format!(
            "ALTER TABLE {} DROP COLUMN {}",
            quote_identifier(&engine, table_name)?,
            quote_identifier(&engine, column_name)?
        );
        Self::execute_schema_change(db, &connection, sql, database_name)
    }

    pub fn get_table_ddl(
        db: &Database,
        connection_id: i64,
        database_name: Option<&str>,
        table_name: &str,
    ) -> Result<String, AppError> {
        let connection = get_connection(db, connection_id)?;
        validate_identifier(table_name)?;
        let columns = Self::list_database_columns(db, connection_id, database_name, table_name)?;
        if columns.is_empty() {
            return Err(AppError::NotFound(format!("表 {} 没有字段", table_name)));
        }
        let engine = normalize_engine(&connection.engine);
        let definitions = columns
            .iter()
            .map(|column| {
                let mut definition = format!(
                    "{} {}",
                    quote_identifier(&engine, &column.name).unwrap_or_else(|_| column.name.clone()),
                    column.data_type
                );
                if !column.nullable {
                    definition.push_str(" NOT NULL");
                }
                if let Some(default) = &column.default_value {
                    definition.push_str(&format!(" DEFAULT {}", default));
                }
                if column.auto_increment {
                    definition.push_str(if matches!(engine.as_str(), "mysql" | "mariadb" | "tidb") {
                        " AUTO_INCREMENT"
                    } else {
                        " GENERATED BY DEFAULT AS IDENTITY"
                    });
                }
                definition
            })
            .collect::<Vec<_>>();
        let primary = columns
            .iter()
            .filter(|column| column.primary_key)
            .map(|column| {
                quote_identifier(&engine, &column.name).unwrap_or_else(|_| column.name.clone())
            })
            .collect::<Vec<_>>();
        let mut ddl = format!(
            "CREATE TABLE {} (\n  {}",
            quote_identifier(&engine, table_name)?,
            definitions.join(",\n  ")
        );
        if !primary.is_empty() {
            ddl.push_str(&format!(",\n  PRIMARY KEY ({})", primary.join(", ")));
        }
        ddl.push_str("\n);");
        Ok(ddl)
    }

    fn execute_schema_change(
        db: &Database,
        connection: &DatabaseConnection,
        sql: String,
        database_name: Option<&str>,
    ) -> Result<bool, AppError> {
        require_capability(connection.capabilities.schema_mutation, "修改结构")?;
        let result = Self::execute_query(
            db,
            DatabaseQueryRequest {
                connection_id: connection.id,
                sql,
                database_name: database_name.map(str::to_string),
            },
        )?;
        Ok(result.affected_rows > 0 || result.columns.is_empty())
    }

    pub fn scan_redis_keys(
        db: &Database,
        id: i64,
        pattern: &str,
        position: Option<RedisScanPosition>,
    ) -> Result<RedisKeyPage, AppError> {
        let connection = redis_connection(db, id, false)?;
        let password = get_password(db, &connection)?;
        redis_browser::scan_page(id, pattern, position, password.as_deref(), |args, limit| {
            run_redis_read(db, &connection, password.as_deref(), args, limit)
        })
    }

    pub fn inspect_redis_key(
        db: &Database,
        id: i64,
        key: &str,
    ) -> Result<RedisKeyDetail, AppError> {
        let connection = redis_connection(db, id, true)?;
        let password = get_password(db, &connection)?;
        redis_browser::inspect_key(key, password.as_deref(), |args, limit| {
            run_redis_read(db, &connection, password.as_deref(), args, limit)
        })
    }

    pub fn list_redis_keys(
        db: &Database,
        id: i64,
        pattern: Option<&str>,
        limit: u32,
    ) -> Result<Vec<RedisKeyItem>, AppError> {
        let connection = redis_connection(db, id, false)?;
        let limit = limit.clamp(1, 500);
        let pattern = pattern.unwrap_or("*").trim();
        redis_browser::validate_text(pattern)?;
        let password = get_password(db, &connection)?;
        let args = format!("--scan --pattern {}", shell_quote(pattern));
        let command = redis_command(&connection, password.is_some(), &args, Some(limit));
        let output = bounded_redis_output(
            db,
            &connection,
            password.as_deref(),
            &command,
            redis_browser::SCAN_OUTPUT_LIMIT,
            false,
        )?;
        let output = checked_cli_output("redis", output, &[], 0, password.as_deref())?;
        Ok(output
            .lines()
            .filter(|key| !key.trim().is_empty())
            .take(limit as usize)
            .map(|key| RedisKeyItem {
                key: key.to_string(),
                key_type: "unknown".to_string(),
            })
            .collect())
    }

    pub fn get_redis_value(db: &Database, id: i64, key: &str) -> Result<String, AppError> {
        if key.trim().is_empty() {
            return Err(AppError::InvalidInput("Redis 键不能为空".into()));
        }
        let connection = get_connection(db, id)?;
        require_capability(connection.capabilities.execute_read, "查询")?;
        require_capability(connection.capabilities.inspect_object, "查看对象")?;
        if normalize_engine(&connection.engine) != "redis" {
            return Err(AppError::InvalidInput("当前连接不是 Redis".into()));
        }
        let password = get_password(db, &connection)?;
        read_legacy_redis_value(&connection, password.as_deref(), key, |command| {
            execute_remote(db, &connection, command, password.as_deref())
        })
    }

    pub fn search_cluster_health(db: &Database, id: i64) -> Result<serde_json::Value, AppError> {
        let connection = search_connection(db, id)?;
        let password = get_password(db, &connection)?;
        search_browser::cluster_health(&connection, password.as_deref(), db)
    }

    pub fn list_search_indices(db: &Database, id: i64) -> Result<Vec<SearchIndexItem>, AppError> {
        let connection = search_connection(db, id)?;
        let password = get_password(db, &connection)?;
        search_browser::list_indices(&connection, password.as_deref(), db)
    }

    pub fn get_search_mapping(
        db: &Database,
        id: i64,
        index: &str,
    ) -> Result<serde_json::Value, AppError> {
        let connection = search_connection(db, id)?;
        let password = get_password(db, &connection)?;
        search_browser::mapping(&connection, password.as_deref(), db, index)
    }

    pub fn search_documents(
        db: &Database,
        id: i64,
        index: &str,
        query: &str,
        from: u32,
        size: u32,
    ) -> Result<SearchPage, AppError> {
        let connection = search_connection(db, id)?;
        let password = get_password(db, &connection)?;
        search_browser::search(&connection, password.as_deref(), db, index, query, from, size)
    }

    pub fn list_minio_buckets(db: &Database, id: i64) -> Result<Vec<MinioBucket>, AppError> {
        let connection = minio_connection(db, id, "列出 Bucket", |capabilities| capabilities.list_namespaces)?;
        let secret = get_password(db, &connection)?;
        minio_browser::list_buckets(&connection, secret.as_deref(), db)
    }

    pub fn list_minio_objects(
        db: &Database,
        browses: &MinioBrowses,
        owner: &str,
        id: i64,
        bucket: &str,
        prefix: &str,
        cursor: Option<uuid::Uuid>,
        limit: u16,
    ) -> Result<MinioObjectPage, AppError> {
        let connection = minio_connection(db, id, "列出对象", |capabilities| capabilities.list_objects)?;
        let secret = get_password(db, &connection)?;
        minio_browser::list_objects(
            &connection, secret.as_deref(), db, browses, owner, bucket, prefix, cursor, limit,
        )
    }

    pub fn minio_object_metadata(
        db: &Database,
        id: i64,
        bucket: &str,
        key: &str,
    ) -> Result<MinioObjectMetadata, AppError> {
        let connection = minio_connection(db, id, "查看对象元数据", |capabilities| capabilities.inspect_object)?;
        let secret = get_password(db, &connection)?;
        minio_browser::object_metadata(&connection, secret.as_deref(), db, bucket, key)
    }

    pub fn download_minio_object(
        db: &Database,
        confirmed: &DatabaseConnection,
        bucket: &str,
        key: &str,
        destination: &MinioDownloadTarget,
    ) -> Result<MinioDownloadResult, AppError> {
        let connection = minio_connection(db, confirmed.id, "下载对象", |capabilities| capabilities.export)?;
        if connection.server_id != confirmed.server_id
            || connection.host != confirmed.host
            || connection.port != confirmed.port
            || connection.ssh_tunnel != confirmed.ssh_tunnel
            || connection.tls_config != confirmed.tls_config
            || connection.namespace != confirmed.namespace
            || connection.username != confirmed.username
            || connection.credentials_ref != confirmed.credentials_ref
        {
            return Err(AppError::ResourceInvalidConfig("MinIO 连接已修改，请重新发起下载".into()));
        }
        let secret = get_password(db, &connection)?;
        minio_browser::download_object(&connection, secret.as_deref(), db, bucket, key, destination)
    }

    pub fn prepare_minio_download(db: &Database, id: i64, bucket: &str, key: &str) -> Result<DatabaseConnection, AppError> {
        minio_browser::validate_object(bucket, key)?;
        minio_connection(db, id, "下载对象", |capabilities| capabilities.export)
    }

    pub fn browse_mongo(
        db: &Database,
        exports: &MongoExports,
        owner: &str,
        id: i64,
        target: MongoBrowseTarget,
        cursor: Option<u32>,
        limit: Option<u32>,
    ) -> Result<MongoBrowsePage, AppError> {
        let documents = matches!(target, MongoBrowseTarget::Documents { .. });
        let selection = documents.then(|| exports.begin(owner)).transpose()?;
        let connection = mongo_connection(db, id)?;
        check_mongo_scope(&connection, &target)?;
        let password = get_password(db, &connection)?;
        let mut page = mongo_browser::browse(target, limit, cursor, password.as_deref(), |expression| {
            run_mongo_read(db, &connection, password.as_deref(), expression)
        })?;
        if let Some(token) = selection.filter(|_| connection.capabilities.export && !page.items.is_empty()) {
            exports.remember(owner, token, connection, &mut page)?;
        } else {
            mongo_browser::check_ipc_response(&page)?;
        }
        Ok(page)
    }

    pub fn prepare_mongo_export(
        db: &Database,
        exports: &MongoExports,
        owner: &str,
        id: i64,
        token: uuid::Uuid,
    ) -> Result<Arc<MongoExportPage>, AppError> {
        let connection = mongo_connection(db, id)?;
        require_capability(connection.capabilities.export, "导出当前页")?;
        exports.get(owner, &connection, token)
    }

    pub fn save_mongo_export(
        db: &Database,
        exports: &MongoExports,
        owner: &str,
        id: i64,
        token: uuid::Uuid,
        page: &Arc<MongoExportPage>,
        target: &MongoExportTarget,
    ) -> Result<usize, AppError> {
        let _writes = DATABASE_CONNECTION_WRITES.lock()
            .map_err(|_| AppError::Custom("数据库连接状态不可用".into()))?;
        let connection = mongo_connection(db, id)?;
        require_capability(connection.capabilities.export, "导出当前页")?;
        exports.save_current(owner, &connection, token, page, target)
    }

    pub fn list_mongo_collections(
        db: &Database,
        id: i64,
    ) -> Result<Vec<MongoCollectionItem>, AppError> {
        let connection = mongo_connection(db, id)?;
        require_capability(connection.capabilities.list_objects, "列出对象")?;
        let password = get_password(db, &connection)?;
        mongo_browser::legacy_collections(password.as_deref(), |expression| {
            run_mongo_read(db, &connection, password.as_deref(), expression)
        })
    }

    pub fn query_mongo_collection(
        db: &Database,
        id: i64,
        collection: &str,
        limit: u32,
    ) -> Result<String, AppError> {
        let connection = mongo_connection(db, id)?;
        let password = get_password(db, &connection)?;
        mongo_browser::legacy_documents(
            collection,
            limit,
            password.as_deref(),
            |expression| run_mongo_read(db, &connection, password.as_deref(), expression),
        )
    }
}

fn is_sql_engine(engine: &str) -> bool {
    matches!(
        normalize_engine(engine).as_str(),
        "sqlite" | "mysql" | "mariadb" | "tidb" | "postgresql" | "oracle" | "sqlserver" | "clickhouse" | "dm"
    )
}

fn search_connection(db: &Database, id: i64) -> Result<DatabaseConnection, AppError> {
    let connection = get_connection(db, id)?;
    if !matches!(normalize_engine(&connection.engine).as_str(), "elasticsearch" | "opensearch") {
        return Err(AppError::InvalidInput("当前连接不是 Elasticsearch/OpenSearch".into()));
    }
    require_capability(connection.capabilities.execute_read, "搜索")?;
    Ok(connection)
}

fn minio_connection(
    db: &Database,
    id: i64,
    operation: &str,
    supported: impl FnOnce(&crate::models::ResourceCapabilities) -> bool,
) -> Result<DatabaseConnection, AppError> {
    let connection = get_connection(db, id)?;
    if normalize_engine(&connection.engine) != "minio" {
        return Err(AppError::InvalidInput("当前连接不是 MinIO".into()));
    }
    if !supported(&connection.capabilities) {
        return Err(AppError::ResourceUnsupported(format!("当前 MinIO 连接未启用{operation}能力")));
    }
    require_capability(connection.capabilities.execute_read, "MinIO 只读操作")?;
    Ok(connection)
}

fn is_sqlite_engine(engine: &str) -> bool {
    normalize_engine(engine) == "sqlite"
}

fn is_mysql_engine(engine: &str) -> bool {
    matches!(normalize_engine(engine).as_str(), "mysql" | "mariadb" | "tidb")
}

fn is_oracle_engine(engine: &str) -> bool {
    normalize_engine(engine) == "oracle"
}

fn is_sqlserver_engine(engine: &str) -> bool {
    normalize_engine(engine) == "sqlserver"
}

fn is_protected_database(connection: &DatabaseConnection, database_name: Option<&str>) -> bool {
    let configured = connection
        .prod_databases
        .split([',', '\n', ';'])
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    configured.is_empty()
        || database_name
            .or_else(|| Some(connection.database_name.as_str()))
            .is_some_and(|database| {
                configured
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(database))
            })
}

fn input_to_record(input: &DatabaseConnectionInput) -> Result<DatabaseConnection, AppError> {
    let engine = normalize_engine(&input.engine);
    let adapter = if engine == "consul" {
        ResourceAdapter::for_engine(&engine)?
    } else {
        ResourceAdapter::for_engine(&engine).map_err(legacy_config_error)?
    };
    let mut record = DatabaseConnection {
        id: 0,
        name: input.name.trim().into(),
        server_id: input.server_id,
        category: adapter.category,
        connection_mode: adapter.mode,
        capabilities: adapter.capabilities,
        engine,
        host: input.host.trim().into(),
        port: input.port,
        username: input.username.trim().into(),
        database_name: input.database_name.trim().into(),
        db_index: input.db_index,
        is_prod_protect: input.is_prod_protect,
        prod_databases: input.prod_databases.trim().into(),
        prod_db_list: input.prod_db_list.trim().into(),
        ssh_tunnel: input.ssh_tunnel,
        ai_tier: input.ai_tier.trim().into(),
        created_at: String::new(),
        updated_at: String::new(),
        driver: adapter.driver.into(),
        namespace: input.database_name.trim().into(),
        credentials_ref: String::new(),
        tls_config: "{}".into(),
    };
    if record.engine == "consul" {
        consul::configure(input, &mut record)?;
    }
    if let Some(enabled) = input.minio_tls_enabled.filter(|_| record.engine == "minio") {
        record.tls_config = serde_json::json!({ "enabled": enabled }).to_string();
    }
    if record.engine != "dm" {
        apply_connection_params(&mut record).map_err(legacy_config_error)?;
    }
    Ok(record)
}

fn legacy_config_error(error: AppError) -> AppError {
    match error {
        AppError::ResourceInvalidConfig(message) | AppError::ResourceUnsupported(message) => {
            AppError::InvalidInput(message)
        }
        error => error,
    }
}

fn resource_category_name(category: ResourceCategory) -> &'static str {
    match category {
        ResourceCategory::Sql => "sql",
        ResourceCategory::KeyValue => "key-value",
        ResourceCategory::Document => "document",
        ResourceCategory::Search => "search",
        ResourceCategory::MessageQueue => "message-queue",
        ResourceCategory::ObjectStorage => "object-storage",
    }
}

fn connection_mode_name(mode: ConnectionMode) -> &'static str {
    match mode {
        ConnectionMode::Native => "native",
        ConnectionMode::RemoteCli => "remote-cli",
        ConnectionMode::Agent => "agent",
    }
}

fn lookup_connection(db: &Database, id: i64) -> Result<DatabaseConnection, AppError> {
    db.get_database_connection(id)?
        .ok_or_else(|| AppError::NotFound(format!("数据库连接 {id} 不存在")))
}

fn get_connection(db: &Database, id: i64) -> Result<DatabaseConnection, AppError> {
    let mut connection = lookup_connection(db, id)?;
    connection.capabilities = effective_capabilities(&connection)?;
    apply_connection_params(&mut connection)?;
    Ok(connection)
}

fn apply_connection_params(connection: &mut DatabaseConnection) -> Result<(), AppError> {
    let params = ResourceParams::from_connection(connection)?;
    let host = match params.route {
        ResourceRoute::LocalFile => connection.host.trim(),
        ResourceRoute::Direct { host, .. } => host,
        ResourceRoute::SshTunnel(target) | ResourceRoute::RemoteCli(target) => target.host,
    };
    let host = host.to_string();
    let namespace = params.namespace.to_string();
    connection.host = host;
    connection.database_name = namespace;
    Ok(())
}

fn owned_credential_account(id: i64) -> String {
    format!("database-{id}")
}

fn versioned_credential_account(id: i64) -> String {
    format!("{}-{}", owned_credential_account(id), uuid::Uuid::new_v4())
}

struct DatabaseCredentialRef {
    account: String,
    owned: bool,
    required: bool,
}

impl DatabaseCredentialRef {
    fn from_connection(connection: &DatabaseConnection) -> Result<Self, AppError> {
        let owned = owned_credential_account(connection.id);
        let account = connection.credentials_ref.trim();
        if account.is_empty() || account == owned {
            return Ok(Self {
                account: owned,
                owned: true,
                required: false,
            });
        }
        if let Some(version) = account.strip_prefix(&format!("{owned}-")) {
            if uuid::Uuid::parse_str(version).is_ok() {
                return Ok(Self {
                    account: account.into(),
                    owned: true,
                    required: true,
                });
            }
        }
        // 旧条目按连接 ID 隔离。显式引用使用独立前缀，避免读取其他连接的旧条目。
        if !account.starts_with("resource-")
            || account.len() <= "resource-".len()
            || account.len() > 128
            || !account
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(AppError::ResourceInvalidConfig(
                "数据库凭据引用格式无效".into(),
            ));
        }
        Ok(Self {
            account: account.into(),
            owned: false,
            required: true,
        })
    }

    fn read(&self) -> Result<Option<DatabasePassword>, AppError> {
        read_password(&entry_for(&self.account)?, self.required)
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn entry_for(account: &str) -> Result<Entry, AppError> {
    #[cfg(all(test, feature = "consul-product"))]
    if let Some(entry) = consul::tests::fixture_entry(account) {
        return entry;
    }
    Entry::new(DATABASE_CREDENTIAL_SERVICE, account)
        .map_err(|_| AppError::Custom("访问数据库系统凭据失败".into()))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn entry_for(_account: &str) -> Result<Entry, AppError> {
    Err(AppError::ResourceUnsupported(
        "当前平台缺少数据库系统凭据后端".into(),
    ))
}

fn write_password(entry: &Entry, password: &str) -> Result<(), AppError> {
    #[derive(serde::Serialize)]
    struct Payload<'a> {
        password: &'a str,
    }
    // 最长转义为六字节，预分配以避免序列化扩容时释放未清理的半份 JSON。
    let mut payload = Zeroizing::new(Vec::with_capacity(16 + 6 * password.len()));
    serde_json::to_writer(&mut *payload, &Payload { password })?;
    let json =
        std::str::from_utf8(&payload).map_err(|_| AppError::Custom("数据库凭据编码失败".into()))?;
    entry
        .set_password(json)
        .map_err(|_| AppError::Custom("保存数据库系统凭据失败".into()))
}

fn save_password(account: &str, password: &str) -> Result<(), AppError> {
    write_password(&entry_for(account)?, password)
}

fn get_password(
    db: &Database,
    connection: &DatabaseConnection,
) -> Result<Option<DatabasePassword>, AppError> {
    let engine = normalize_engine(&connection.engine);
    // MQTT 凭据只允许由宿主绑定到已批准的快照，通用探测和查询不能代读。
    if engine == "mqtt" {
        return Err(AppError::ResourceUnsupported(
            "MQTT 不支持通用凭据读取".into(),
        ));
    }
    if engine == "consul" {
        return Err(AppError::ResourceUnsupported("Consul 仅允许专用只读请求".into()));
    }
    if is_sqlite_engine(&connection.engine) {
        return Ok(None);
    }
    let _write = DATABASE_CONNECTION_WRITES
        .lock()
        .map_err(|_| AppError::Custom("数据库连接写入锁不可用".into()))?;
    // 查询可能在轮换前读到旧配置，避免将新密码用于旧目标或因旧条目被清理而无密码重试。
    let saved = lookup_connection(db, connection.id)?;
    if saved.credentials_ref != connection.credentials_ref
        || normalize_engine(&saved.engine) != normalize_engine(&connection.engine)
        || saved.driver != connection.driver
    {
        return Err(AppError::ResourceAuthRequired(
            "数据库凭据已更新，请重试当前操作".into(),
        ));
    }
    DatabaseCredentialRef::from_connection(connection)?.read()
}

fn read_password(entry: &Entry, required: bool) -> Result<Option<DatabasePassword>, AppError> {
    decode_password(entry.get_password(), required)
}

fn decode_password(
    payload: Result<String, KeyringError>,
    required: bool,
) -> Result<Option<DatabasePassword>, AppError> {
    let missing = || AppError::ResourceAuthRequired("数据库凭据缺失或无效，请重新设置凭据".into());
    match payload {
        Ok(payload) => {
            let credential = parse_credential(&mut Zeroizing::new(payload))?;
            if credential.password.is_empty() {
                return if required { Err(missing()) } else { Ok(None) };
            }
            Ok(Some(credential.password))
        }
        // 旧连接允许无密码登录，例如 Redis 或使用本地信任认证的 PostgreSQL。
        Err(KeyringError::NoEntry) if !required => Ok(None),
        Err(KeyringError::BadEncoding(mut bytes)) => {
            bytes.zeroize();
            Err(missing())
        }
        Err(KeyringError::NoEntry) => Err(missing()),
        Err(_) => Err(AppError::Custom("读取数据库系统凭据失败".into())),
    }
}

fn parse_credential(payload: &mut Zeroizing<String>) -> Result<DatabaseCredential, AppError> {
    // 不让解析异常携带原文。先擦除 JSON，再处理成功、空密码、坏格式等分支。
    let parsed = serde_json::from_str(payload);
    payload.zeroize();
    parsed
        .map_err(|_| AppError::ResourceAuthRequired("数据库凭据缺失或无效，请重新设置凭据".into()))
}

fn read_draft_password(password: &str) -> Result<DatabasePassword, AppError> {
    // 旧命令支持先测试再保存。使用独立临时条目，避免覆盖已保存凭据。
    let entry = entry_for(&format!("draft-{}", uuid::Uuid::new_v4()))?;
    let result = write_password(&entry, password).and_then(|()| {
        read_password(&entry, true)?
            .ok_or_else(|| AppError::ResourceAuthRequired("数据库测试凭据缺失".into()))
    });
    remove_password(&entry)?;
    result
}

fn delete_password(account: &str) -> Result<(), AppError> {
    remove_password(&entry_for(account)?)
}

fn cleanup_credential(account: &str, remove: &impl Fn(&str) -> Result<(), AppError>) {
    if remove(account).is_err() {
        log::warn!("清理已解除引用的数据库凭据失败");
    }
}

fn remove_password(entry: &Entry) -> Result<(), AppError> {
    match entry.delete_credential() {
        Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
        Err(_) => Err(AppError::Custom("删除数据库系统凭据失败".into())),
    }
}

fn probe_result(result: Result<String, AppError>, elapsed: Duration) -> DatabaseProbeResult {
    let error_code = match &result {
        Err(AppError::RemoteDatabase(failure)) => Some(failure.code()),
        _ => None,
    };
    DatabaseProbeResult {
        ok: result.is_ok(),
        message: result
            .map(|output| output.trim().to_string())
            .unwrap_or_else(|error| error.to_string()),
        latency_ms: Some(elapsed.as_millis() as u64),
        error_code,
    }
}

fn run_probe(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
) -> Result<String, AppError> {
    require_capability(connection.capabilities.test_connection, "测试连接")?;
    // 测试连接也可能从独立后台线程进入，不能只依赖 Tauri 启动钩子。
    ensure_rustls_provider();
    if is_sqlite_engine(&connection.engine) {
        execute_sqlite_query(connection, "SELECT 1")?;
        return Ok("SQLite 数据库文件连接成功".to_string());
    }
    if is_mysql_engine(&connection.engine) {
        execute_mysql_query(db, connection, password, "SELECT 1", None)?;
        return Ok(if normalize_engine(&connection.engine) == "tidb" {
            "TiDB 连接成功（MySQL 协议兼容）".to_string()
        } else {
            "MySQL/MariaDB 连接成功".to_string()
        });
    }
    if is_oracle_engine(&connection.engine) || is_sqlserver_engine(&connection.engine) {
        execute_native_sql_query(db, connection, password, "SELECT 1", None)?;
        return Ok(format!(
            "{} 连接成功",
            display_database_engine(&connection.engine)
        ));
    }
    if matches!(normalize_engine(&connection.engine).as_str(), "elasticsearch" | "opensearch") {
        search_browser::cluster_health(connection, password, db)?;
        return Ok(format!("{} 连接成功", display_database_engine(&connection.engine)));
    }
    if normalize_engine(&connection.engine) == "minio" {
        minio_browser::test_connection(connection, password, db)?;
        return Ok("MinIO 连接成功".to_string());
    }
    match normalize_engine(&connection.engine).as_str() {
        "redis" => {
            let command = redis_command(connection, password.is_some(), "PING", None);
            execute_remote(db, connection, &command, password)?;
        }
        "mongodb" => {
            let command = mongo_command(
                connection,
                "db.runCommand({ ping: 1 }).ok",
                password.is_some(),
            )?;
            execute_remote(db, connection, &command, password)?;
        }
        _ => {
            execute_remote_sql(db, connection, password, "SELECT 1", None)?;
        }
    }
    Ok("远程数据库连接成功".into())
}

fn execute_remote_sql(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
    sql: &str,
    database_name: Option<&str>,
) -> Result<String, AppError> {
    let command = build_sql_command(connection, password.is_some(), sql, database_name)?;
    execute_remote(db, connection, &command, password)
}

fn build_sql_command(
    connection: &DatabaseConnection,
    prompt: bool,
    sql: &str,
    database_name: Option<&str>,
) -> Result<String, AppError> {
    let database = database_name
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&connection.database_name);
    let host = shell_quote(&connection.host);
    let user = shell_quote(&connection.username);
    let sql = sql.to_string();
    let port = connection.port;
    match normalize_engine(&connection.engine).as_str() {
        "postgresql" => {
            let prompt = if prompt { "-W" } else { "-w" };
            let database = if database.is_empty() {
                "postgres"
            } else {
                database
            };
            if database.contains('\0') {
                return Err(AppError::InvalidInput(
                    "PostgreSQL 库名不能包含空字符".into(),
                ));
            }
            // libpq 只展开外层连接参数。将库名放入唯一的 dbname 字段，再对整个参数做 shell 引号处理。
            let database = database.replace('\\', "\\\\").replace('\'', "\\'");
            let database = shell_quote(&format!("dbname='{database}'"));
            Ok(format!(
                "psql -X {prompt} -A -F '\t' -P footer=off -h {host} -p {port} -U {user} --dbname={database} -c {}",
                shell_quote(&sql)
            ))
        }
        "clickhouse" => {
            let prompt = if prompt { "--ask-password" } else { "" };
            Ok(format!(
                "clickhouse-client --host {host} --port {port} --user {user} {prompt} --format TSVWithNames --query {}",
                shell_quote(&sql)
            ))
        }
        _ => Err(AppError::InvalidInput(
            "SQL CLI unavailable for this engine".into(),
        )),
    }
}

fn mongo_connection(db: &Database, id: i64) -> Result<DatabaseConnection, AppError> {
    let connection = get_connection(db, id)?;
    if normalize_engine(&connection.engine) != "mongodb" {
        return Err(AppError::InvalidInput("当前连接不是 MongoDB".into()));
    }
    require_capability(connection.capabilities.execute_read, "查询")?;
    Ok(connection)
}

fn check_mongo_scope(
    connection: &DatabaseConnection,
    target: &MongoBrowseTarget,
) -> Result<(), AppError> {
    let capabilities = &connection.capabilities;
    let configured = if connection.database_name.is_empty() {
        "test"
    } else {
        connection.database_name.as_str()
    };
    match target {
        MongoBrowseTarget::Databases => {
            require_capability(capabilities.list_namespaces, "列出数据库")
        }
        MongoBrowseTarget::Collections { database } => {
            require_capability(capabilities.list_objects, "列出集合")?;
            require_capability(
                database == configured || capabilities.list_namespaces,
                "浏览未配置的数据库",
            )
        }
        MongoBrowseTarget::Documents { database, .. } => require_capability(
            database == configured || capabilities.list_namespaces,
            "浏览未配置的数据库",
        ),
    }
}

fn run_mongo_read(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
    expression: &str,
) -> Result<String, AppError> {
    let command = mongo_command(connection, expression, password.is_some())?;
    let (stdout, stderr, status) = execute_remote_output(
        db,
        connection,
        &command,
        password,
        Some(CliOutputLimit::Mongo),
    )?;
    // 先解析 JSON 再脱敏，避免转义形式的密码漏过或替换破坏 JSON 结构。
    checked_cli_output("mongodb", stdout, &stderr, status, None).map_err(AppError::from)
}

fn mongo_command(
    connection: &DatabaseConnection,
    expression: &str,
    prompt: bool,
) -> Result<String, AppError> {
    if prompt && connection.username.trim().is_empty() {
        return Err(AppError::ResourceInvalidConfig(
            "MongoDB 密码认证需要用户名".into(),
        ));
    }
    let mut command = format!(
        "mongosh --quiet --norc --eval {} --host {} --port {}",
        shell_quote(expression),
        shell_quote(&connection.host),
        connection.port,
    );
    // 仅传用户名时，mongosh 会从 stdin 读取密码。
    if !connection.username.trim().is_empty() {
        command.push_str(&format!(
            " --username {}",
            shell_quote(&connection.username)
        ));
    }
    if !connection.database_name.trim().is_empty() {
        command.push_str(&format!(
            " --authenticationDatabase {}",
            shell_quote(&connection.database_name)
        ));
    }
    Ok(command)
}

fn redis_command(
    connection: &DatabaseConnection,
    prompt: bool,
    args: &str,
    limit: Option<u32>,
) -> String {
    let host = shell_quote(&connection.host);
    let prompt = if prompt { "--askpass" } else { "" };
    let mut command = format!(
        "redis-cli {prompt} -e -h {host} -p {} -n {} {args}",
        connection.port, connection.db_index
    );
    if let Some(limit) = limit {
        // 达到上限后停止扫描，保留 CLI 的实际错误状态。
        let pipeline = format!(
            "{command} | head -n {limit}; status=(\"${{PIPESTATUS[@]}}\"); \
             test \"${{status[1]}}\" = 0 && {{ test \"${{status[0]}}\" = 0 || test \"${{status[0]}}\" = 141; }}"
        );
        command = format!("bash -c {}", shell_quote(&pipeline));
    }
    command
}

fn redis_connection(db: &Database, id: i64, inspect: bool) -> Result<DatabaseConnection, AppError> {
    let connection = get_connection(db, id)?;
    if normalize_engine(&connection.engine) != "redis" {
        return Err(AppError::InvalidInput("当前连接不是 Redis".into()));
    }
    require_capability(connection.capabilities.execute_read, "查询")?;
    if inspect {
        require_capability(connection.capabilities.inspect_object, "查看对象")?;
    } else {
        require_capability(connection.capabilities.list_objects, "列出对象")?;
    }
    Ok(connection)
}

fn run_redis_read(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
    args: &str,
    output_limit: usize,
) -> Result<Vec<u8>, AppError> {
    let command = redis_command(connection, password.is_some(), args, None);
    bounded_redis_output(
        db,
        connection,
        password,
        &command,
        output_limit,
        args.starts_with("--json SCAN "),
    )
}

fn read_legacy_redis_value(
    connection: &DatabaseConnection,
    password: Option<&str>,
    key: &str,
    run: impl FnOnce(&str) -> Result<String, AppError>,
) -> Result<String, AppError> {
    let args = format!("--raw GET {}", shell_quote(key));
    let command = redis_command(connection, password.is_some(), &args, None);
    run(&command)
}

fn bounded_redis_output(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
    command: &str,
    output_limit: usize,
    json_scan: bool,
) -> Result<Vec<u8>, AppError> {
    let (stdout, stderr, status) = execute_remote_output(
        db,
        connection,
        command,
        password,
        Some(CliOutputLimit::Redis(output_limit)),
    )?;
    check_redis_cli_status(&stderr, status, json_scan)?;
    Ok(stdout)
}

fn check_redis_cli_status(stderr: &[u8], status: i32, json_scan: bool) -> Result<(), AppError> {
    // 仅识别扫描实际使用的选项，认证失败保持既有错误优先级。
    match checked_cli_output("redis", Vec::new(), stderr, status, None) {
        Err(RemoteDatabaseFailure::UnknownCliExit)
            if json_scan && redis_browser::rejects_json_option(stderr) =>
        {
            Err(RemoteDatabaseFailure::RedisJsonUnsupported.into())
        }
        result => result.map(|_| ()).map_err(AppError::from),
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn validate_identifier(value: &str) -> Result<(), AppError> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 128
        || !value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '$' | '.')
        })
    {
        return Err(AppError::InvalidInput(
            "表名和字段名只能包含字母、数字、下划线或点".into(),
        ));
    }
    Ok(())
}

fn validate_type(value: &str) -> Result<(), AppError> {
    let value = value.trim();
    if value.is_empty() || value.len() > 128 || value.contains(';') || value.contains('\0') {
        return Err(AppError::InvalidInput("字段类型无效".into()));
    }
    if !value.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(character, '_' | '(' | ')' | ',' | ' ' | '[' | ']')
    }) {
        return Err(AppError::InvalidInput("字段类型包含不支持的字符".into()));
    }
    Ok(())
}

fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn quote_identifier(engine: &str, value: &str) -> Result<String, AppError> {
    validate_identifier(value)?;
    let quote = match engine {
        "mysql" | "mariadb" | "tidb" => '`',
        "sqlserver" => '[',
        _ => '"',
    };
    if quote == '[' {
        Ok(format!("[{}]", value.replace(']', "]]")))
    } else {
        Ok(format!(
            "{quote}{}{quote}",
            value.replace(quote, &format!("{quote}{quote}"))
        ))
    }
}

fn display_database_engine(engine: &str) -> &'static str {
    match normalize_engine(engine).as_str() {
        "oracle" => "Oracle",
        "sqlserver" => "SQL Server",
        "dm" => "达梦 DM",
        _ => "SQL 数据库",
    }
}

fn execute_native_sql_query(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
    sql: &str,
    database_name: Option<&str>,
) -> Result<(Vec<String>, Vec<Vec<String>>, usize), AppError> {
    if is_oracle_engine(&connection.engine) {
        execute_oracle_query(db, connection, password, sql)
    } else {
        execute_sqlserver_query(db, connection, password, sql, database_name)
    }
}

fn execute_oracle_query(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
    sql: &str,
) -> Result<(Vec<String>, Vec<Vec<String>>, usize), AppError> {
    ensure_rustls_provider();
    let password = password.unwrap_or_default().to_string();
    let NativeEndpoint {
        host, port, tunnel, ..
    } = native_endpoint(db, connection)?;
    let service_name = connection.database_name.clone();
    let username = connection.username.clone();
    let sql = sql.to_string();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| AppError::Custom(format!("初始化 Oracle 驱动失败: {error}")))?;
    let result = runtime.block_on(async move {
        let config = oracle_rs::Config::new(host, port, service_name, username, password);
        let client = oracle_rs::Connection::connect_with_config(config)
            .await
            .map_err(|error| format!("Oracle 连接失败: {error}"))?;
        let mut result = client
            .query(&sql, &[])
            .await
            .map_err(|error| format!("Oracle 查询失败: {error}"))?;
        let columns = result
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect();
        while result.has_more_rows {
            let next = client
                .fetch_more(result.cursor_id, &result.columns, 100)
                .await
                .map_err(|error| format!("读取 Oracle 后续结果失败: {error}"))?;
            result.rows.extend(next.rows);
            result.has_more_rows = next.has_more_rows;
        }
        let rows = result
            .rows
            .iter()
            .map(|row| {
                row.values()
                    .iter()
                    .map(|value| {
                        if value.is_null() {
                            String::new()
                        } else {
                            value.to_string()
                        }
                    })
                    .collect()
            })
            .collect::<Vec<Vec<String>>>();
        let affected = result.rows_affected as usize;
        let _ = client.close().await;
        Ok::<_, String>((columns, rows, affected))
    });
    drop(tunnel);
    result.map_err(AppError::Custom)
}

fn execute_sqlserver_query(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
    sql: &str,
    database_name: Option<&str>,
) -> Result<(Vec<String>, Vec<Vec<String>>, usize), AppError> {
    ensure_rustls_provider();
    let password = password.unwrap_or_default().to_string();
    let NativeEndpoint {
        host,
        port,
        tunnel,
        tls,
    } = native_endpoint(db, connection)?;
    let database = database_name
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&connection.database_name)
        .to_string();
    let username = connection.username.clone();
    let sql = sql.to_string();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| AppError::Custom(format!("初始化 SQL Server 驱动失败: {error}")))?;
    let result = runtime.block_on(async move {
        let mut config = SqlServerConfig::new();
        config.host(host);
        config.port(port);
        config.authentication(AuthMethod::sql_server(username, password));
        match tls {
            TlsMode::Disabled => config.encryption(EncryptionLevel::NotSupported),
            TlsMode::Required { verify: false } => {
                config.encryption(EncryptionLevel::Required);
                config.trust_cert();
            }
            TlsMode::DriverDefault | TlsMode::Required { verify: true } => {
                config.encryption(EncryptionLevel::Required);
                config.trust_webpki_roots();
                if tls == (TlsMode::Required { verify: true }) {
                    config.hostname_in_certificate(&connection.host);
                }
            }
        }
        if !database.is_empty() {
            config.database(database);
        }
        let tcp = TokioTcpStream::connect((host, port))
            .await
            .map_err(|error| format!("SQL Server 网络连接失败: {error}"))?;
        tcp.set_nodelay(true)
            .map_err(|error| format!("SQL Server 网络配置失败: {error}"))?;
        let mut client = SqlServerClient::connect(config, tcp.compat_write())
            .await
            .map_err(|error| format!("SQL Server 登录失败: {error}"))?;
        if !sql_returns_rows(&sql) {
            let affected = client
                .execute(sql, &[])
                .await
                .map_err(|error| format!("SQL Server 执行失败: {error}"))?
                .total() as usize;
            return Ok((Vec::new(), Vec::new(), affected));
        }
        let mut stream = client
            .simple_query(sql)
            .await
            .map_err(|error| format!("SQL Server 查询失败: {error}"))?;
        let columns: Vec<String> = stream
            .columns()
            .await
            .map_err(|error| format!("读取 SQL Server 列信息失败: {error}"))?
            .unwrap_or_default()
            .iter()
            .map(|column| column.name().to_string())
            .collect();
        let rows = stream
            .into_first_result()
            .await
            .map_err(|error| format!("读取 SQL Server 查询结果失败: {error}"))?;
        let mut values = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut row_values = Vec::with_capacity(columns.len());
            for index in 0..columns.len() {
                let value = row
                    .get_column_data(index)
                    .map_err(|error| format!("读取 SQL Server 字段失败: {error}"))?;
                row_values.push(sqlserver_value_to_string(value));
            }
            values.push(row_values);
        }
        Ok::<_, String>((columns, values, rows.len()))
    });
    drop(tunnel);
    result.map_err(AppError::Custom)
}

fn sqlserver_value_to_string(value: &tiberius::ColumnData<'_>) -> String {
    use tiberius::ColumnData;
    match value {
        ColumnData::U8(Some(value)) => value.to_string(),
        ColumnData::I16(Some(value)) => value.to_string(),
        ColumnData::I32(Some(value)) => value.to_string(),
        ColumnData::I64(Some(value)) => value.to_string(),
        ColumnData::F32(Some(value)) => value.to_string(),
        ColumnData::F64(Some(value)) => value.to_string(),
        ColumnData::Bit(Some(value)) => value.to_string(),
        ColumnData::String(Some(value)) => value.to_string(),
        ColumnData::Guid(Some(value)) => value.to_string(),
        ColumnData::Binary(Some(value)) => value.iter().map(|byte| format!("{byte:02x}")).collect(),
        ColumnData::Numeric(Some(value)) => value.to_string(),
        ColumnData::Xml(Some(value)) => format!("{value:?}"),
        ColumnData::DateTime(Some(value)) => format!("{value:?}"),
        ColumnData::SmallDateTime(Some(value)) => format!("{value:?}"),
        ColumnData::Time(Some(value)) => format!("{value:?}"),
        ColumnData::Date(Some(value)) => format!("{value:?}"),
        ColumnData::DateTime2(Some(value)) => format!("{value:?}"),
        ColumnData::DateTimeOffset(Some(value)) => format!("{value:?}"),
        _ => String::new(),
    }
}

fn sql_returns_rows(sql: &str) -> bool {
    let statement = sql.trim_start().to_ascii_lowercase();
    [
        "select ",
        "select\n",
        "with ",
        "with\n",
        "show ",
        "describe ",
        "desc ",
        "explain ",
        "exec ",
        "execute ",
    ]
    .iter()
    .any(|prefix| statement.starts_with(prefix))
}

fn execute_mysql_query(
    db: &Database,
    connection: &DatabaseConnection,
    password: Option<&str>,
    sql: &str,
    database_name: Option<&str>,
) -> Result<(Vec<String>, Vec<Vec<String>>, usize), AppError> {
    ensure_rustls_provider();
    let NativeEndpoint {
        host,
        port,
        mut tunnel,
        tls,
    } = native_endpoint(db, connection)?;
    let ssl_opts = mysql_tls_options(tls, tunnel.is_some());
    let tls_status = if ssl_opts.is_some() {
        "已启用 TLS"
    } else {
        "已禁用 TLS"
    };
    let mut builder = OptsBuilder::new()
        .ip_or_hostname(Some(host))
        .tcp_port(port)
        .user(Some(connection.username.clone()))
        .db_name(
            database_name
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    (!connection.database_name.trim().is_empty())
                        .then_some(&connection.database_name)
                })
                .map(str::to_owned),
        )
        .prefer_socket(false)
        .ssl_opts(ssl_opts)
        .tcp_connect_timeout(Some(std::time::Duration::from_secs(10)));
    if let Some(password) = password.filter(|value| !value.is_empty()) {
        builder = builder.pass(Some(password.to_string()));
    }

    let mode = if tunnel.is_some() {
        "SSH 隧道"
    } else {
        "直连"
    };
    let mut conn = match mysql::Conn::new(builder) {
        Ok(connection) => connection,
        Err(error) => {
            let tunnel_failure = tunnel
                .as_mut()
                .and_then(MysqlTunnel::join_and_failure)
                .map(|failure| format!("；SSH 转发细节：{failure}"))
                .unwrap_or_default();
            return Err(AppError::Custom(format!(
                "MySQL/MariaDB 连接失败（{mode} {host}:{port}，{tls_status}）: {error}{tunnel_failure}",
            )));
        }
    };
    let mut result = conn
        .query_iter(sql)
        .map_err(|error| AppError::Custom(format!("MySQL/MariaDB 查询失败: {error}")))?;
    let affected_rows = result.affected_rows() as usize;
    let columns = result
        .columns()
        .as_ref()
        .iter()
        .map(|column| column.name_str().to_string())
        .collect::<Vec<_>>();
    let rows = collect_rows(&connection.engine, (&mut result).map(|row| {
        row.map(|row| {
            row.unwrap_raw()
                .into_iter()
                .map(|value| value.map(mysql_value_to_string).unwrap_or_default())
                .collect::<Vec<_>>()
        })
        .map_err(|error| AppError::Custom(format!("读取 MySQL/MariaDB 结果失败: {error}")))
    }))?;
    drop(result);
    drop(conn);
    drop(tunnel);
    Ok((columns, rows, affected_rows))
}

fn mysql_tls_options(tls: TlsMode, tunnel: bool) -> Option<SslOpts> {
    let verify = match tls {
        TlsMode::DriverDefault => !tunnel, // 保留旧配置的直连和 SSH 隧道默认值。
        TlsMode::Disabled => return None,
        TlsMode::Required { verify } => verify,
    };
    Some(
        SslOpts::default()
            .with_danger_skip_domain_validation(!verify)
            .with_danger_accept_invalid_certs(!verify),
    )
}

fn execute_sqlite_query(
    connection: &DatabaseConnection,
    sql: &str,
) -> Result<(Vec<String>, Vec<Vec<String>>, usize), AppError> {
    if !std::path::Path::new(&connection.host).is_file() {
        return Err(AppError::InvalidInput(format!(
            "SQLite 数据库文件不存在: {}",
            connection.host
        )));
    }
    let sqlite = SqliteConnection::open_with_flags(
        &connection.host,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .map_err(|error| AppError::Custom(format!("打开 SQLite 数据库失败: {}", error)))?;
    sqlite
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| AppError::Custom(format!("配置 SQLite 数据库失败: {}", error)))?;
    let mut statement = sqlite
        .prepare(sql)
        .map_err(|error| AppError::Custom(format!("准备 SQLite 查询失败: {}", error)))?;
    let columns = statement
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    let mut result_rows = statement
        .query([])
        .map_err(|error| AppError::Custom(format!("执行 SQLite 查询失败: {}", error)))?;
    while let Some(row) = result_rows
        .next()
        .map_err(|error| AppError::Custom(format!("读取 SQLite 查询结果失败: {}", error)))?
    {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            let value = row
                .get_ref(index)
                .map_err(|error| AppError::Custom(format!("读取 SQLite 字段失败: {}", error)))?;
            values.push(sqlite_value_to_string(value));
        }
        rows.push(values);
    }
    drop(result_rows);
    let affected_rows = sqlite.changes() as usize;
    Ok((columns, rows, affected_rows))
}

fn sqlite_value_to_string(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => String::new(),
        ValueRef::Integer(value) => value.to_string(),
        ValueRef::Real(value) => value.to_string(),
        ValueRef::Text(value) => String::from_utf8_lossy(value).into_owned(),
        ValueRef::Blob(value) => value.iter().map(|byte| format!("{byte:02x}")).collect(),
    }
}

struct MysqlTunnel {
    port: u16,
    worker: Option<JoinHandle<()>>,
    failure: Arc<Mutex<Option<String>>>,
}

impl MysqlTunnel {
    fn join_and_failure(&mut self) -> Option<String> {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.failure.lock().ok().and_then(|failure| failure.clone())
    }
}

impl Drop for MysqlTunnel {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct NativeEndpoint<'a> {
    host: &'a str,
    port: u16,
    tunnel: Option<MysqlTunnel>,
    tls: TlsMode,
}

fn native_endpoint<'a>(
    db: &Database,
    connection: &'a DatabaseConnection,
) -> Result<NativeEndpoint<'a>, AppError> {
    let params = ResourceParams::from_connection(connection)?;
    let (host, port, tunnel) = match params.route {
        ResourceRoute::Direct { host, port } => (host, port, None),
        ResourceRoute::SshTunnel(target) => {
            let tunnel = open_database_tunnel(db, target)?;
            ("127.0.0.1", tunnel.port, Some(tunnel))
        }
        _ => {
            return Err(AppError::ResourceUnsupported(
                "当前连接不使用原生网络驱动".into(),
            ))
        }
    };
    Ok(NativeEndpoint {
        host,
        port,
        tunnel,
        tls: params.tls,
    })
}

fn open_database_tunnel(db: &Database, target: SshTarget<'_>) -> Result<MysqlTunnel, AppError> {
    open_database_tunnel_with_protocol(db, target, false)
}

fn open_database_tunnel_with_protocol(
    db: &Database,
    target: SshTarget<'_>,
    minio_socks: bool,
) -> Result<MysqlTunnel, AppError> {
    let (_, session) = ServerService::connect_bound_session(db, target.server_id)?;
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| AppError::Custom(format!("创建本地数据库隧道失败: {error}")))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| AppError::Custom(format!("配置本地数据库隧道失败: {error}")))?;
    let port = listener
        .local_addr()
        .map_err(|error| AppError::Custom(format!("读取本地数据库隧道端口失败: {error}")))?
        .port();
    let target_host = target.host.to_owned();
    let target_port = target.port;
    let failure = Arc::new(Mutex::new(None));
    let worker_failure = Arc::clone(&failure);
    let worker = thread::Builder::new()
        .name("database-ssh-tunnel".into())
        .spawn(move || {
            let result = (|| -> Result<(), String> {
                let started = Instant::now();
                let (mut client, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            if started.elapsed() >= std::time::Duration::from_secs(12) {
                                return Err("等待 MySQL 客户端连接 SSH 隧道超时".into());
                            }
                            thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(error) => return Err(error.to_string()),
                    }
                };
                if minio_socks {
                    minio_browser::accept_fixed_socks_request(&mut client)
                        .map_err(|error| error.to_string())?;
                }
                let mut channel = session
                    .channel_direct_tcpip(&target_host, target_port, None)
                    .map_err(|error| error.to_string())?;
                if minio_socks {
                    minio_browser::acknowledge_socks_request(&mut client)
                        .map_err(|error| error.to_string())?;
                }
                session.set_blocking(false);
                client
                    .set_nonblocking(true)
                    .map_err(|error| error.to_string())?;
                relay_database_tunnel(&mut client, &mut channel)
            })();
            if let Err(error) = result {
                if let Ok(mut failure) = worker_failure.lock() {
                    *failure = Some(error);
                }
            }
        })
        .map_err(|error| AppError::Custom(format!("启动本地数据库隧道失败: {error}")))?;
    Ok(MysqlTunnel {
        port,
        worker: Some(worker),
        failure,
    })
}

fn relay_database_tunnel(
    client: &mut TcpStream,
    channel: &mut ssh2::Channel,
) -> Result<(), String> {
    let mut to_ssh = vec![0u8; 32 * 1024];
    let mut to_ssh_len = 0usize;
    let mut to_ssh_offset = 0usize;
    let mut to_client = vec![0u8; 32 * 1024];
    let mut to_client_len = 0usize;
    let mut to_client_offset = 0usize;
    let mut client_eof = false;
    let mut ssh_eof_sent = false;
    let mut ssh_eof = false;
    let mut ssh_bytes_received = 0usize;

    loop {
        let mut progressed = false;
        if !client_eof && to_ssh_len == to_ssh_offset {
            match client.read(&mut to_ssh) {
                Ok(0) => client_eof = true,
                Ok(length) => {
                    to_ssh_len = length;
                    to_ssh_offset = 0;
                    progressed = true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if to_ssh_offset < to_ssh_len {
            match channel.write(&to_ssh[to_ssh_offset..to_ssh_len]) {
                Ok(0) => return Err("SSH 隧道写入被关闭".into()),
                Ok(length) => {
                    to_ssh_offset += length;
                    progressed = true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if client_eof && to_ssh_len == to_ssh_offset && !ssh_eof_sent {
            match channel.send_eof() {
                Ok(()) => ssh_eof_sent = true,
                Err(error) if error.code() == SshErrorCode::Session(-37) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if !ssh_eof && to_client_len == to_client_offset {
            match channel.read(&mut to_client) {
                Ok(0) => ssh_eof = true,
                Ok(length) => {
                    to_client_len = length;
                    to_client_offset = 0;
                    ssh_bytes_received += length;
                    progressed = true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if to_client_offset < to_client_len {
            match client.write(&to_client[to_client_offset..to_client_len]) {
                Ok(0) => return Err("本地数据库隧道写入被关闭".into()),
                Ok(length) => {
                    to_client_offset += length;
                    progressed = true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if ssh_eof && to_client_len == to_client_offset {
            if ssh_bytes_received == 0 {
                return Err("远程数据库 SSH 通道在返回 MySQL 握手数据前关闭".into());
            }
            return Ok(());
        }
        if !progressed {
            thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

fn mysql_value_to_string(value: MysqlValue) -> String {
    match value {
        MysqlValue::NULL => String::new(),
        MysqlValue::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        MysqlValue::Int(value) => value.to_string(),
        MysqlValue::UInt(value) => value.to_string(),
        MysqlValue::Float(value) => value.to_string(),
        MysqlValue::Double(value) => value.to_string(),
        MysqlValue::Date(year, month, day, hour, minute, second, micros) => {
            format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}. {micros:06}")
                .replace(". ", ".")
        }
        MysqlValue::Time(negative, days, hours, minutes, seconds, micros) => format!(
            "{}{days} {:02}:{minutes:02}:{seconds:02}. {micros:06}",
            if negative { "-" } else { "" },
            hours
        )
        .replace(". ", "."),
    }
}

fn parse_tabular_output(stdout: &str, sql: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let lines: Vec<&str> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if !sql_returns_rows(sql) {
        return (Vec::new(), Vec::new());
    }
    let columns = lines[0].split('\t').map(str::to_string).collect();
    let rows = lines[1..]
        .iter()
        .map(|line| line.split('\t').map(str::to_string).collect())
        .collect();
    (columns, rows)
}

fn is_dm_cli_noise(line: &str) -> bool {
    let line = line.trim();
    line.starts_with("Connected to")
        || line.ends_with("rows selected.")
        || line.ends_with("row selected.")
        || (!line.is_empty()
            && line
                .chars()
                .all(|character| matches!(character, '-' | '+' | '=' | ' ' | '\t')))
}

fn parse_single_column_output(stdout: &str) -> Vec<String> {
    let mut lines = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !is_dm_cli_noise(line))
        .map(str::to_string)
        .collect::<Vec<_>>();
    if lines.first().is_some_and(|line| {
        matches!(
            line.to_ascii_lowercase().as_str(),
            "database" | "datname" | "name" | "username" | "schema_name"
        )
    }) {
        lines.remove(0);
    }
    lines
}

fn ssh_failure(code: SshErrorCode) -> RemoteDatabaseFailure {
    // ssh2 未导出 libssh2.h 的错误常量。按稳定数值识别超时和通道中断。
    match code {
        SshErrorCode::Session(-9 | -30) => RemoteDatabaseFailure::Timeout,
        SshErrorCode::Session(-7 | -13 | -26 | -27 | -43) => RemoteDatabaseFailure::Interrupted,
        _ => RemoteDatabaseFailure::UnknownTransport,
    }
}

fn ssh_io_failure(kind: io::ErrorKind, code: Option<SshErrorCode>) -> RemoteDatabaseFailure {
    match kind {
        io::ErrorKind::TimedOut => RemoteDatabaseFailure::Timeout,
        io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::NotConnected
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::UnexpectedEof => RemoteDatabaseFailure::Interrupted,
        io::ErrorKind::Other => code.map_or(RemoteDatabaseFailure::UnknownTransport, ssh_failure),
        _ => RemoteDatabaseFailure::UnknownTransport,
    }
}

#[derive(Clone, Copy)]
enum CliStream {
    Stdout,
    Stderr,
}

fn read_cli_stream(
    stream: &mut impl Read,
    buffer: &mut [u8],
    last_error: impl FnOnce() -> Option<SshErrorCode>,
) -> Result<usize, RemoteDatabaseFailure> {
    match stream.read(buffer) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(0)
        }
        // ssh2 将大部分 libssh2 读取错误转换为 Other，立即读取原始状态码。
        Err(error) => Err(ssh_io_failure(error.kind(), last_error())),
        Ok(size) => Ok(size),
    }
}

fn read_cli_streams(
    mut read: impl FnMut(CliStream, &mut [u8]) -> Result<usize, RemoteDatabaseFailure>,
    eof: impl Fn() -> bool,
    idle_timeout: Duration,
) -> Result<(Vec<u8>, Vec<u8>), RemoteDatabaseFailure> {
    const STDERR_LIMIT: usize = 32 * 1024;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut buffer = [0_u8; 8192];
    let mut last_progress = Instant::now();
    // 交替排空两个流，避免 stderr 占满 SSH 接收窗口而阻塞 stdout。
    while !eof() {
        let out_len = read(CliStream::Stdout, &mut buffer)?;
        stdout.extend_from_slice(&buffer[..out_len]);
        let err_len = read(CliStream::Stderr, &mut buffer)?;
        let retained = err_len.min(STDERR_LIMIT.saturating_sub(stderr.len()));
        stderr.extend_from_slice(&buffer[..retained]);
        if out_len != 0 || err_len != 0 {
            last_progress = Instant::now();
        } else if !eof() {
            if last_progress.elapsed() >= idle_timeout {
                return Err(RemoteDatabaseFailure::Timeout);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok((stdout, stderr))
}

fn cli_authentication_failed(engine: &str, line: &str) -> bool {
    match engine {
        "postgresql" => {
            let Some(detail) = line.strip_prefix("psql: error: ") else {
                return false;
            };
            let fatal = if detail.starts_with("connection to server ") {
                detail.split_once(" failed: ").map(|(_, fatal)| fatal)
            } else {
                Some(detail)
            };
            fatal
                .and_then(|value| value.strip_prefix("FATAL:"))
                .is_some_and(|value| {
                    let value = value.trim_start();
                    value.starts_with("28P01:")
                        || value.starts_with("password authentication failed for user ")
                })
        }
        "redis" => {
            let detail = line
                .strip_prefix("AUTH failed: ")
                .or_else(|| line.strip_prefix("(error) "))
                .unwrap_or(line);
            matches!(detail.split_ascii_whitespace().next(), Some("WRONGPASS" | "NOAUTH"))
        }
        "mongodb" => matches!(
            line,
            "MongoServerError: Authentication failed." | "MongoServerError: Authentication failed"
        ),
        "clickhouse" => line.starts_with("Code: 516.") && line.contains("(AUTHENTICATION_FAILED)"),
        _ => false,
    }
}

fn checked_cli_output(
    engine: &str,
    stdout: Vec<u8>,
    stderr: &[u8],
    exit_code: i32,
    password: Option<&str>,
) -> Result<String, RemoteDatabaseFailure> {
    if exit_code != 0 {
        let authentication = String::from_utf8_lossy(stderr)
            .lines()
            .any(|line| cli_authentication_failed(engine, line.trim()));
        return Err(if authentication {
            RemoteDatabaseFailure::Authentication
        } else {
            RemoteDatabaseFailure::UnknownCliExit
        });
    }
    let output = String::from_utf8(stdout).map_err(|_| RemoteDatabaseFailure::UnknownTransport)?;
    Ok(match password.filter(|value| !value.is_empty()) {
        Some(password) => output.replace(password, "[REDACTED]"),
        None => output,
    })
}

fn execute_remote(
    db: &Database,
    connection: &DatabaseConnection,
    command: &str,
    password: Option<&str>,
) -> Result<String, AppError> {
    let (stdout, stderr, status) = execute_remote_output(db, connection, command, password, None)?;
    checked_cli_output(
        &normalize_engine(&connection.engine),
        stdout,
        &stderr,
        status,
        password,
    )
    .map_err(AppError::from)
}

#[derive(Clone, Copy)]
enum CliOutputLimit {
    Redis(usize),
    Mongo,
}

fn execute_remote_output(
    db: &Database,
    connection: &DatabaseConnection,
    command: &str,
    password: Option<&str>,
    output_limit: Option<CliOutputLimit>,
) -> Result<(Vec<u8>, Vec<u8>, i32), AppError> {
    validate_cli_password(password)?;
    let (_, session) = ServerService::connect_bound_session(db, connection.server_id)
        .map_err(|error| match error {
            AppError::SshCredentialRebindRequired => error,
            AppError::NotFound(_) => AppError::NotFound("数据库归属服务器不存在".into()),
            AppError::Io(error) => ssh_io_failure(error.kind(), None).into(),
            _ => RemoteDatabaseFailure::UnknownTransport.into(),
        })?;
    let mut channel = session
        .channel_session()
        .map_err(|error| ssh_failure(error.code()))?;
    let last_error = || ssh2::Error::last_session_error(&session).map(|error| error.code());
    channel
        .exec(command)
        .map_err(|error| ssh_failure(error.code()))?;
    if let Some(password) = password {
        write_cli_password(&mut channel, password).map_err(|error| {
            ssh_io_failure(error.kind(), last_error())
        })?;
    }
    channel
        .send_eof()
        .map_err(|error| ssh_failure(error.code()))?;
    let mut stdout = channel.stream(0);
    let mut stderr = channel.stderr();
    // 无 PTY。stderr 仅在 Rust 进程内用于固定分类，输出、错误和日志均不返回诊断原文。
    let idle_timeout = Duration::from_millis(u64::from(session.timeout().max(1)));
    session.set_blocking(false);
    let mut read_limit = output_limit.map(|limit| {
        redis_browser::ReadLimit::new(match limit {
            CliOutputLimit::Redis(bytes) => bytes,
            CliOutputLimit::Mongo => mongo_browser::OUTPUT_LIMIT,
        })
    });
    let mut limit_error = None;
    let output = read_cli_streams(
        |stream, buffer| {
            if read_limit.as_ref().is_some_and(redis_browser::ReadLimit::expired) {
                return Err(RemoteDatabaseFailure::Timeout);
            }
            match stream {
                CliStream::Stdout => {
                    let count = read_cli_stream(&mut stdout, buffer, last_error)?;
                    if let Some(limit) = &mut read_limit {
                        if let Err(error) = limit.accept(count) {
                            limit_error = Some(match output_limit {
                                Some(CliOutputLimit::Mongo) => mongo_browser::output_too_large(),
                                _ => error,
                            });
                            return Err(RemoteDatabaseFailure::UnknownTransport);
                        }
                    }
                    Ok(count)
                }
                CliStream::Stderr => read_cli_stream(&mut stderr, buffer, last_error),
            }
        },
        || channel.eof(),
        idle_timeout,
    );
    session.set_blocking(true);
    if let Some(error) = limit_error {
        return Err(error);
    }
    let (stdout, stderr) = output?;
    channel
        .wait_close()
        .map_err(|error| ssh_failure(error.code()))?;
    let status = channel
        .exit_status()
        .map_err(|error| ssh_failure(error.code()))?;
    if channel
        .exit_signal()
        .map_err(|error| ssh_failure(error.code()))?
        .exit_signal
        .is_some()
    {
        return Err(RemoteDatabaseFailure::UnknownCliExit.into());
    }
    Ok((stdout, stderr, status))
}

fn validate_cli_password(password: Option<&str>) -> Result<(), AppError> {
    if password.is_some_and(|value| value.bytes().any(|byte| matches!(byte, 0..=31 | 127))) {
        return Err(AppError::ResourceInvalidConfig(
            "数据库客户端密码须为不含控制字符的单行文本".into(),
        ));
    }
    Ok(())
}

fn write_cli_password(input: &mut impl Write, password: &str) -> io::Result<()> {
    input
        .write_all(password.as_bytes())
        .and_then(|()| input.write_all(b"\n"))
        .and_then(|()| input.flush())
}

#[cfg(test)]
mod tests {
    use super::{
        entry_for, execute_sqlite_query, input_to_record, lookup_connection, mysql_tls_options,
        normalize_engine, owned_credential_account, read_draft_password, read_password,
        remove_password, write_password, AppError, ConnectionMode, Database, DatabaseConnection,
        DatabaseConnectionInput, DatabaseConnectionService, DatabaseCredentialRef, ResourceAdapter,
        ResourceCategory, ResourceParams, ResourceRoute, SshTarget, TlsMode,
    };
    use crate::error::CommandError;
    use crate::models::{DatabaseQueryRequest, ResourceCapabilities};
    use crate::services::mysql_compat::result_row_limit;
    use crate::services::resource_connection::sql_requirements;
    use rusqlite::Connection;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_db_path(name: &str) -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!("opspub-{name}-{}-{nonce}.db", std::process::id()))
    }

    fn sqlite_record(path: &std::path::Path) -> DatabaseConnection {
        DatabaseConnection {
            id: 0,
            name: "local-test".into(),
            server_id: 0,
            engine: "sqlite".into(),
            category: ResourceCategory::Sql,
            connection_mode: ConnectionMode::Native,
            capabilities: ResourceCapabilities::for_engine("sqlite"),
            host: path.to_string_lossy().into_owned(),
            port: 0,
            username: String::new(),
            database_name: String::new(),
            db_index: 0,
            is_prod_protect: false,
            prod_databases: String::new(),
            prod_db_list: String::new(),
            ssh_tunnel: false,
            ai_tier: "default".into(),
            created_at: String::new(),
            updated_at: String::new(),
            driver: "sqlite-native".into(),
            namespace: "main".into(),
            credentials_ref: "database-0".into(),
            tls_config: "{}".into(),
        }
    }

    #[test]
    fn sqlite_query_reads_rows_and_schema_from_local_file() {
        let path = temp_db_path("query");
        let setup = Connection::open(&path).expect("create test database");
        setup
            .execute_batch("CREATE TABLE items (id INTEGER, name TEXT); INSERT INTO items VALUES (7, 'alpha');")
            .expect("seed test database");
        drop(setup);

        let connection = sqlite_record(&path);
        let (columns, rows, _) =
            execute_sqlite_query(&connection, "SELECT id, name FROM items").expect("query rows");
        assert_eq!(columns, vec!["id", "name"]);
        assert_eq!(rows, vec![vec!["7", "alpha"]]);

        let (_, tables, _) = execute_sqlite_query(
            &connection,
            "SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("query schema");
        assert_eq!(tables, vec![vec!["items", "table"]]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn sqlite_query_does_not_create_a_missing_database_file() {
        let path = temp_db_path("missing");
        let connection = sqlite_record(&path);
        assert!(execute_sqlite_query(&connection, "SELECT 1").is_err());
        assert!(!path.exists());
    }

    #[test]
    fn normalizes_oracle_and_sql_server_engine_names() {
        assert_eq!(normalize_engine("Oracle"), "oracle");
        assert_eq!(normalize_engine("Microsoft SQL Server"), "sqlserver");
        assert_eq!(normalize_engine("MSSQL"), "sqlserver");
    }

    fn mysql_record() -> DatabaseConnection {
        let input = serde_json::from_value::<DatabaseConnectionInput>(json!({
            "name": "Old MySQL", "engine": "MySQL", "serverId": 3,
            "host": "db.example.test", "port": 3306, "databaseName": "inventory"
        }))
        .expect("decode old input");
        let mut connection = input_to_record(&input).expect("convert old input");
        connection.id = 42;
        connection.namespace.clear();
        connection.driver.clear();
        connection
    }

    #[tokio::test]
    async fn old_sqlite_input_can_be_saved_reopened_probed_and_deleted() {
        let db = std::sync::Arc::new(Database::init(":memory:").expect("init app database"));
        let file = tempfile::NamedTempFile::new().expect("create SQLite file");
        let input = serde_json::from_value::<DatabaseConnectionInput>(json!({
            "name": "Old SQLite", "engine": "sqlite", "serverId": 0,
            "host": file.path(), "port": 0
        }))
        .expect("decode old input");
        let connection = DatabaseConnectionService::create(&db, input.clone()).expect("create");
        assert!(
            DatabaseConnectionService::test_saved(&db, connection.id).await
                .expect("probe saved connection")
                .ok
        );
        assert_eq!(
            DatabaseConnectionService::list(&db).expect("list")[0].capabilities,
            connection.capabilities
        );
        let updated = DatabaseConnectionService::update(&db, connection.id, input).expect("edit");
        assert_eq!(updated.credentials_ref, connection.credentials_ref);
        assert!(DatabaseConnectionService::delete(&db, connection.id).expect("delete"));
    }

    #[tokio::test]
    async fn unregistered_engine_has_no_capabilities_and_structured_error() {
        let mut connection = mysql_record();
        connection.engine = "new-engine".into();
        assert!(matches!(
            ResourceParams::from_connection(&connection),
            Err(AppError::ResourceUnsupported(_))
        ));
        let db = std::sync::Arc::new(Database::init(":memory:").expect("init app database"));
        db.add_database_connection(
            "Future engine",
            3,
            "new-engine",
            "db.example.test",
            5000,
            "",
            "",
            0,
            false,
            "",
            "",
            false,
            "default",
            "sql",
            "native",
            r#"{"executeWrite":true}"#,
            "unavailable",
            "",
            "{}",
            None,
            super::owned_credential_account,
            |_| Ok(()),
        )
        .expect("store unknown engine with stale snapshot");
        let records = DatabaseConnectionService::list(&db).expect("list future engine");
        assert_eq!(records[0].engine, "new-engine");
        assert_eq!(records[0].capabilities, ResourceCapabilities::default());
        let error = DatabaseConnectionService::test_saved(&db, records[0].id).await
            .err()
            .expect("reject unsupported engine");
        assert_eq!(CommandError::from(error).code, "RESOURCE_UNSUPPORTED");
    }

    #[test]
    fn capabilities_reflect_registered_operations_and_aliases() {
        let mysql = ResourceAdapter::for_engine(" MariaDB ").expect("MariaDB registration");
        let redis = ResourceAdapter::for_engine("Redis").expect("Redis registration");
        let mongo = ResourceAdapter::for_engine("mongo").expect("MongoDB alias registration");
        let elasticsearch = ResourceAdapter::for_engine("Elasticsearch").expect("Elasticsearch registration");
        let opensearch = ResourceAdapter::for_engine("OpenSearch").expect("OpenSearch registration");
        let postgres = ResourceAdapter::for_engine("postgres").expect("PostgreSQL registration");
        let dm = ResourceAdapter::for_engine("达梦").expect("DM registration");
        assert_eq!(
            serde_json::to_value(mysql.capabilities).expect("encode capability snapshot"),
            json!({
                "testConnection": true, "listNamespaces": true, "listObjects": true,
                "inspectObject": true, "executeRead": true, "executeWrite": true,
                "export": true, "schemaMutation": true,
            })
        );
        assert_eq!(mysql.driver, "mysql-native");
        assert_eq!(redis.mode, ConnectionMode::RemoteCli);
        assert_eq!(redis.category, ResourceCategory::KeyValue);
        assert!(redis.capabilities.inspect_object && !redis.capabilities.execute_write);
        assert!(mongo.capabilities.list_objects && mongo.capabilities.list_namespaces);
        assert!(mongo.capabilities.export);
        assert!(!mongo.capabilities.execute_write && !mongo.capabilities.schema_mutation);
        for search in [elasticsearch, opensearch] {
            assert_eq!(search.driver, "search-http");
            assert_eq!(search.mode, ConnectionMode::Native);
            assert_eq!(search.category, ResourceCategory::Search);
            assert!(search.capabilities.test_connection);
            assert!(search.capabilities.list_namespaces);
            assert!(search.capabilities.list_objects);
            assert!(search.capabilities.inspect_object);
            assert!(search.capabilities.execute_read);
            assert!(search.capabilities.export);
            assert!(!search.capabilities.execute_write && !search.capabilities.schema_mutation);
        }
        assert!(postgres.capabilities.execute_read && !postgres.capabilities.schema_mutation);
        assert_eq!(dm.driver, "dm-agent-unavailable");
        assert_eq!(dm.mode, ConnectionMode::Agent);
        assert_eq!(dm.capabilities, ResourceCapabilities::default());
    }

    #[test]
    fn mongo_browser_legacy_capability_snapshots_and_restricted_scope() {
        let mut connection = sqlite_record(std::path::Path::new("fixture"));
        connection.engine = "mongo".into();
        connection.driver = "mongosh".into();
        connection.connection_mode = ConnectionMode::RemoteCli;
        connection.database_name = "fixture".into();
        for list_namespaces in [false, true] {
            connection.capabilities = ResourceCapabilities::for_engine("mongodb");
            connection.capabilities.list_namespaces = list_namespaces;
            let capabilities = super::effective_capabilities(&connection).unwrap();
            assert!(capabilities.list_namespaces && capabilities.export);
            assert!(!capabilities.execute_write && !capabilities.schema_mutation);
        }

        connection.capabilities = ResourceCapabilities {
            execute_read: true,
            list_objects: true,
            ..ResourceCapabilities::default()
        };
        connection.capabilities = super::effective_capabilities(&connection).unwrap();
        assert!(!connection.capabilities.list_namespaces && !connection.capabilities.export);
        assert!(super::check_mongo_scope(&connection, &super::MongoBrowseTarget::Databases).is_err());
        for (database, allowed) in [("fixture", true), ("other", false)] {
            let target = super::MongoBrowseTarget::Collections { database: database.into() };
            assert_eq!(super::check_mongo_scope(&connection, &target).is_ok(), allowed);
        }
    }

    #[test]
    fn tidb_uses_mysql_protocol_with_read_only_capabilities_and_marker() {
        let tidb = ResourceAdapter::for_engine(" TiDB ").expect("TiDB registration");
        assert_eq!(tidb.driver, "mysql-native");
        assert_eq!(tidb.mode, ConnectionMode::Native);
        assert_eq!(tidb.capabilities.compatibility.as_deref(), Some("mysql-protocol-compatible"));
        assert!(tidb.capabilities.test_connection);
        assert!(tidb.capabilities.list_namespaces);
        assert!(tidb.capabilities.list_objects);
        assert!(tidb.capabilities.execute_read);
        assert!(tidb.capabilities.export);
        assert!(!tidb.capabilities.execute_write);
        assert!(!tidb.capabilities.schema_mutation);
        assert_eq!(
            serde_json::to_value(&tidb.capabilities).expect("serialize TiDB capabilities")["compatibility"],
            "mysql-protocol-compatible"
        );
        assert_eq!(result_row_limit("tidb"), Some(500));
        assert_eq!(result_row_limit("mysql"), None);
        assert!(sql_requirements("tidb", "SELECT * FROM `items`", true).is_ok());
        assert!(sql_requirements("tidb", "DELETE FROM `items`", true)
            .expect("classify TiDB write")
            .execute_write);
    }

    #[test]
    fn old_namespace_and_driver_can_be_resolved_without_rewriting_records() {
        let mut connection = mysql_record();
        connection.engine = "mariadb".into();
        connection.driver = "mariadb-native".into();
        let params =
            ResourceParams::from_connection(&connection).expect("convert migrated MariaDB");
        assert_eq!(params.namespace, "inventory");
        assert_eq!(params.tls, TlsMode::DriverDefault);
        assert_eq!(
            params.route,
            ResourceRoute::Direct {
                host: "db.example.test",
                port: 3306
            }
        );
        connection.connection_mode = ConnectionMode::Agent;
        assert!(matches!(
            ResourceParams::from_connection(&connection),
            Err(AppError::ResourceUnsupported(_))
        ));
    }

    #[test]
    fn validates_and_converts_ssh_routes() {
        let mut connection = mysql_record();
        connection.ssh_tunnel = true;
        connection.host = "[::1]".into();
        assert_eq!(
            ResourceParams::from_connection(&connection)
                .expect("convert SSH")
                .route,
            ResourceRoute::SshTunnel(SshTarget {
                server_id: 3,
                host: "::1",
                port: 3306
            })
        );
        connection.server_id = 0;
        assert!(matches!(
            ResourceParams::from_connection(&connection),
            Err(AppError::ResourceInvalidConfig(_))
        ));
        connection.server_id = 3;
        connection.engine = "postgres".into();
        assert!(matches!(
            ResourceParams::from_connection(&connection)
                .expect("convert remote CLI")
                .route,
            ResourceRoute::RemoteCli(SshTarget {
                server_id: 3,
                host: "::1",
                port: 3306
            })
        ));
        connection.port = 65_536;
        assert!(matches!(
            ResourceParams::from_connection(&connection),
            Err(AppError::ResourceInvalidConfig(_))
        ));
    }

    #[test]
    fn validates_and_converts_tls_without_silently_skipping_requested_checks() {
        let mut connection = mysql_record();
        connection.tls_config = r#"{"enabled":true}"#.into();
        let tls = ResourceParams::from_connection(&connection)
            .expect("convert verified TLS")
            .tls;
        assert_eq!(tls, TlsMode::Required { verify: true });
        let options = mysql_tls_options(tls, false).expect("construct TLS options");
        assert!(!options.accept_invalid_certs() && !options.skip_domain_validation());
        connection.ssh_tunnel = true;
        assert!(matches!(
            ResourceParams::from_connection(&connection),
            Err(AppError::ResourceUnsupported(_))
        ));
        connection.tls_config = "{}".into();
        let old_tls = ResourceParams::from_connection(&connection)
            .expect("convert legacy TLS")
            .tls;
        assert!(mysql_tls_options(old_tls, true)
            .expect("legacy tunnel TLS")
            .accept_invalid_certs());
        connection.tls_config = r#"{"enabled":false,"verify":true}"#.into();
        let disabled = ResourceParams::from_connection(&connection)
            .expect("disable TLS")
            .tls;
        assert!(mysql_tls_options(disabled, true).is_none());
        connection.tls_config = r#"{"enabled":"true"}"#.into();
        assert!(matches!(
            ResourceParams::from_connection(&connection),
            Err(AppError::ResourceInvalidConfig(_))
        ));
        connection.tls_config = r#"{"enabled":true}"#.into();
        connection.engine = "postgresql".into();
        assert!(matches!(
            ResourceParams::from_connection(&connection),
            Err(AppError::ResourceUnsupported(_))
        ));
    }

    #[test]
    fn old_credential_reference_falls_back_and_foreign_legacy_entry_is_rejected() {
        let mut connection = mysql_record();
        let reference =
            DatabaseCredentialRef::from_connection(&connection).expect("default to legacy");
        assert_eq!(reference.account, "database-42");
        assert!(reference.owned);
        connection.credentials_ref = "database-43".into();
        assert!(matches!(
            DatabaseCredentialRef::from_connection(&connection),
            Err(AppError::ResourceInvalidConfig(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn system_credential_reads_legacy_payload_and_reports_missing_required_reference() {
        let account = format!("resource-test-{}", uuid::Uuid::new_v4());
        let entry = entry_for(&account).expect("open isolated system credential entry");
        assert!(read_password(&entry, false)
            .expect("missing optional entry")
            .is_none());
        let mut connection = mysql_record();
        connection.credentials_ref = account;
        let reference =
            DatabaseCredentialRef::from_connection(&connection).expect("explicit reference");
        let missing = reference.read().expect_err("missing required credential");
        assert_eq!(CommandError::from(missing).code, "RESOURCE_AUTH_REQUIRED");
        let sample = "synthetic-test";
        write_password(&entry, sample).expect("write sample credential");
        let result = reference.read();
        remove_password(&entry).expect("clean up sample credential");
        assert!(result
            .expect("read explicit reference")
            .is_some_and(|password| &*password == sample));
        assert!(read_draft_password(sample).is_ok_and(|password| &*password == sample));
    }

    const POSTGRESQL_DATABASE_NAMES: &[(&str, &str)] = &[
        ("inventory", "dbname='inventory'"),
        (
            "host=other.example.test port=6543 user=other dbname=other",
            "dbname='host=other.example.test port=6543 user=other dbname=other'",
        ),
        (
            "postgresql://other@other.example.test:6543/other",
            "dbname='postgresql://other@other.example.test:6543/other'",
        ),
        (
            "postgres://other@other.example.test:6543/other",
            "dbname='postgres://other@other.example.test:6543/other'",
        ),
        (
            r#"-旧.库名 O'Reilly\part" %$= ?-&"#,
            r#"dbname='-旧.库名 O\'Reilly\\part" %$= ?-&'"#,
        ),
    ];

    fn postgresql_cli_record() -> DatabaseConnection {
        let input = serde_json::from_value::<DatabaseConnectionInput>(json!({
            "name": "PostgreSQL fixture", "engine": "postgresql", "serverId": 3,
            "host": "db.example.test", "port": 5432, "username": "db-user",
            "databaseName": "legacy-inventory"
        }))
        .expect("decode PostgreSQL input");
        input_to_record(&input).expect("convert PostgreSQL input")
    }

    fn assert_postgresql_cli_target(
        connection: &DatabaseConnection,
        database_override: Option<&str>,
        expected_conninfo: &str,
    ) {
        let command = super::build_sql_command(connection, true, "SELECT 1", database_override)
            .expect("build psql command");
        let expected_dbname = super::shell_quote(expected_conninfo);
        assert_eq!(
            command,
            format!("psql -X -W -A -F '\t' -P footer=off -h 'db.example.test' -p 5432 -U 'db-user' --dbname={expected_dbname} -c 'SELECT 1'")
        );
    }

    #[test]
    fn postgresql_cli_preserves_target_for_saved_database_names() {
        let mut connection = postgresql_cli_record();
        for &(database, conninfo) in POSTGRESQL_DATABASE_NAMES {
            connection.namespace = database.into();
            connection.database_name = "legacy-inventory".into();
            super::apply_connection_params(&mut connection).expect("normalize saved namespace");
            assert_postgresql_cli_target(&connection, None, conninfo);
        }

        connection.namespace.clear();
        connection.database_name = "legacy-inventory".into();
        super::apply_connection_params(&mut connection).expect("normalize legacy database name");
        assert_postgresql_cli_target(&connection, None, "dbname='legacy-inventory'");
        connection.database_name.clear();
        super::apply_connection_params(&mut connection).expect("normalize empty database name");
        assert_postgresql_cli_target(&connection, None, "dbname='postgres'");
    }

    #[test]
    fn postgresql_cli_preserves_target_for_request_database_overrides() {
        let connection = postgresql_cli_record();
        for &(database, conninfo) in POSTGRESQL_DATABASE_NAMES {
            assert_postgresql_cli_target(&connection, Some(database), conninfo);
        }
        assert_postgresql_cli_target(&connection, Some("  "), "dbname='legacy-inventory'");
    }

    #[test]
    fn postgresql_cli_rejects_nul_in_request_database_without_echoing_it() {
        let connection = postgresql_cli_record();
        let error = super::build_sql_command(&connection, true, "SELECT 1", Some("marker\0name"))
            .expect_err("NUL is invalid in a PostgreSQL database name");
        let error = CommandError::from(error);
        assert_eq!(error.code, "INVALID_INPUT");
        assert!(!String::from(error).contains("marker"));
    }

    #[test]
    fn dameng_connections_are_inventory_only_and_never_build_disql_commands() {
        let input = serde_json::from_value::<DatabaseConnectionInput>(json!({
            "name": "DM fixture", "engine": "dameng", "serverId": 3,
            "host": "dm.example.test", "port": 5236, "username": "SYSDBA",
            "databaseName": "MAIN"
        }))
        .expect("decode DM input");
        let connection = input_to_record(&input).expect("convert DM input");
        assert_eq!(connection.engine, "dm");
        assert_eq!(connection.driver, "dm-agent-unavailable");
        assert_eq!(connection.connection_mode, ConnectionMode::Agent);
        assert_eq!(connection.capabilities, ResourceCapabilities::default());
        assert!(ResourceAdapter::for_connection(&connection)
            .err()
            .expect("unavailable Agent must fail closed")
            .to_string()
            .contains("helper 当前不可用"));
        assert!(super::build_sql_command(&connection, true, "SELECT 1", None).is_err());
        assert!(DatabaseConnectionService::test_draft(
            &Database::init(":memory:").expect("init test database"),
            input,
        )
        .err()
        .expect("DM test must not fall back to SSH/disql")
        .to_string()
        .contains("不会回退到 SSH/disql"));
    }

    #[test]
    fn legacy_dameng_disql_record_is_explicitly_disabled() {
        let mut connection = sqlite_record(std::path::Path::new("fixture"));
        connection.engine = "dm".into();
        connection.driver = "disql".into();
        connection.connection_mode = ConnectionMode::RemoteCli;
        assert!(ResourceAdapter::for_connection(&connection)
            .err()
            .expect("legacy disql must not be treated as an Agent")
            .to_string()
            .contains("旧版达梦 disql/SSH"));
        assert!(super::build_sql_command(&connection, true, "SELECT 1", None).is_err());
        connection.driver = "future-dm-cli".into();
        connection.connection_mode = ConnectionMode::Native;
        assert!(ResourceAdapter::for_connection(&connection)
            .err()
            .expect("unknown DM driver must fail closed")
            .to_string()
            .contains("未知驱动或连接模式"));
    }

    fn legacy_dm_record(db: &Database, alias: &str) -> DatabaseConnection {
        db.add_database_connection(
            alias, 3, alias, "legacy.example.test", 5236, "SYSDBA", "MAIN", 0,
            false, "", "", true, "default", "sql", "remote-cli", "{}", "disql",
            "MAIN", "{}", None, |id| format!("resource-legacy-dm-{id}"), |_| Ok(()),
        )
        .expect("seed legacy DM alias")
    }

    #[test]
    fn dm_draft_rejects_saved_ids_before_keyring_or_probe() {
        let db = Database::init(":memory:").expect("init app database");
        let draft = |engine: &str, id: Option<i64>, password: Option<&str>| {
            serde_json::from_value::<DatabaseConnectionInput>(json!({
                "name": "Draft", "engine": engine, "serverId": 3, "connectionId": id,
                "host": "fixture.invalid", "port": 5236, "password": password
            }))
            .expect("decode draft")
        };
        let new_dm = DatabaseConnectionService::create(&db, draft("dm", None, None))
            .expect("save DM inventory row");
        let mut calls = [0; 3];
        let [draft_reads, saved_reads, probes] = &mut calls;
        // 两条凭据路径和实际探测都替换为计数器，即使门禁回归也不会访问系统或网络。
        let mut check = |input| {
            DatabaseConnectionService::test_draft_with(
                &db,
                input,
                |_| {
                    *draft_reads += 1;
                    Ok(super::DatabasePassword(String::new()))
                },
                |_, _| {
                    *saved_reads += 1;
                    Ok(None)
                },
                |_, _, _| {
                    *probes += 1;
                    Ok(String::new())
                },
            )
        };
        for saved in [
            new_dm,
            legacy_dm_record(&db, "dm"),
            legacy_dm_record(&db, "dameng"),
            legacy_dm_record(&db, "dm8"),
            legacy_dm_record(&db, "达梦"),
        ] {
            for engine in ["mysql", "postgres", "postgresql", "dm"] {
                for password in [None, Some("fixture")] {
                    let result = check(draft(engine, Some(saved.id), password));
                    assert!(result.is_err());
                }
            }
        }
        assert!(check(draft("dm", None, Some("fixture"))).is_err());
        let pg = DatabaseConnectionService::create(&db, draft("postgresql", None, None))
            .expect("save PostgreSQL fixture");
        assert!(matches!(
            check(draft("mysql", Some(pg.id), None)),
            Err(AppError::ResourceInvalidConfig(_))
        ));
        assert!(check(draft("dm", Some(pg.id), None)).is_err());
        drop(check);
        assert_eq!([*draft_reads, *saved_reads, *probes], [0, 0, 0]);
    }

    #[test]
    fn dm_update_preserves_legacy_engine_aliases_and_credential_refs() {
        let db = Database::init(":memory:").expect("init app database");
        for alias in ["dameng", "dm8", "达梦"] {
            let legacy = legacy_dm_record(&db, alias);
            // 模拟表单仅修改名称，但提交归一化后的引擎值。
            let edited_name = format!("{alias} edited");
            let input = serde_json::from_value::<DatabaseConnectionInput>(json!({
                "name": edited_name, "engine": "dm", "serverId": 3,
                "host": "legacy.example.test", "port": 5236, "username": "SYSDBA",
                "databaseName": "MAIN", "sshTunnel": true
            }))
            .expect("decode normalized DM edit");
            let updated = DatabaseConnectionService::update(&db, legacy.id, input)
                .expect("update legacy DM alias");
            let saved = lookup_connection(&db, legacy.id).expect("reload edited DM row");
            for row in [&updated, &saved] {
                assert_eq!(row.name, edited_name);
                assert_eq!(row.engine, alias);
                assert_eq!(row.credentials_ref, legacy.credentials_ref);
                assert_eq!(row.driver, "disql");
                assert_eq!(row.connection_mode, ConnectionMode::RemoteCli);
            }
        }
    }

    #[tokio::test]
    async fn dm_new_and_legacy_rows_remain_crud_compatible_without_cli_operations() {
        let db = std::sync::Arc::new(Database::init(":memory:").expect("init app database"));
        let new_input = serde_json::from_value::<DatabaseConnectionInput>(json!({
            "name": "New DM", "engine": "dm", "serverId": 3,
            "host": "dm.example.test", "port": 5236, "username": "SYSDBA"
        }))
        .expect("decode new DM input");
        let created = DatabaseConnectionService::create(&db, new_input).expect("save DM inventory row");
        assert_eq!(created.engine, "dm");
        assert_eq!(created.connection_mode, ConnectionMode::Agent);
        assert_eq!(created.driver, "dm-agent-unavailable");
        assert_eq!(created.capabilities, ResourceCapabilities::default());
        assert!(DatabaseConnectionService::test_saved(&db, created.id)
            .await
            .is_err());
        assert!(DatabaseConnectionService::execute_query(
            &db,
            DatabaseQueryRequest {
                connection_id: created.id,
                sql: "SELECT 1".into(),
                database_name: None,
            },
        )
        .is_err());

        db.add_database_connection(
            "Legacy DM",
            3,
            "dm",
            "legacy.example.test",
            5236,
            "SYSDBA",
            "MAIN",
            0,
            false,
            "",
            "",
            true,
            "default",
            "sql",
            "remote-cli",
            r#"{"testConnection":true,"executeRead":true}"#,
            "disql",
            "MAIN",
            "{}",
            None,
            |_| "resource-legacy-dm".into(),
            |_| Ok(()),
        )
        .expect("seed legacy disql row");
        let legacy = DatabaseConnectionService::list(&db)
            .expect("list legacy DM")
            .into_iter()
            .find(|item| item.name == "Legacy DM")
            .expect("legacy row remains visible");
        assert_eq!(legacy.driver, "disql");
        assert_eq!(legacy.connection_mode, ConnectionMode::RemoteCli);
        assert_eq!(legacy.capabilities, ResourceCapabilities::default());
        assert!(DatabaseConnectionService::test_saved(&db, legacy.id)
            .await
            .err()
            .expect("legacy disql test is disabled")
            .to_string()
            .contains("旧版达梦 disql/SSH"));
        assert!(DatabaseConnectionService::execute_query(
            &db,
            DatabaseQueryRequest {
                connection_id: legacy.id,
                sql: "SELECT 1".into(),
                database_name: None,
            },
        )
        .is_err());
        let edit_input = serde_json::from_value::<DatabaseConnectionInput>(json!({
            "name": "Legacy DM edited", "engine": "dm", "serverId": 3,
            "host": "legacy.example.test", "port": 5236, "username": "SYSDBA",
            "databaseName": "MAIN"
        }))
        .expect("decode legacy edit");
        let updated = DatabaseConnectionService::update_with_credential_store(
            &db,
            legacy.id,
            edit_input,
            |_, _| Ok(()),
            |_| Ok(()),
        )
        .expect("edit legacy inventory row");
        assert_eq!(updated.name, "Legacy DM edited");
        assert_eq!(updated.driver, "disql");
        assert_eq!(updated.connection_mode, ConnectionMode::RemoteCli);
        assert_eq!(updated.credentials_ref, "resource-legacy-dm");
        assert_eq!(updated.capabilities, ResourceCapabilities::default());
    }

    #[test]
    fn mongo_export_snapshot_is_bound_to_owner_connection_and_sanitized_page() {
        let exports = super::MongoExports::default();
        let mut connection = postgresql_cli_record();
        connection.engine = "mongodb".into();
        connection.driver = "mongosh".into();
        let mut page = super::mongo_browser::browse(
            super::MongoBrowseTarget::Documents {
                database: "fixture".into(),
                collection: "items".into(),
            },
            Some(1),
            None,
            Some("fixture-secret"),
            |_| Ok(r#"REEVE_MONGO_BROWSE:{"items":[{"text":"fixture-secret"}],"hasMore":true}"#.into()),
        ).unwrap();
        let token = exports.begin("fixture-window").unwrap();
        exports.remember("fixture-window", token, connection.clone(), &mut page).unwrap();
        let token = page.export_token.unwrap();
        assert!(exports.get("other-window", &connection, token).is_err());
        assert!(exports.get("fixture-window", &connection, uuid::Uuid::nil()).is_err());
        let snapshot = exports.get("fixture-window", &connection, token).unwrap();
        #[cfg(windows)]
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("fixture.json");
            let target = super::MongoExportTarget::bind(&path).unwrap();
            exports.save_current("fixture-window", &connection, token, &snapshot, &target).unwrap();
            assert_eq!(std::fs::read_to_string(path).unwrap(), "[{\"text\":\"[REDACTED]\"}]\n");
        }
        #[cfg(not(windows))]
        let _ = snapshot;
        connection.credentials_ref = "changed".into();
        assert!(exports.get("fixture-window", &connection, token).is_err());
    }

    #[test]
    fn mongo_export_page_change_rejects_replay_pending_save_and_late_response() {
        let exports = super::MongoExports::default();
        let owner = "fixture-window";
        let connection = postgresql_cli_record();
        let page = || super::mongo_browser::browse(
            super::MongoBrowseTarget::Documents { database: "fixture".into(), collection: "items".into() },
            Some(1), None, None,
            |_| Ok(r#"REEVE_MONGO_BROWSE:{"items":[{"text":"fixture"}],"hasMore":true}"#.into()),
        ).unwrap();
        let first = exports.begin(owner).unwrap();
        exports.remember(owner, first, connection.clone(), &mut page()).unwrap();
        let pending = exports.get(owner, &connection, first).unwrap();
        let second = exports.begin(owner).unwrap();
        assert!(exports.get(owner, &connection, first).is_err());
        let mut late = page();
        exports.remember(owner, first, connection.clone(), &mut late).unwrap();
        assert!(late.export_token.is_none());
        exports.remember(owner, second, connection.clone(), &mut page()).unwrap();
        assert!(exports.get(owner, &connection, second).is_ok());
        exports.revoke(owner, first).unwrap();
        assert!(exports.get(owner, &connection, second).is_ok());

        #[cfg(windows)]
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("pending.json");
            let target = super::MongoExportTarget::bind(&path).unwrap();
            assert!(exports.save_current(owner, &connection, first, &pending, &target).is_err());
            assert!(!path.exists());
            let pending = exports.get(owner, &connection, second).unwrap();
            exports.revoke(owner, second).unwrap();
            assert!(exports.save_current(owner, &connection, second, &pending, &target).is_err());
            assert!(!path.exists());
        }
        #[cfg(not(windows))]
        let _ = pending;
        exports.revoke(owner, second).unwrap();
        assert!(exports.get(owner, &connection, second).is_err());
    }

    #[test]
    #[ignore = "requires local Bash to check argv with a synthetic mongosh function"]
    fn mongo_browser_mongosh_arguments_are_single_argv_values() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let mut connection = postgresql_cli_record();
        connection.host = "fixture.invalid".into();
        connection.port = 27017;
        connection.username = "fixture'\" \\ $marker 中文".into();
        connection.database_name = "auth'\" \\ $marker 中文".into();
        let database = "db'\" \\ $marker 中文\nline";
        let collection = "items'\" \\ $marker 中文\nline";
        let shell = std::env::var_os("MONGO_TEST_BASH").unwrap_or_else(|| "bash".into());
        super::mongo_browser::browse(
            super::MongoBrowseTarget::Documents { database: database.into(), collection: collection.into() },
            None, None, None,
            |expression| {
                let command = super::mongo_command(&connection, expression, true).unwrap();
                let mut process = Command::new(&shell).args(["--noprofile", "--norc"])
                    .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
                let mut stdin = process.stdin.take().unwrap();
                writeln!(stdin, "mongosh() {{ printf '%s\\0' \"$@\"; }}\n{command}").unwrap();
                drop(stdin);
                let output = process.wait_with_output().unwrap();
                assert!(output.status.success());
                let output = String::from_utf8(output.stdout).unwrap();
                let args: Vec<_> = output.split_terminator('\0').collect();
                assert_eq!(args, ["--quiet", "--norc", "--eval", expression, "--host", "fixture.invalid", "--port", "27017", "--username", &connection.username, "--authenticationDatabase", &connection.database_name]);
                assert!(expression.contains(&serde_json::to_string(database).unwrap()));
                assert!(expression.contains(&serde_json::to_string(collection).unwrap()));
                Ok(r#"REEVE_MONGO_BROWSE:{"items":[],"hasMore":false}"#.into())
            },
        ).unwrap();
    }

    #[test]
    fn cli_credentials_travel_only_through_stdin_and_outputs_are_redacted() {
        use super::{
            build_sql_command, checked_cli_output, mongo_command, redis_command,
            validate_cli_password, write_cli_password,
        };
        let password = "Synthetic ' \" $ \\ 中文";
        let mut connection = postgresql_cli_record();
        let postgres = build_sql_command(&connection, true, "SELECT 1", None).expect("psql");
        let postgres_override = build_sql_command(
            &connection,
            true,
            "SELECT 1",
            Some(POSTGRESQL_DATABASE_NAMES[1].0),
        )
        .expect("psql override");
        connection.engine = "clickhouse".into();
        let clickhouse =
            build_sql_command(&connection, true, "SELECT 1", None).expect("clickhouse");
        connection.username = "sample-user".into();
        let mongo = mongo_command(&connection, "1", true).expect("mongosh");
        let redis = redis_command(&connection, true, "PING", None);
        for (command, prompt) in [
            (&postgres, "-W"),
            (&postgres_override, "-W"),
            (&clickhouse, "--ask-password"),
            (&mongo, "--username"),
            (&redis, "--askpass"),
        ] {
            assert!(command.contains(prompt));
            assert!(!command.contains("Synthetic"));
            for variable in ["PGPASSWORD", "REDISCLI_AUTH", " --password ", " --pass "] {
                assert!(!command.contains(variable));
            }
        }
        validate_cli_password(Some(password)).expect("valid password");
        let mut stdin = Vec::new();
        write_cli_password(&mut stdin, password).expect("write dedicated input");
        assert_eq!(stdin, format!("{password}\n").as_bytes());
        assert!(validate_cli_password(Some("invalid\nline")).is_err());
        let diagnostic = format!("echoed {password}");
        let failed = checked_cli_output(
            "redis",
            password.as_bytes().to_vec(),
            diagnostic.as_bytes(),
            1,
            Some(password),
        )
        .expect_err("reject failed CLI");
        assert_eq!(failed, super::RemoteDatabaseFailure::UnknownCliExit);
        assert!(!String::from(AppError::from(failed)).contains("Synthetic"));
        let ok = checked_cli_output(
            "redis",
            format!("column\n{password}").into_bytes(),
            password.as_bytes(),
            0,
            Some(password),
        )
        .expect("successful CLI stdout");
        assert_eq!(ok, "column\n[REDACTED]");
    }

    #[test]
    fn redis_browser_reports_rejected_json_without_masking_other_cli_errors() {
        use super::{check_redis_cli_status, RemoteDatabaseFailure};
        use crate::error::CommandError;

        let diagnostic = "fixture-private-diagnostic\nUnrecognized option or bad number of args for: '--json'\n";
        let error = check_redis_cli_status(diagnostic.as_bytes(), 1, true).unwrap_err();
        let error = CommandError::from(error);
        assert_eq!(error.code, "DRIVER_MISSING");
        assert!(error.message.contains("redis-cli 不支持 --json"));
        assert!(!error.message.contains("fixture-private-diagnostic"));

        let auth = format!("AUTH failed: WRONGPASS fixture-value\n{diagnostic}");
        for (stderr, scan, expected) in [
            (auth.as_bytes(), true, RemoteDatabaseFailure::Authentication),
            (diagnostic.as_bytes(), false, RemoteDatabaseFailure::UnknownCliExit),
            (b"NOPERM cannot use --json here\n".as_slice(), true, RemoteDatabaseFailure::UnknownCliExit),
            (b"Unrecognized option or bad number of args for: '--raw'\n".as_slice(), true, RemoteDatabaseFailure::UnknownCliExit),
        ] {
            assert!(matches!(
                check_redis_cli_status(stderr, 1, scan),
                Err(AppError::RemoteDatabase(error)) if error == expected
            ));
        }
        assert!(check_redis_cli_status(diagnostic.as_bytes(), 0, true).is_ok());
    }

    #[test]
    fn redis_browser_legacy_get_accepts_get_only_acl_and_returns_the_full_value() {
        use super::{checked_cli_output, read_legacy_redis_value};

        let mut connection = mysql_record();
        connection.host = "fixture.invalid".into();
        connection.port = 6379;
        connection.db_index = 2;
        let key = "line\nquote'; $marker *";
        let value = "x".repeat(8192) + "\n";
        let output = read_legacy_redis_value(&connection, Some("fixture-pass"), key, |command| {
            assert_eq!(
                command,
                "redis-cli --askpass -e -h 'fixture.invalid' -p 6379 -n 2 --raw GET 'line\nquote'\\''; $marker *'"
            );
            checked_cli_output("redis", value.as_bytes().to_vec(), &[], 0, Some("fixture-pass"))
                .map_err(AppError::from)
        }).unwrap();
        assert_eq!(output, value);
    }

    #[test]
    fn database_remote_failure_classifies_only_recognized_cli_authentication() {
        use super::{checked_cli_output, probe_result, RemoteDatabaseFailure};

        let password = "fixture-password";
        let cases = [
            ("postgresql", 2, "psql: error: connection to server at \"offline.invalid\" failed: FATAL:  password authentication failed for user \"fixture\""),
            ("postgresql", 2, "psql: error: FATAL:  28P01: fixture-token"),
            ("redis", 1, "AUTH failed: WRONGPASS invalid username-password pair"),
            ("mongodb", 1, "MongoServerError: Authentication failed."),
            ("clickhouse", 4, "Code: 516. DB::Exception: fixture-token (AUTHENTICATION_FAILED)"),
        ];
        for (engine, exit, stderr) in cases {
            let stdout = b"fixture-password fixture-key".to_vec();
            let stderr = format!("{stderr}\nfixture-token");
            let error = checked_cli_output(engine, stdout, stderr.as_bytes(), exit, Some(password))
                .expect_err("negative CLI result");
            assert_eq!(error, RemoteDatabaseFailure::Authentication);
            let legacy = probe_result(Err(error.into()), super::Duration::from_millis(7));
            let object = CommandError::from(AppError::from(error));
            assert_eq!(object.code, "RESOURCE_AUTH_REQUIRED");
            assert_eq!(legacy.error_code, Some("RESOURCE_AUTH_REQUIRED"));
            let combined = format!("{} {}", serde_json::to_string(&legacy).unwrap(), String::from(AppError::from(error)));
            for secret in ["fixture-password", "fixture-key", "fixture-token", "offline.invalid", "psql:"] {
                assert!(!combined.contains(secret));
            }
        }
        for (engine, stderr) in [
            ("postgresql", "psql: error: SQL failed with token fixture-token"),
            ("postgresql", "AUTH failed: WRONGPASS fixture-token"),
            ("redis", ""),
            ("mongodb", "Authentication failed inside a query document"),
        ] {
            for password in [None, Some(password)] {
                assert_eq!(
                    checked_cli_output(engine, b"NOAUTH fixture-token".to_vec(), stderr.as_bytes(), 1, password),
                    Err(RemoteDatabaseFailure::UnknownCliExit),
                );
            }
        }
    }

    #[test]
    fn database_remote_failure_classifies_both_read_streams_and_idle_timeout() {
        use super::{io, probe_result, read_cli_stream, read_cli_streams, CliStream, Duration, RemoteDatabaseFailure, SshErrorCode};

        struct FailingRead(io::ErrorKind);
        impl io::Read for FailingRead {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(self.0, "fixture-private-key fixture-token"))
            }
        }

        let cases = [
            (io::ErrorKind::ConnectionReset, None, RemoteDatabaseFailure::Interrupted, "RESOURCE_CONNECTION_INTERRUPTED"),
            (io::ErrorKind::Other, Some(SshErrorCode::Session(-43)), RemoteDatabaseFailure::Interrupted, "RESOURCE_CONNECTION_INTERRUPTED"),
            (io::ErrorKind::TimedOut, None, RemoteDatabaseFailure::Timeout, "RESOURCE_CONNECT_TIMEOUT"),
            (io::ErrorKind::Other, Some(SshErrorCode::Session(-30)), RemoteDatabaseFailure::Timeout, "RESOURCE_CONNECT_TIMEOUT"),
            (io::ErrorKind::Other, None, RemoteDatabaseFailure::UnknownTransport, "RESOURCE_SSH_UNKNOWN"),
        ];
        for (kind, code, expected, expected_code) in cases {
            for failed_stdout in [true, false] {
                let mut failed = FailingRead(kind);
                let mut healthy = io::Cursor::new(b"partial fixture-key");
                let err = read_cli_streams(
                    |stream, buffer| {
                        if matches!(stream, CliStream::Stdout) == failed_stdout {
                            read_cli_stream(&mut failed, buffer, || code)
                        } else {
                            read_cli_stream(&mut healthy, buffer, || None)
                        }
                    },
                    || false,
                    Duration::ZERO,
                )
                .expect_err("transport failure");
                assert_eq!(err, expected);
                let json = serde_json::to_value(probe_result(Err(err.into()), Duration::ZERO)).unwrap();
                assert_eq!(json["errorCode"], expected_code);
                assert!(!json.to_string().contains("fixture"));
            }
        }
        assert_eq!(
            read_cli_streams(
                |_, buffer| read_cli_stream(&mut FailingRead(io::ErrorKind::WouldBlock), buffer, || None),
                || false,
                Duration::ZERO,
            ),
            Err(RemoteDatabaseFailure::Timeout),
        );
    }

    #[test]
    fn database_remote_failure_drains_stderr_without_returning_it() {
        use super::{checked_cli_output, io, read_cli_stream, read_cli_streams, CliStream, Duration};
        use std::cell::Cell;

        let diagnostic = vec![b'x'; 65536];
        let stdout = b"col\nvalue\n";
        let remaining = Cell::new(diagnostic.len() + stdout.len());
        let mut stdout = io::Cursor::new(stdout);
        let mut stderr = io::Cursor::new(diagnostic);
        let (output, diagnostic) = read_cli_streams(
            |stream, buffer| {
                let count = match stream {
                    CliStream::Stdout => read_cli_stream(&mut stdout, buffer, || None),
                    CliStream::Stderr => read_cli_stream(&mut stderr, buffer, || None),
                }?;
                remaining.set(remaining.get() - count);
                Ok(count)
            },
            || remaining.get() == 0,
            Duration::ZERO,
        )
        .expect("both streams drained");
        assert_eq!(diagnostic.len(), 32 * 1024);
        assert_eq!(checked_cli_output("redis", output, &diagnostic, 0, None).unwrap(), "col\nvalue\n");
    }

    fn store_connection(db: &Database, engine: &str, path: &str, capabilities: &str) -> i64 {
        let local = engine == "sqlite";
        db.add_database_connection(
            "Before",
            if local { 0 } else { 1 },
            engine,
            path,
            if local { 0 } else { 3306 },
            "",
            "",
            0,
            false,
            "",
            "",
            false,
            "default",
            "sql",
            "native",
            capabilities,
            "",
            "",
            "{}",
            None,
            super::owned_credential_account,
            |_| Ok(()),
        )
        .expect("save connection")
        .id
    }

    fn connection_write_fixture() -> (Database, Connection, DatabaseConnectionInput) {
        let uri = format!("file:{}?mode=memory&cache=shared", uuid::Uuid::new_v4());
        let db = Database::init(&uri).expect("init memory database");
        let sqlite = Connection::open(&uri).expect("open shared memory database");
        sqlite
            .execute_batch(
                "CREATE TABLE commit_check (
                    connection_id INTEGER REFERENCES database_connections(id)
                        DEFERRABLE INITIALLY DEFERRED
                );",
            )
            .expect("install deferred constraint");
        let input = serde_json::from_value(json!({
            "name": "After", "engine": "mysql", "serverId": 1,
            "host": "synthetic.invalid", "port": 3307, "password": "fixture value"
        }))
        .expect("decode connection input");
        (db, sqlite, input)
    }

    #[test]
    fn create_rolls_back_insert_reference_readback_and_commit_failures() {
        use std::{cell::RefCell, collections::HashMap};

        let (db, sqlite, input) = connection_write_fixture();
        let request_id = Some(uuid::Uuid::new_v4());
        let old_id = store_connection(&db, "mysql", "old.invalid", "{}");
        let original =
            serde_json::to_value(lookup_connection(&db, old_id).expect("old connection"))
                .expect("serialize old connection");
        let entries = RefCell::new(HashMap::new());
        let attempts = std::cell::Cell::new(0);
        let save = |account: &str, password: &str| {
            attempts.set(attempts.get() + 1);
            entries
                .borrow_mut()
                .insert(account.to_owned(), password.to_owned());
            Ok(())
        };
        let remove = |account: &str| {
            entries.borrow_mut().remove(account);
            Ok(())
        };
        for (trigger, expected_writes) in [
            (
                "BEFORE INSERT ON database_connections
              BEGIN SELECT RAISE(ABORT, 'insert failed'); END;",
                0,
            ),
            (
                "BEFORE UPDATE OF credentials_ref ON database_connections
              BEGIN SELECT RAISE(ABORT, 'reference write failed'); END;",
                0,
            ),
            (
                "AFTER UPDATE OF credentials_ref ON database_connections
              BEGIN UPDATE database_connections SET category='invalid' WHERE id=NEW.id; END;",
                0,
            ),
            (
                "BEFORE INSERT ON resource_connection_save_requests
              BEGIN SELECT RAISE(ABORT, 'request record insert failed'); END;",
                0,
            ),
            (
                "AFTER UPDATE OF credentials_ref ON database_connections
              BEGIN INSERT INTO commit_check VALUES(-1); END;",
                2,
            ),
        ] {
            sqlite
                .execute_batch(&format!("CREATE TRIGGER fail_write {trigger}"))
                .expect("inject failure");
            attempts.set(0);
            for _ in 0..2 {
                let error = DatabaseConnectionService::create_with_credential_store(
                    &db,
                    input.clone(),
                    request_id,
                    save,
                    remove,
                )
                .expect_err("reject the save");
                assert!(matches!(error, AppError::Database(_)), "{error}");
                let rows = db
                    .get_all_database_connections()
                    .expect("list after failure");
                assert_eq!(rows.len(), 1);
                assert_eq!(
                    serde_json::to_value(&rows[0]).expect("serialize row"),
                    original
                );
                assert!(entries.borrow().is_empty());
                let requests: i64 = sqlite
                    .query_row(
                        "SELECT COUNT(*) FROM resource_connection_save_requests",
                        [],
                        |row| row.get(0),
                    )
                    .expect("count rolled back requests");
                assert_eq!(requests, 0);
            }
            assert_eq!(attempts.get(), expected_writes);
            sqlite
                .execute_batch("DROP TRIGGER fail_write")
                .expect("remove injection");
        }

        let created = DatabaseConnectionService::create_with_credential_store(
            &db, input, request_id, save, remove,
        )
        .expect("retry save");
        assert_eq!(db.get_all_database_connections().expect("list").len(), 2);
        assert_eq!(created.name, "After");
        assert!(
            DatabaseCredentialRef::from_connection(&created)
                .expect("reference")
                .owned
        );
        assert_eq!(
            *entries.borrow(),
            HashMap::from([(created.credentials_ref, "fixture value".into())])
        );
    }

    #[test]
    fn create_credential_failure_leaves_no_row_even_when_cleanup_fails() {
        use std::{cell::RefCell, collections::HashMap};

        let (db, sqlite, input) = connection_write_fixture();
        let request_id = Some(uuid::Uuid::new_v4());
        sqlite
            .execute_batch(
                "CREATE TRIGGER reject_delete BEFORE DELETE ON database_connections
             BEGIN SELECT RAISE(ABORT, 'compensating delete disabled'); END;",
            )
            .expect("disable compensating delete");
        let entries = RefCell::new(HashMap::new());
        let error = DatabaseConnectionService::create_with_credential_store(
            &db,
            input.clone(),
            request_id,
            |account, password| {
                entries
                    .borrow_mut()
                    .insert(account.to_owned(), password.to_owned());
                Err(AppError::Custom("simulated partial write".into()))
            },
            |_| Err(AppError::Custom("simulated cleanup failure".into())),
        )
        .expect_err("report credential failure");
        assert!(matches!(error, AppError::Custom(message) if message == "simulated partial write"));
        assert!(db.get_all_database_connections().expect("list").is_empty());
        assert_eq!(entries.borrow().len(), 1);

        let clean_retry = DatabaseConnectionService::create_with_credential_store(
            &db,
            DatabaseConnectionInput {
                password: None,
                ..input.clone()
            },
            request_id,
            |_, _| panic!("password-free retry must not write credentials"),
            |_| panic!("password-free retry must not remove credentials"),
        )
        .expect("retry without password");
        assert_eq!(db.get_all_database_connections().expect("list").len(), 1);
        assert_eq!(
            clean_retry.credentials_ref,
            owned_credential_account(clean_retry.id)
        );
        assert!(!entries.borrow().contains_key(&clean_retry.credentials_ref));
        // 失败事务的 ID 可重用，但失败时准备的条目不会成为重试连接的回退凭据。
        assert!(entries
            .borrow()
            .keys()
            .all(|account| account.starts_with(&format!("{}-", clean_retry.credentials_ref))));
    }

    #[test]
    fn save_replay_after_lost_ipc_response_returns_the_same_connection_and_credential() {
        use std::{cell::RefCell, collections::HashMap};

        let uri = format!("file:{}?mode=memory&cache=shared", uuid::Uuid::new_v4());
        let db = Database::init(&uri).expect("init memory database");
        let sqlite = Connection::open(&uri).expect("keep memory database alive");
        let request_id = Some(uuid::Uuid::new_v4());
        let input: DatabaseConnectionInput = serde_json::from_value(json!({
            "name": "Retry", "engine": "mysql", "serverId": 1,
            "host": "synthetic.invalid", "port": 3306, "password": "fixture value"
        }))
        .expect("decode request");
        let entries = RefCell::new(HashMap::new());
        let writes = std::cell::Cell::new(0);
        let invoke = |db: &Database, input, id, drop_response| {
            let response = DatabaseConnectionService::create_with_credential_store(
                db,
                input,
                id,
                |account, password| {
                    writes.set(writes.get() + 1);
                    entries
                        .borrow_mut()
                        .insert(account.to_owned(), password.to_owned());
                    Ok(())
                },
                |_| panic!("successful save and replay require no credential cleanup"),
            )?;
            if drop_response {
                return Err(AppError::Custom("simulated lost IPC response".into()));
            }
            Ok(response)
        };
        assert!(matches!(
            invoke(&db, input.clone(), request_id, true),
            Err(AppError::Custom(message)) if message == "simulated lost IPC response"
        ));
        let committed = db
            .get_all_database_connections()
            .expect("first save committed");
        assert_eq!(committed.len(), 1);
        drop(db);

        let db = Database::init(&uri).expect("reopen memory database on another handle");
        let replay = invoke(&db, input.clone(), request_id, false).expect("replay request");
        assert_eq!(replay.id, committed[0].id);
        assert_eq!(replay.credentials_ref, committed[0].credentials_ref);
        assert_eq!(
            db.get_all_database_connections()
                .expect("list after replay")
                .len(),
            1
        );
        assert_eq!(writes.get(), 1);
        assert_eq!(
            *entries.borrow(),
            HashMap::from([(replay.credentials_ref.clone(), "fixture value".into())])
        );
        let ledger: (String, i64) = sqlite
            .query_row(
                "SELECT request_id, connection_id FROM resource_connection_save_requests",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read request record");
        assert_eq!(
            ledger,
            (request_id.expect("request id").to_string(), replay.id)
        );

        let new_request = invoke(&db, input.clone(), Some(uuid::Uuid::new_v4()), false)
            .expect("same configuration can be saved with a new request");
        assert_ne!(new_request.id, replay.id);
        assert_ne!(new_request.credentials_ref, replay.credentials_ref);
        let legacy = invoke(&db, input.clone(), None, false).expect("save without a request id");
        assert_ne!(legacy.id, new_request.id);
        assert_eq!(writes.get(), 3);

        assert!(db
            .delete_database_connection(replay.id)
            .expect("delete original row"));
        assert!(matches!(
            invoke(&db, input, request_id, false),
            Err(AppError::NotFound(_))
        ));
        assert_eq!(writes.get(), 3);
        assert_eq!(
            db.get_all_database_connections()
                .expect("list after stale replay")
                .len(),
            2
        );
    }

    #[test]
    fn update_rolls_back_readback_and_commit_failures_before_cleaning_old_credentials() {
        use std::{cell::RefCell, collections::HashMap};

        let (db, sqlite, input) = connection_write_fixture();
        let id = store_connection(&db, "mysql", "old.invalid", "{}");
        let before = lookup_connection(&db, id).expect("old connection");
        let old_account = before.credentials_ref.clone();
        let original = serde_json::to_value(&before).expect("serialize old connection");
        let old_entry = HashMap::from([(old_account.clone(), "old fixture value".to_string())]);
        let entries = RefCell::new(old_entry.clone());
        let save = |account: &str, password: &str| {
            entries
                .borrow_mut()
                .insert(account.to_owned(), password.to_owned());
            Ok(())
        };
        let remove = |account: &str| {
            assert_ne!(account, old_account, "old credential was still referenced");
            entries.borrow_mut().remove(account);
            Ok(())
        };
        for trigger in [
            "BEFORE UPDATE ON database_connections
             BEGIN SELECT RAISE(ABORT, 'update failed'); END;",
            "AFTER UPDATE OF name ON database_connections
             BEGIN UPDATE database_connections SET category='invalid' WHERE id=NEW.id; END;",
            "AFTER UPDATE OF name ON database_connections
             BEGIN UPDATE database_connections SET credentials_ref='' WHERE id=NEW.id; END;",
            "AFTER UPDATE OF name ON database_connections
             BEGIN INSERT INTO commit_check VALUES(-1); END;",
        ] {
            sqlite
                .execute_batch(&format!("CREATE TRIGGER fail_write {trigger}"))
                .expect("inject failure");
            for _ in 0..2 {
                let error = DatabaseConnectionService::update_with_credential_store(
                    &db,
                    id,
                    input.clone(),
                    save,
                    remove,
                )
                .expect_err("reject the update");
                assert!(matches!(error, AppError::Database(_)), "{error}");
                let current = lookup_connection(&db, id).expect("preserved row");
                assert_eq!(
                    serde_json::to_value(current).expect("serialize row"),
                    original
                );
                assert_eq!(*entries.borrow(), old_entry);
            }
            sqlite
                .execute_batch("DROP TRIGGER fail_write")
                .expect("remove injection");
        }
        let updated = DatabaseConnectionService::update_with_credential_store(
            &db,
            id,
            input,
            save,
            |account| {
                assert_eq!(account, old_account);
                Err(AppError::Custom(
                    "simulated old credential cleanup failure".into(),
                ))
            },
        )
        .expect("committed update stays successful after cleanup failure");
        let written = lookup_connection(&db, id).expect("committed row");
        assert_eq!(
            serde_json::to_value(&updated).expect("response"),
            serde_json::to_value(written).expect("stored")
        );
        assert_eq!(updated.name, "After");
        assert_ne!(updated.credentials_ref, old_account);
        assert_eq!(
            entries
                .borrow()
                .get(&updated.credentials_ref)
                .map(String::as_str),
            Some("fixture value")
        );
    }

    #[test]
    fn credential_write_failure_preserves_connection_and_old_credential() {
        use std::{cell::RefCell, collections::HashMap};

        let app_db = tempfile::NamedTempFile::new().expect("app database");
        let path = app_db.path().to_str().expect("app database path");
        let db = Database::init(path).expect("init");
        let id = store_connection(&db, "mysql", "old.example.test", "{}");
        let before = super::lookup_connection(&db, id).expect("old record");
        let old_account = before.credentials_ref.clone();
        let entries = RefCell::new(HashMap::from([(
            old_account.clone(),
            "old value".to_string(),
        )]));
        let input = serde_json::from_value::<DatabaseConnectionInput>(json!({
            "name": "After", "engine": "mysql", "serverId": 1,
            "host": "new.example.test", "port": 3307, "password": "new value"
        }))
        .expect("input");
        let remove = |account: &str| {
            entries.borrow_mut().remove(account);
            Ok(())
        };
        let error = DatabaseConnectionService::update_with_credential_store(
            &db,
            id,
            input.clone(),
            |account, password| {
                assert_ne!(account, old_account);
                entries
                    .borrow_mut()
                    .insert(account.to_owned(), password.to_owned());
                Err(AppError::Custom(
                    "simulated credential write failure".into(),
                ))
            },
            remove,
        )
        .expect_err("failed password write");
        assert!(error.to_string().contains("simulated"));
        let current = super::lookup_connection(&db, id).expect("preserved record");
        assert_eq!(
            serde_json::to_value(current).expect("record"),
            serde_json::to_value(&before).expect("record")
        );
        assert_eq!(
            *entries.borrow(),
            HashMap::from([(old_account.clone(), "old value".into())])
        );

        let sqlite = Connection::open(path).expect("open app database");
        sqlite
            .execute_batch(
                "CREATE TRIGGER reject_update BEFORE UPDATE ON database_connections
             BEGIN SELECT RAISE(ABORT, 'simulated database failure'); END;",
            )
            .expect("install failing trigger");
        let save = |account: &str, password: &str| {
            assert_eq!(
                super::lookup_connection(&db, id)?.credentials_ref,
                old_account
            );
            entries
                .borrow_mut()
                .insert(account.to_owned(), password.to_owned());
            Ok(())
        };
        assert!(matches!(
            DatabaseConnectionService::update_with_credential_store(
                &db,
                id,
                input.clone(),
                save,
                remove
            ),
            Err(AppError::Database(_))
        ));
        assert_eq!(
            serde_json::to_value(super::lookup_connection(&db, id).expect("preserved record"))
                .expect("record"),
            serde_json::to_value(&before).expect("record")
        );
        assert_eq!(
            *entries.borrow(),
            HashMap::from([(old_account.clone(), "old value".into())])
        );
        sqlite
            .execute_batch("DROP TRIGGER reject_update")
            .expect("remove failing trigger");

        let updated =
            DatabaseConnectionService::update_with_credential_store(&db, id, input, save, remove)
                .expect("rotate password");
        assert_eq!(updated.name, "After");
        assert_eq!(updated.port, 3307);
        assert!(matches!(
            super::get_password(&db, &before),
            Err(AppError::ResourceAuthRequired(_))
        ));
        assert!(
            DatabaseCredentialRef::from_connection(&updated)
                .expect("rotated reference")
                .owned
        );
        assert_eq!(
            *entries.borrow(),
            HashMap::from([(updated.credentials_ref, "new value".into())])
        );
    }

    #[test]
    fn service_gates_reads_writes_and_schema_changes_with_persisted_capabilities() {
        use crate::models::DatabaseQueryRequest;
        let file = tempfile::NamedTempFile::new().expect("SQLite file");
        let sqlite = Connection::open(file.path()).expect("open SQLite");
        sqlite
            .execute_batch("CREATE TABLE items (id INTEGER)")
            .expect("seed");
        let db = Database::init(":memory:").expect("init");
        let path = file.path().to_str().expect("file path");
        let read_only = store_connection(
            &db,
            "sqlite",
            path,
            r#"{"executeRead":true,"executeWrite":false}"#,
        );
        let disabled = store_connection(
            &db,
            "sqlite",
            path,
            r#"{"executeRead":false,"executeWrite":false}"#,
        );
        let schema_disabled = store_connection(
            &db,
            "sqlite",
            path,
            r#"{"executeRead":true,"executeWrite":true}"#,
        );
        let run = |connection_id, sql: &str| {
            DatabaseConnectionService::execute_query(
                &db,
                DatabaseQueryRequest {
                    connection_id,
                    sql: sql.to_owned(),
                    database_name: None,
                },
            )
        };
        assert!(run(read_only, "WITH x AS (SELECT 1 AS id) SELECT id FROM x").is_ok());
        for sql in [
            "/* comment */ INSERT INTO items VALUES (1)",
            "WITH x AS (SELECT 1) INSERT INTO items SELECT * FROM x",
            "SELECT 1; DELETE FROM items",
        ] {
            assert!(matches!(
                run(read_only, sql),
                Err(AppError::ResourceUnsupported(_))
            ));
        }
        assert!(matches!(
            run(disabled, "SELECT 1"),
            Err(AppError::ResourceUnsupported(_))
        ));
        assert!(matches!(
            DatabaseConnectionService::drop_database_column(
                &db,
                schema_disabled,
                None,
                "items",
                "id"
            ),
            Err(AppError::ResourceUnsupported(_))
        ));
        assert!(matches!(
            run(schema_disabled, "ALTER TABLE items ADD COLUMN extra TEXT"),
            Err(AppError::ResourceUnsupported(_))
        ));
        assert!(matches!(
            run(
                schema_disabled,
                "SELECT 1; ALTER TABLE items ADD COLUMN extra TEXT"
            ),
            Err(AppError::ResourceUnsupported(_))
        ));
        assert_eq!(
            sqlite
                .query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))
                .expect("count"),
            0
        );
    }

    #[test]
    fn generic_sql_classification_fails_closed_before_credentials_and_driver() {
        use crate::models::{DatabaseQueryRequest, DatabaseQueryResult};
        use std::cell::Cell;

        let file = tempfile::NamedTempFile::new().expect("SQLite file");
        let sqlite = Connection::open(file.path()).expect("open synthetic SQLite");
        sqlite
            .execute_batch("CREATE TABLE items (id INTEGER)")
            .expect("seed synthetic SQLite");
        drop(sqlite);

        let db = Database::init(":memory:").expect("init app database");
        let path = file.path().to_str().expect("SQLite path");
        let full = store_connection(
            &db,
            "sqlite",
            path,
            r#"{"executeRead":true,"executeWrite":true,"schemaMutation":true}"#,
        );
        let no_write = store_connection(
            &db,
            "sqlite",
            path,
            r#"{"executeRead":true,"executeWrite":false,"schemaMutation":true}"#,
        );
        let no_schema = store_connection(
            &db,
            "sqlite",
            path,
            r#"{"executeRead":true,"executeWrite":true,"schemaMutation":false}"#,
        );
        let no_read = store_connection(
            &db,
            "sqlite",
            path,
            r#"{"executeRead":false,"executeWrite":true,"schemaMutation":true}"#,
        );
        let run = |connection_id, sql: &str| {
            let credential_calls = Cell::new(0);
            let driver_calls = Cell::new(0);
            let result = DatabaseConnectionService::execute_query_with(
                &db,
                DatabaseQueryRequest {
                    connection_id,
                    sql: sql.to_owned(),
                    database_name: None,
                },
                |_, _| {
                    credential_calls.set(credential_calls.get() + 1);
                    Ok(None)
                },
                |_, _, _, _, _| {
                    driver_calls.set(driver_calls.get() + 1);
                    Ok(DatabaseQueryResult {
                        columns: vec![],
                        rows: vec![],
                        affected_rows: 0,
                        time_ms: 0,
                    })
                },
            );
            (result, credential_calls.get(), driver_calls.get())
        };

        for (sql, is_parse_failure) in [("SELECT FROM", true), ("PRAGMA user_version", false)] {
            let (result, credentials, driver) = run(full, sql);
            if is_parse_failure {
                assert!(
                    matches!(result, Err(AppError::InvalidInput(_))),
                    "SQL: {sql}"
                );
            } else {
                assert!(
                    matches!(result, Err(AppError::ResourceUnsupported(_))),
                    "SQL: {sql}"
                );
            }
            assert_eq!((credentials, driver), (0, 0), "SQL: {sql}");
        }

        let ddl_and_dml = "CREATE TABLE staged (id INTEGER); INSERT INTO staged VALUES (1)";
        let (result, credentials, driver) = run(no_write, ddl_and_dml);
        assert!(matches!(result, Err(AppError::ResourceUnsupported(_))));
        assert_eq!((credentials, driver), (0, 0));

        let (result, credentials, driver) = run(no_schema, ddl_and_dml);
        assert!(matches!(result, Err(AppError::ResourceUnsupported(_))));
        assert_eq!((credentials, driver), (0, 0));

        let read_and_write = "SELECT 1; INSERT INTO items VALUES (1)";
        let (result, credentials, driver) = run(no_write, read_and_write);
        assert!(matches!(result, Err(AppError::ResourceUnsupported(_))));
        assert_eq!((credentials, driver), (0, 0));

        let (result, credentials, driver) = run(no_read, read_and_write);
        assert!(matches!(result, Err(AppError::ResourceUnsupported(_))));
        assert_eq!((credentials, driver), (0, 0));

        let (result, credentials, driver) = run(no_write, "SELECT id FROM items; SELECT 1");
        assert!(result.is_ok());
        assert_eq!((credentials, driver), (1, 1));
    }
}
