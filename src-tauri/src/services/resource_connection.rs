use std::net::IpAddr;
use std::ops::ControlFlow;

use serde::Deserialize;
use sqlparser::ast::{Expr, Query, SetExpr, Statement, TableFactor, Visit, Visitor};
use sqlparser::dialect::{
    ClickHouseDialect, Dialect, GenericDialect, MsSqlDialect, MySqlDialect, PostgreSqlDialect,
    SQLiteDialect,
};
use sqlparser::parser::Parser;

use crate::error::AppError;
use crate::models::{ConnectionMode, DatabaseConnection, ResourceCapabilities, ResourceCategory};

pub(super) fn normalize_engine(engine: &str) -> String {
    let engine = engine.trim().to_ascii_lowercase();
    match engine.as_str() {
        "postgres" => "postgresql".into(),
        "microsoft sql server" | "mssql" | "sql_server" | "sql-server" => "sqlserver".into(),
        "mongo" => "mongodb".into(),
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
            "mongodb" => "mongosh",
            "clickhouse" => "clickhouse-client",
            "sqlite" => "sqlite-native",
            "mysql" | "mariadb" => "mysql-native",
            "oracle" => "oracle-native",
            "sqlserver" => "sqlserver-native",
            _ => return Err(unsupported("当前数据库引擎尚未接入")),
        };
        let mut capabilities = ResourceCapabilities::for_engine(&engine);
        // 现有 mongosh 服务在指定库内列集合，尚无跨库枚举接口。
        if engine == "mongodb" {
            capabilities.list_namespaces = false;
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
    let registered = ResourceAdapter::for_connection(connection)?.capabilities;
    let saved = &connection.capabilities;
    Ok(ResourceCapabilities {
        test_connection: registered.test_connection && saved.test_connection,
        list_namespaces: registered.list_namespaces && saved.list_namespaces,
        list_objects: registered.list_objects && saved.list_objects,
        inspect_object: registered.inspect_object && saved.inspect_object,
        execute_read: registered.execute_read && saved.execute_read,
        execute_write: registered.execute_write && saved.execute_write,
        export: registered.export && saved.export,
        schema_mutation: registered.schema_mutation && saved.schema_mutation,
    })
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

pub(super) fn is_read_only_sql(engine: &str, sql: &str, restrict_functions: bool) -> bool {
    // MySQL 可执行注释与 psql 元命令不属于可验证的只读 SQL。
    if sql.contains("/*!") || sql.contains("/*M!") || sql.contains("/*m!") || sql.contains('\\') {
        return false;
    }
    let dialect: &dyn Dialect = match normalize_engine(engine).as_str() {
        "mysql" | "mariadb" => &MySqlDialect {},
        "postgresql" => &PostgreSqlDialect {},
        "sqlite" => &SQLiteDialect {},
        "sqlserver" => &MsSqlDialect {},
        "clickhouse" => &ClickHouseDialect {},
        _ => &GenericDialect {},
    };
    // 未识别的语法按写入处理，避免方言扩展或组合语句绕过能力门禁。
    let Ok(statements) = Parser::parse_sql(dialect, sql) else {
        return false;
    };
    !statements.is_empty()
        && statements
            .visit(&mut ReadOnlySql { restrict_functions })
            .is_continue()
}

struct ReadOnlySql {
    restrict_functions: bool,
}

impl Visitor for ReadOnlySql {
    type Break = ();

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        match statement {
            Statement::Query(_)
            | Statement::Explain { analyze: false, .. }
            | Statement::ExplainTable { .. }
            | Statement::ShowColumns { .. }
            | Statement::ShowCreate { .. }
            | Statement::ShowDatabases { .. }
            | Statement::ShowSchemas { .. }
            | Statement::ShowTables { .. }
            | Statement::ShowVariable { .. }
            | Statement::ShowVariables { .. }
            | Statement::ShowViews { .. } => ControlFlow::Continue(()),
            _ => ControlFlow::Break(()),
        }
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if query.locks.is_empty()
            && query.pipe_operators.is_empty()
            && query.settings.is_none()
            && read_only_body(&query.body)
        {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        if self.restrict_functions && matches!(expr, Expr::Function(_)) {
            // 无法在本地确认存储函数是否改变数据库状态。
            return ControlFlow::Break(());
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
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }
}

fn read_only_body(body: &SetExpr) -> bool {
    match body {
        SetExpr::Select(select) => select.into.is_none(),
        SetExpr::SetOperation { left, right, .. } => read_only_body(left) && read_only_body(right),
        SetExpr::Query(_) | SetExpr::Values(_) | SetExpr::Table(_) => true,
        _ => false,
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
        let namespace = connection.namespace.trim();
        let namespace = if namespace.is_empty() {
            connection.database_name.trim()
        } else {
            namespace
        };
        let route = resolve_route(connection, &adapter, namespace)?;
        let tls = resolve_tls(&connection.tls_config, &adapter)?;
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

fn resolve_tls(value: &str, adapter: &ResourceAdapter) -> Result<TlsMode, AppError> {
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
            if !matches!(adapter.driver, "mysql-native" | "sqlserver-native") {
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
