use std::net::IpAddr;
use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use sqlparser::ast::{Expr, Query, Select, SetExpr, Statement, TableFactor, Visit, Visitor};
use sqlparser::dialect::{
    ClickHouseDialect, Dialect, GenericDialect, MsSqlDialect, MySqlDialect, PostgreSqlDialect,
    SQLiteDialect,
};
use sqlparser::parser::Parser;

use crate::database::Database;
use crate::error::AppError;
use crate::models::{ConnectionMode, DatabaseConnection, ResourceCapabilities, ResourceCategory};

pub(super) fn normalize_engine(engine: &str) -> String {
    let engine = engine.trim().to_ascii_lowercase();
    match engine.as_str() {
        "postgres" => "postgresql".into(),
        "microsoft sql server" | "mssql" | "sql_server" | "sql-server" => "sqlserver".into(),
        "mongo" => "mongodb".into(),
        "dameng" | "dm8" | "达梦" => "dm".into(),
        _ => engine,
    }
}

pub struct ResourceAdapter {
    pub driver: &'static str,
    pub category: ResourceCategory,
    pub mode: ConnectionMode,
    pub capabilities: ResourceCapabilities,
}

impl ResourceAdapter {
    pub fn for_engine(engine: &str) -> Result<Self, AppError> {
        let engine = normalize_engine(engine);
        let driver = match engine.as_str() {
            "postgresql" => "psql",
            "redis" => "redis-cli",
            #[cfg(feature = "consul-product")]
            "consul" => "consul-http",
            "mongodb" => "mongosh",
            "elasticsearch" | "opensearch" => "search-http",
            "minio" => "minio-s3",
            "clickhouse" => "clickhouse-client",
            // DM records are saveable for inventory purposes. No DM Agent is
            // shipped yet, so this adapter deliberately exposes no operations.
            "dm" => "dm-agent-unavailable",
            "sqlite" => "sqlite-native",
            "mysql" | "mariadb" | "tidb" => "mysql-native",
            "oracle" => "oracle-native",
            "sqlserver" => "sqlserver-native",
            _ => return Err(unsupported("当前数据库引擎尚未接入")),
        };
        let mut capabilities = ResourceCapabilities::for_engine(&engine);
        if engine == "mongodb" {
            // 导出只保存已读取并脱敏的当前页。
            capabilities.export = true;
        }
        Ok(Self {
            driver,
            category: ResourceCategory::for_engine(&engine),
            mode: ConnectionMode::for_engine(&engine),
            capabilities,
        })
    }

    pub fn for_connection(connection: &DatabaseConnection) -> Result<Self, AppError> {
        let adapter = Self::for_engine(&connection.engine)?;
        if normalize_engine(&connection.engine) == "dm" {
            if connection.driver == "disql"
                || connection.connection_mode == ConnectionMode::RemoteCli
            {
                return Err(unsupported(
                    "旧版达梦 disql/SSH 连接仅保留记录，当前已禁用测试、查询及对象操作",
                ));
            }
            if connection.driver == adapter.driver
                && connection.connection_mode == ConnectionMode::Agent
            {
                return Err(unsupported(
                    "达梦受控 Agent/helper 当前不可用，连接仅可保存和查看，所有数据库操作已禁用",
                ));
            }
            return Err(unsupported(
                "达梦连接使用未知驱动或连接模式，当前已禁用所有数据库操作",
            ));
        }
        if adapter.driver == "consul-http" {
            // 旧版本没有可执行的 Consul 连接，不能将未知驱动升级为有权读取凭据的连接。
            if connection.driver != adapter.driver
                || connection.category != adapter.category
                || connection.connection_mode != adapter.mode
            {
                return Err(unsupported("Consul 连接类型或驱动无效"));
            }
            validate_consul(connection)?;
            ResourceParams::from_adapter(connection, &adapter)?;
        }
        let driver = connection.driver.trim();
        // v25 迁移使用了 mariadb-native，部分旧引擎别名也会被迁移为 unavailable。
        let legacy_driver = matches!(driver, "" | "unavailable")
            || (adapter.driver == "mysql-native"
                && normalize_engine(&connection.engine) == "mariadb"
                && driver == "mariadb-native");
        if connection.connection_mode == ConnectionMode::Agent
            || (!legacy_driver
                && (connection.connection_mode != adapter.mode || driver != adapter.driver))
        {
            return Err(unsupported("当前数据库驱动或连接模式尚未接入"));
        }
        Ok(adapter)
    }
}

