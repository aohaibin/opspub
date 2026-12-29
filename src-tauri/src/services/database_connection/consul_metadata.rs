//! 默认关闭的 Consul 只读候选。生产调用只能从已保存连接读取凭据和目标。
#![allow(dead_code)]

use std::{collections::BTreeMap, fmt, sync::Arc, time::Duration};

use reqwest::{header, Client, StatusCode, Url};
use serde::{
    de::{value::MapAccessDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use tokio::time::Instant;

use crate::{
    database::Database,
    error::{AppError, RemoteDatabaseFailure},
    models::{ConnectionMode, DatabaseConnection, ResourceCategory},
    services::resource_connection::{normalize_engine, require_capability},
};

const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_ITEMS: usize = 500;
const MAX_TAGS: usize = 32;
const MAX_TEXT_BYTES: usize = 255;
const MAX_TOKEN_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConsulResource {
    Health,
    Services,
}

impl ConsulResource {
    fn path(self) -> &'static str {
        match self {
            Self::Health => "/v1/health/state/any",
            Self::Services => "/v1/catalog/services",
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ConsulService {
    name: String,
    tags: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) enum ConsulResponse {
    Health {
        passing: usize,
        warning: usize,
        critical: usize,
    },
    Services(Vec<ConsulService>),
}

fn invalid() -> AppError {
    AppError::ResourceInvalidConfig("Consul 连接或请求参数无效".into())
}

fn response_error() -> AppError {
    AppError::ResourceUnsupported("Consul 响应格式无效或超过读取上限".into())
}

fn transport_error() -> AppError {
    AppError::ResourceUnsupported("Consul HTTPS 请求失败".into())
}

fn auth_error() -> AppError {
    AppError::ResourceAuthRequired("Consul 凭据缺失、无效或未获只读授权".into())
}

fn timeout_error() -> AppError {
    RemoteDatabaseFailure::Timeout.into()
}

fn http_error(error: reqwest::Error) -> AppError {
    // 原始错误可能含 URL、响应或底层库文本，禁止向调用方传播。
    if error.is_timeout() {
        timeout_error()
    } else {
        transport_error()
    }
}

fn request_url(
    connection: &DatabaseConnection,
    resource: ConsulResource,
    timeout_ms: u64,
) -> Result<Url, AppError> {
    if connection.id <= 0
        || normalize_engine(&connection.engine) != "consul"
        || connection.category != ResourceCategory::KeyValue
        || connection.connection_mode != ConnectionMode::Native
        || connection.ssh_tunnel
        || !matches!(
            connection.driver.as_str(),
            "" | "unavailable" | "consul-http"
        )
        || !connection.username.is_empty()
        || !connection.namespace.is_empty()
        || !connection.database_name.is_empty()
        || connection.tls_config.len() > 256
        || !(1..=65535).contains(&connection.port)
        || !(100..=30_000).contains(&timeout_ms)
    {
        return Err(invalid());
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TlsOptions {
        enabled: bool,
        verify: bool,
    }
    let JsonObject(tls): JsonObject<TlsOptions> =
        serde_json::from_str(&connection.tls_config).map_err(|_| invalid())?;
    if !tls.enabled || !tls.verify {
        return Err(invalid());
    }
    let host = &connection.host;
    if host.is_empty()
        || host.len() > 253
        || host.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || host.contains(['/', '\\', '@', '?', '#', '%'])
    {
        return Err(invalid());
    }
    let authority = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let mut url = Url::parse(&format!("https://{authority}/")).map_err(|_| invalid())?;
    if url.host_str().is_none()
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    url.set_port(Some(connection.port as u16))
        .map_err(|_| invalid())?;
    url.set_path(resource.path());
    let allowed = match resource {
        ConsulResource::Health => connection.capabilities.test_connection,
        ConsulResource::Services => connection.capabilities.list_objects,
    };
    require_capability(allowed, "Consul 只读元数据")?;
    Ok(url)
}

fn same_identity(expected: &DatabaseConnection, saved: &DatabaseConnection) -> bool {
    expected.id == saved.id
        && expected.server_id == saved.server_id
        && expected.engine == saved.engine
        && expected.category == saved.category
        && expected.connection_mode == saved.connection_mode
        && expected.host == saved.host
        && expected.port == saved.port
        && expected.username == saved.username
        && expected.database_name == saved.database_name
        && expected.namespace == saved.namespace
        && expected.ssh_tunnel == saved.ssh_tunnel
        && expected.driver == saved.driver
        && expected.tls_config == saved.tls_config
        && expected.credentials_ref == saved.credentials_ref
        && expected.capabilities == saved.capabilities
        && expected.updated_at == saved.updated_at
}

fn prepare(
    expected: &DatabaseConnection,
    saved: &DatabaseConnection,
    resource: ConsulResource,
    timeout_ms: u64,
    read_token: impl FnOnce() -> Result<Option<super::DatabasePassword>, AppError>,
) -> Result<(Url, header::HeaderValue, super::DatabasePassword), AppError> {
    if !same_identity(expected, saved) {
        return Err(invalid());
    }
    let url = request_url(saved, resource, timeout_ms)?;
    let token = read_token()
        .map_err(|_| auth_error())?
        .ok_or_else(auth_error)?;
    if token.is_empty()
        || token.len() > MAX_TOKEN_BYTES
        || !token.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(auth_error());
    }
    let mut header = header::HeaderValue::from_str(&token).map_err(|_| auth_error())?;
    header.set_sensitive(true);
    Ok((url, header, token))
}

pub(super) async fn query_saved(
    db: Arc<Database>,
    expected: &DatabaseConnection,
    resource: ConsulResource,
    timeout_ms: u64,
) -> Result<ConsulResponse, AppError> {
    // 参数检查先于工作队列和凭据读取，异步截止时间包含锁等待与系统凭据调用。
    request_url(expected, resource, timeout_ms)?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let expected = expected.clone();
    let preparation = tokio::task::spawn_blocking(move || {
        // 与既有连接写入共用锁，读取同一快照的配置和凭据，防止轮换时串用目标。
        let _write = super::DATABASE_CONNECTION_WRITES
            .lock()
            .map_err(|_| invalid())?;
        if Instant::now() >= deadline {
            return Err(timeout_error());
        }
        let saved = super::lookup_connection(&db, expected.id).map_err(|_| invalid())?;
        if Instant::now() >= deadline {
            return Err(timeout_error());
        }
        prepare(&expected, &saved, resource, timeout_ms, || {
            super::DatabaseCredentialRef::from_connection(&saved)?.read()
        })
    });
    // 系统凭据后端无法取消，超时后的后台任务只完成读取，不发起网络请求。
    let (url, header, token) = tokio::time::timeout_at(deadline, preparation)
        .await
        .map_err(|_| timeout_error())?
        .map_err(|_| transport_error())??;
    let budget = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(timeout_error)?;
    query(url, header, &token, resource, budget).await
}

fn client(budget: Duration) -> Result<Client, AppError> {
    super::ensure_rustls_provider();
    let builder = Client::builder();
    // 仅测试二进制信任回环夹具 CA。生产构建保持原来的证书校验和根证书集。
    #[cfg(all(test, feature = "consul-product"))]
    let builder = builder.add_root_certificate(
        reqwest::Certificate::from_der(include_bytes!("consul_fixture/cert.der"))
            .map_err(|_| transport_error())?,
    );
    builder
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .timeout(budget)
        .connect_timeout(budget.min(Duration::from_secs(5)))
        .build()
        .map_err(|_| transport_error())
}

async fn query(
    url: Url,
    token_header: header::HeaderValue,
    token: &str,
    resource: ConsulResource,
    budget: Duration,
) -> Result<ConsulResponse, AppError> {
    tokio::time::timeout(budget, async {
        let start = Instant::now();
        let bytes = get_bytes(&client(budget)?, url, token_header).await?;
        let result = project(&bytes, resource, token)?;
        // JSON 解析为同步工作，解析后再次检查 deadline，拒绝超时成功结果。
        if start.elapsed() >= budget {
            return Err(timeout_error());
        }
        Ok(result)
    })
    .await
    .map_err(|_| timeout_error())?
}

async fn get_bytes(
    client: &Client,
    url: Url,
    token: header::HeaderValue,
) -> Result<Vec<u8>, AppError> {
    // URL 只能由固定枚举生成。令牌仅在敏感请求头内发送。
    let mut response = client
        .get(url)
        .header("X-Consul-Token", token)
        .header(header::ACCEPT, "application/json")
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(http_error)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(auth_error()),
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => return Err(timeout_error()),
        _ => return Err(transport_error()),
    }
    // ACL 过滤会产生不完整目录，拒绝把部分结果当成完整快照。
    if response
        .headers()
        .get_all("X-Consul-Results-Filtered-By-ACLs")
        .iter()
        .any(|value| value.as_bytes() != b"false")
        || response
            .headers()
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|value| value.as_bytes() != b"identity")
        || response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(response_error());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(bytes.len()) {
            return Err(response_error());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn text(value: String, token: &str) -> Result<String, AppError> {
    // 拒绝整份响应，避免替换标记重现令牌或扩大文本。
    if value.contains(token) {
        return Err(AppError::ResourceUnsupported("服务目录含敏感字段".into()));
    }
    if value.is_empty() || value.len() > MAX_TEXT_BYTES || value.chars().any(char::is_control) {
        return Err(response_error());
    }
    Ok(value)
}

struct JsonObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = JsonObject<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(JsonObject)
            }
        }

        // 派生的结构体也可接受位置数组，先约束对象形状并直接读取字段。
        deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
    }
}