pub(super) fn effective_capabilities(
    connection: &DatabaseConnection,
) -> Result<ResourceCapabilities, AppError> {
    let adapter = ResourceAdapter::for_connection(connection)?;
    let registered = adapter.capabilities;
    let saved = &connection.capabilities;
    // v25 的空快照和旧 mongosh 登记具有相同默认权限，后者关闭了命名空间和导出。
    let legacy_mongo = if adapter.driver == "mongosh" {
        let mut legacy = ResourceCapabilities::for_engine("mongodb");
        legacy.list_namespaces = saved.list_namespaces;
        saved == &legacy
    } else {
        false
    };
    // 目录和健康读取还分别依赖 listObjects 和 testConnection。
    let consul = adapter.driver == "consul-http";
    Ok(ResourceCapabilities {
        test_connection: registered.test_connection && saved.test_connection,
        list_namespaces: registered.list_namespaces && (saved.list_namespaces || legacy_mongo),
        list_objects: registered.list_objects && saved.list_objects && (!consul || saved.execute_read),
        inspect_object: registered.inspect_object && saved.inspect_object,
        execute_read: registered.execute_read && saved.execute_read
            && (!consul || saved.list_objects || saved.test_connection),
        execute_write: registered.execute_write && saved.execute_write,
        export: registered.export && (saved.export || legacy_mongo),
        schema_mutation: registered.schema_mutation && saved.schema_mutation,
        compatibility: registered.compatibility.clone(),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceConnectionPage {
    pub items: Vec<DatabaseConnection>,
    pub next_cursor: Option<i64>,
}

pub fn list_connections(
    db: &Database,
    limit: Option<u16>,
    cursor: Option<i64>,
) -> Result<ResourceConnectionPage, AppError> {
    const MAX_PAGE_SIZE: u16 = 200;
    let limit = limit.unwrap_or(MAX_PAGE_SIZE);
    if limit == 0 || limit > MAX_PAGE_SIZE || cursor.is_some_and(|id| id <= 0) {
        return Err(invalid("资源连接分页参数无效"));
    }
    let mut items = db.list_database_connections_page(cursor, limit + 1)?;
    let has_more = items.len() > usize::from(limit);
    items.truncate(usize::from(limit));
    for connection in &mut items {
        // 允许展示旧版或当前未接入的连接，同时禁用其操作。
        connection.capabilities = effective_capabilities(connection).unwrap_or_default();
    }
    let next_cursor = items.last().filter(|_| has_more).map(|item| item.id);
    Ok(ResourceConnectionPage { items, next_cursor })
}

pub fn connection_capabilities(db: &Database, id: i64) -> Result<ResourceCapabilities, AppError> {
    let connection = db
        .get_database_connection(id)?
        .ok_or_else(|| AppError::NotFound("资源连接不存在".into()))?;
    effective_capabilities(&connection)
}

pub(super) fn require_capability(supported: bool, operation: &str) -> Result<(), AppError> {
    if supported {
        Ok(())
    } else {
        Err(AppError::ResourceUnsupported(format!(
            "当前连接未启用{operation}能力"
        )))
    }
}

pub(super) fn sql_requirements(
    engine: &str,
    sql: &str,
    restrict_functions: bool,
) -> Result<SqlRequirements, AppError> {
    let engine = normalize_engine(engine);
    // 解析器可能跳过 MySQL 可执行注释或无法识别 psql 客户端元命令。
    if sql.contains('\0')
        || (matches!(engine.as_str(), "mysql" | "mariadb" | "tidb")
            && ["/*!", "/*M!", "/*m!"]
                .iter()
                .any(|marker| sql.contains(marker)))
    {
        return Err(unclassified_sql());
    }
    let dialect: &dyn Dialect = match engine.as_str() {
        "mysql" | "mariadb" | "tidb" => &MySqlDialect {},
        "postgresql" => &PostgreSqlDialect {},
        "sqlite" => &SQLiteDialect {},
        "sqlserver" => &MsSqlDialect {},
        "clickhouse" => &ClickHouseDialect {},
        _ => &GenericDialect {},
    };
    // 解析错误可能包含原始 SQL，返回固定诊断以避免回显其中的值。
    let statements = Parser::parse_sql(dialect, sql)
        .map_err(|_| AppError::InvalidInput("无法解析 SQL 批次".into()))?;
    if statements.is_empty() {
        return Err(AppError::InvalidInput("SQL 批次不包含语句".into()));
    }
    let mut classifier = SqlClassifier {
        required: SqlRequirements::default(),
        restrict_functions,
    };
    // 每条语句及其嵌套操作共用同一权限集合，任一无法分类的操作使整批无效。
    if statements.visit(&mut classifier).is_break() {
        return Err(unclassified_sql());
    }
    Ok(classifier.required)
}

fn unclassified_sql() -> AppError {
    AppError::ResourceUnsupported("无法确定 SQL 批次所需的权限".into())
}

#[derive(Default)]
pub(super) struct SqlRequirements {
    pub(super) execute_read: bool,
    pub(super) execute_write: bool,
    pub(super) schema_mutation: bool,
}

struct SqlClassifier {
    required: SqlRequirements,
    restrict_functions: bool,
}

impl Visitor for SqlClassifier {
    type Break = ();

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        match statement {
            Statement::Query(_)
            | Statement::ExplainTable { .. }
            | Statement::ShowColumns { .. }
            | Statement::ShowCreate { .. }
            | Statement::ShowDatabases { .. }
            | Statement::ShowSchemas { .. }
            | Statement::ShowTables { .. }
            | Statement::ShowVariable { .. }
            | Statement::ShowVariables { .. }
            | Statement::ShowViews { .. } => self.required.execute_read = true,
            Statement::Explain { analyze, .. } => {
                self.required.execute_read = true;
                self.required.execute_write |= *analyze;
            }
            Statement::Insert(insert) => {
                self.required.execute_write = true;
                self.required.execute_read |= insert.returning.is_some() || insert.output.is_some();
            }
            Statement::Update(update) => {
                self.required.execute_write = true;
                self.required.execute_read |= update.returning.is_some() || update.output.is_some();
            }
            Statement::Delete(delete) => {
                self.required.execute_write = true;
                self.required.execute_read |= delete.returning.is_some() || delete.output.is_some();
            }
            Statement::Merge(merge) => {
                self.required.execute_write = true;
                self.required.execute_read |= merge.output.is_some();
            }
            Statement::StartTransaction { .. }
            | Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::Savepoint { .. }
            | Statement::ReleaseSavepoint { .. } => self.required.execute_write = true,
            Statement::CreateTable(table) => {
                self.required.schema_mutation = true;
                // CREATE TABLE AS 同时读取查询并填充新表。
                self.required.execute_read |= table.query.is_some();
                self.required.execute_write |= table.query.is_some();
            }
            Statement::CreateView(view) => {
                self.required.schema_mutation = true;
                self.required.execute_read |= view.materialized;
                self.required.execute_write |= view.materialized;
            }
            Statement::CreateIndex(_)
            | Statement::CreateVirtualTable { .. }
            | Statement::CreateSchema { .. }
            | Statement::CreateDatabase { .. }
            | Statement::CreateSequence { .. }
            | Statement::AlterTable(_)
            | Statement::AlterSchema(_)
            | Statement::AlterIndex { .. }
            | Statement::AlterView { .. }
            | Statement::Drop { .. }
            | Statement::Truncate(_)
            | Statement::RenameTable(_)
            | Statement::Comment { .. }
            | Statement::Grant(_)
            | Statement::Revoke(_) => self.required.schema_mutation = true,
            _ => return ControlFlow::Break(()),
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if !query.pipe_operators.is_empty() || query.settings.is_some() {
            return ControlFlow::Break(());
        }
        self.required.execute_write |= !query.locks.is_empty();
        match query.body.as_ref() {
            SetExpr::Delete(_) | SetExpr::Merge(_) => self.required.execute_write = true,
            SetExpr::Table(_) => self.required.execute_read = true,
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<()> {
        self.required.execute_read = true;
        if select.into.is_some() {
            self.required.schema_mutation = true;
            self.required.execute_write = true;
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        if self.restrict_functions && matches!(expr, Expr::Function(_)) {
            // 无法在本地确认存储函数是否改变数据库状态。
            self.required.execute_write = true;
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
        if self.restrict_functions
            && matches!(
                factor,
                TableFactor::Table { args: Some(_), .. }
                    | TableFactor::TableFunction { .. }
                    | TableFactor::Function { .. }
            )
        {
            self.required.execute_write = true;
        }
        ControlFlow::Continue(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SshTarget<'a> {
    pub server_id: i64,
    pub host: &'a str,
    pub port: u16,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResourceRoute<'a> {
    LocalFile,
    Direct { host: &'a str, port: u16 },
    SshTunnel(SshTarget<'a>),
    RemoteCli(SshTarget<'a>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    DriverDefault,
    Disabled,
    Required { verify: bool },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TlsOptions {
    enabled: Option<bool>,
    verify: Option<bool>,
}

pub struct ResourceParams<'a> {
    pub route: ResourceRoute<'a>,
    pub tls: TlsMode,
    pub namespace: &'a str,
}

impl<'a> ResourceParams<'a> {
    pub fn from_connection(connection: &'a DatabaseConnection) -> Result<Self, AppError> {
        let adapter = ResourceAdapter::for_connection(connection)?;
        Self::from_adapter(connection, &adapter)
    }

    pub(super) fn from_adapter(
        connection: &'a DatabaseConnection,
        adapter: &ResourceAdapter,
    ) -> Result<Self, AppError> {
        let namespace = connection.namespace.trim();
        let namespace = if namespace.is_empty() {
            connection.database_name.trim()
        } else {
            namespace
        };
        let route = resolve_route(connection, adapter, namespace)?;
        let tls = resolve_tls(&connection.tls_config, adapter)?;
        if adapter.driver == "mysql-native"
            && matches!(route, ResourceRoute::SshTunnel(_))
            && tls == (TlsMode::Required { verify: true })
        {
            // mysql 驱动使用 TCP 地址校验证书名，隧道的地址是本机回环地址。
            return Err(unsupported(
                "MySQL/MariaDB 驱动暂无法在 SSH 隧道下验证数据库主机名",
            ));
        }
        Ok(Self {
            route,
            tls,
            namespace,
        })
    }
}

fn resolve_route<'a>(
    connection: &'a DatabaseConnection,
    adapter: &ResourceAdapter,
    namespace: &str,
) -> Result<ResourceRoute<'a>, AppError> {
    if connection.name.trim().is_empty() {
        return Err(invalid("连接名称不能为空"));
    }
    let host = connection.host.trim();
    if adapter.driver == "sqlite-native" {
        if host.is_empty() || host.contains('\0') {
            return Err(invalid("SQLite 数据库文件路径无效"));
        }
        if connection.server_id != 0 || connection.port != 0 || connection.ssh_tunnel {
            return Err(invalid(
                "SQLite 仅支持本机数据库文件，不能填写端口或启用 SSH 隧道",
            ));
        }
        return Ok(ResourceRoute::LocalFile);
    }
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if host.is_empty()
        || (host.parse::<IpAddr>().is_err()
            && !host
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_')))
    {
        return Err(invalid("数据库主机地址无效，请填写主机名或 IP 地址"));
    }
    let port = u16::try_from(connection.port)
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| invalid("数据库端口必须在 1-65535 之间"))?;
    if namespace.chars().any(char::is_control) || connection.username.chars().any(char::is_control)
    {
        return Err(invalid("数据库命名空间或用户名包含控制字符"));
    }
    if adapter.driver == "oracle-native" && namespace.is_empty() {
        return Err(invalid("Oracle 服务名不能为空"));
    }
    if adapter.driver == "redis-cli" && connection.db_index < 0 {
        return Err(invalid("Redis 数据库编号不能为负数"));
    }
    if adapter.mode == ConnectionMode::RemoteCli || connection.ssh_tunnel {
        if connection.server_id <= 0 {
            return Err(invalid("请选择用于 SSH 访问的服务器"));
        }
        let target = SshTarget {
            server_id: connection.server_id,
            host,
            port,
        };
        if adapter.mode == ConnectionMode::RemoteCli {
            // 旧页面也会保存隧道开关。CLI 始终在所选服务器上执行，目标地址相对于该服务器。
            return Ok(ResourceRoute::RemoteCli(target));
        }
        return Ok(ResourceRoute::SshTunnel(target));
    }
    if connection.server_id < 0 {
        return Err(invalid("服务器 ID 无效"));
    }
    Ok(ResourceRoute::Direct { host, port })
}

pub(super) const CONSUL_TLS: &str = r#"{"enabled":true,"verify":true}"#;

fn validate_consul(connection: &DatabaseConnection) -> Result<(), AppError> {
    if connection.ssh_tunnel
        || connection.server_id != 0
        || !connection.username.is_empty()
        || !connection.namespace.is_empty()
        || !connection.database_name.is_empty()
        || connection.db_index != 0
        || !connection.prod_databases.is_empty()
        || !connection.prod_db_list.is_empty()
        || connection.name.len() > 255
        || connection.name.chars().any(char::is_control)
        || connection.host.len() > 253
        || connection.ai_tier.len() > 32
        || connection.ai_tier.chars().any(char::is_control)
    {
        return Err(invalid("Consul 仅支持直连 HTTPS 和已保存的凭据引用"));
    }
    Ok(())
}

fn resolve_tls(value: &str, adapter: &ResourceAdapter) -> Result<TlsMode, AppError> {
    if adapter.driver == "consul-http" {
        if value.len() > 256 || !value.trim_start().starts_with('{') {
            return Err(invalid("Consul 需要启用 HTTPS 并验证证书"));
        }
        return match serde_json::from_str::<TlsOptions>(value) {
            Ok(TlsOptions { enabled: Some(true), verify: Some(true) }) =>
                Ok(TlsMode::Required { verify: true }),
            _ => Err(invalid("Consul 需要启用 HTTPS 并验证证书")),
        };
    }
    if value.trim().is_empty() {
        return Ok(TlsMode::DriverDefault);
    }
    let options: TlsOptions = serde_json::from_str(value)
        .map_err(|_| invalid("TLS 配置无效，请检查 enabled 和 verify 字段"))?;
    match (options.enabled, options.verify) {
        (None, None) => Ok(TlsMode::DriverDefault),
        (None, Some(_)) | (Some(false), Some(false)) => Err(invalid("请先启用 TLS 再配置证书验证")),
        (Some(enabled), verify) => {
            if adapter.driver == "sqlite-native" && !enabled {
                return Ok(TlsMode::Disabled);
            }
            if !matches!(
                adapter.driver,
                "mysql-native"
                    | "sqlserver-native"
                    | "search-http"
                    | "minio-s3"
                    | "mqtt-v5-observation"
            ) {
                return Err(unsupported("当前数据库驱动尚不支持自定义 TLS 配置"));
            }
            Ok(if enabled {
                TlsMode::Required {
                    verify: verify.unwrap_or(true),
                }
            } else {
                TlsMode::Disabled
            })
        }
    }
}

fn invalid(message: &str) -> AppError {
    AppError::ResourceInvalidConfig(message.into())
}

fn unsupported(message: &str) -> AppError {
    AppError::ResourceUnsupported(message.into())
}