struct Directory(BTreeMap<String, Vec<String>>);

impl<'de> Deserialize<'de> for Directory {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DirectoryVisitor;
        impl<'de> serde::de::Visitor<'de> for DirectoryVisitor {
            type Value = Directory;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a bounded Consul service directory")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Directory, M::Error> {
                let mut services = BTreeMap::new();
                while let Some((name, tags)) = map.next_entry::<String, Vec<String>>()? {
                    // 重复键不能被 BTreeMap 的覆盖语义隐藏，超量目录拒绝部分返回。
                    if services.len() >= MAX_ITEMS || services.insert(name, tags).is_some() {
                        return Err(serde::de::Error::custom("invalid service directory"));
                    }
                }
                Ok(Directory(services))
            }
        }
        deserializer.deserialize_map(DirectoryVisitor)
    }
}

fn project(
    bytes: &[u8],
    resource: ConsulResource,
    token: &str,
) -> Result<ConsulResponse, AppError> {
    if bytes.len() > MAX_RESPONSE_BYTES || token.is_empty() {
        return Err(response_error());
    }
    match resource {
        ConsulResource::Health => {
            #[derive(Deserialize)]
            struct Check {
                #[serde(rename = "Status")]
                status: String,
            }
            let checks: Vec<JsonObject<Check>> =
                serde_json::from_slice(bytes).map_err(|_| response_error())?;
            if checks.len() > MAX_ITEMS {
                return Err(response_error());
            }
            let (mut passing, mut warning, mut critical) = (0, 0, 0);
            for JsonObject(check) in checks {
                match check.status.as_str() {
                    "passing" => passing += 1,
                    "warning" => warning += 1,
                    "critical" => critical += 1,
                    _ => return Err(response_error()),
                }
            }
            Ok(ConsulResponse::Health {
                passing,
                warning,
                critical,
            })
        }
        ConsulResource::Services => {
            let Directory(services) =
                serde_json::from_slice(bytes).map_err(|_| response_error())?;
            let mut items = Vec::with_capacity(services.len());
            for (name, tags) in services {
                if tags.len() > MAX_TAGS {
                    return Err(response_error());
                }
                items.push(ConsulService {
                    name: text(name, token)?,
                    tags: tags
                        .into_iter()
                        .map(|tag| text(tag, token))
                        .collect::<Result<_, _>>()?,
                });
            }
            Ok(ConsulResponse::Services(items))
        }
    }
}

#[cfg(test)]
#[path = "consul_metadata_tests.rs"]
mod tests;
