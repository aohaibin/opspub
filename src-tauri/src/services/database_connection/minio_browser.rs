use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use quick_xml::events::Event;
use quick_xml::Reader as XmlReader;
use reqwest::blocking::{Client, Response};
use reqwest::{header, Method, StatusCode, Url};
use serde::{Deserialize, Serialize};

use crate::database::Database;
use crate::error::AppError;
use crate::models::DatabaseConnection;
use crate::services::audit::AuditService;
use crate::services::resource_connection::{ResourceParams, ResourceRoute, TlsMode};

mod download;
mod pagination;
pub use download::MinioDownloadTarget;
pub use pagination::MinioBrowses;

const MAX_BUCKETS: usize = 500;
const MAX_OBJECTS_PER_PAGE: u16 = 100;
const MAX_LIST_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 128 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const REDACTED_RESPONSE_ERROR: &str = "MinIO 返回内容格式无效或包含凭据信息";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MinioBucket {
    pub name: String,
    pub creation_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MinioObject {
    pub key: String,
    pub last_modified: Option<String>,
    pub etag: Option<String>,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MinioObjectPage {
    pub bucket: String,
    pub items: Vec<MinioObject>,
    pub next_cursor: Option<uuid::Uuid>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MinioObjectMetadata {
    pub bucket: String,
    pub key: String,
    pub content_length: u64,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MinioDownloadResult {
    pub bytes_written: u64,
}

fn invalid(message: &str) -> AppError {
    AppError::ResourceInvalidConfig(message.into())
}

fn unavailable(message: &str) -> AppError {
    AppError::ResourceUnsupported(message.into())
}

fn safe_status_error(status: StatusCode) -> AppError {
    match status {
        StatusCode::UNAUTHORIZED => AppError::ResourceAuthRequired("MinIO 访问密钥验证失败".into()),
        StatusCode::FORBIDDEN => {
            AppError::ResourceAuthRequired("MinIO 拒绝当前只读访问权限".into())
        }
        StatusCode::NOT_FOUND => AppError::NotFound("MinIO Bucket 或对象不存在".into()),
        StatusCode::TOO_MANY_REQUESTS
        | StatusCode::REQUEST_TIMEOUT
        | StatusCode::GATEWAY_TIMEOUT => {
            AppError::RemoteDatabase(crate::error::RemoteDatabaseFailure::Timeout)
        }
        _ => AppError::ResourceUnsupported("MinIO 请求失败，请检查连接状态和只读权限".into()),
    }
}

fn validate_bucket(bucket: &str) -> Result<(), AppError> {
    let bytes = bucket.as_bytes();
    if !(3..=63).contains(&bytes.len())
        || !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit()
        || !bytes[bytes.len() - 1].is_ascii_lowercase() && !bytes[bytes.len() - 1].is_ascii_digit()
        || !bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
        || bucket.contains("..")
        || bucket.contains(".-")
        || bucket.contains("-.")
        || bucket.parse::<std::net::IpAddr>().is_ok()
    {
        return Err(invalid("Bucket 名称无效"));
    }
    Ok(())
}

fn validate_key(key: &str) -> Result<(), AppError> {
    if key.is_empty()
        || key.len() > 1024
        || key.chars().any(char::is_control)
        || key.split('/').any(|part| matches!(part, "." | ".."))
    {
        return Err(invalid(
            "对象键不能为空、超过 1024 字节或包含控制字符和点路径段",
        ));
    }
    Ok(())
}

pub(super) fn validate_object(bucket: &str, key: &str) -> Result<(), AppError> {
    validate_bucket(bucket)?;
    validate_key(key)
}

fn validate_region(region: &str) -> Result<&str, AppError> {
    let region = if region.trim().is_empty() {
        "us-east-1"
    } else {
        region.trim()
    };
    if region.len() > 64
        || !region
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || region.starts_with('-')
        || region.ends_with('-')
    {
        return Err(invalid("MinIO 区域必须是小写字母、数字和连字符"));
    }
    Ok(region)
}

fn credentials<'a>(
    connection: &'a DatabaseConnection,
    secret: Option<&'a str>,
) -> Result<(&'a str, &'a str), AppError> {
    let access_key = connection.username.trim();
    let secret_key = secret.filter(|value| !value.is_empty()).ok_or_else(|| {
        AppError::ResourceAuthRequired("MinIO 连接缺少系统凭据中的 Secret Key".into())
    })?;
    if access_key.is_empty()
        || access_key.len() > 128
        || !access_key.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'=' | b'.' | b'-')
        })
        || secret_key.len() > 1024
        || secret_key.chars().any(char::is_control)
    {
        return Err(invalid("MinIO Access Key 或 Secret Key 格式无效"));
    }
    Ok((access_key, secret_key))
}

struct RoutedResponse {
    response: Response,
    // SSH 转发通道必须活到响应体被完全读取。
    _tunnel: Option<super::MysqlTunnel>,
}

pub(super) fn accept_fixed_socks_request(stream: &mut TcpStream) -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "MinIO 本地隧道握手无效");
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut greeting = [0; 2];
    stream.read_exact(&mut greeting)?;
    if greeting[0] != 5 {
        return Err(invalid());
    }
    let mut methods = [0; 255];
    let methods = &mut methods[..usize::from(greeting[1])];
    stream.read_exact(methods)?;
    if !methods.contains(&0) {
        return Err(invalid());
    }
    stream.write_all(&[5, 0])?;
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    // SOCKS 只为 reqwest 保留 TLS 主机名。真正的目的地址由已保存的 SSH 路由决定。
    let length = match header {
        [5, 1, 0, 1] => 4,
        [5, 1, 0, 4] => 16,
        [5, 1, 0, 3] => {
            let mut size = [0];
            stream.read_exact(&mut size)?;
            usize::from(size[0])
        }
        _ => return Err(invalid()),
    };
    stream.read_exact(&mut [0; 257][..length + 2])
}

pub(super) fn acknowledge_socks_request(stream: &mut TcpStream) -> io::Result<()> {
    stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
}

fn request_url(
    connection: &DatabaseConnection,
    db: &Database,
    segments: &[&str],
    query: Option<&str>,
) -> Result<(Url, TlsMode, Option<super::MysqlTunnel>), AppError> {
    let params = ResourceParams::from_connection(connection)?;
    let (host, port, ssh) = match params.route {
        ResourceRoute::Direct { host, port } => (host, port, None),
        ResourceRoute::SshTunnel(target) => (target.host, target.port, Some(target)),
        _ => return Err(unavailable("MinIO 仅支持固定 HTTP(S) 端点或 SSH 隧道")),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let authority = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let scheme = match params.tls {
        TlsMode::Disabled => "http",
        TlsMode::DriverDefault | TlsMode::Required { .. } => "https",
    };
    let path = format!(
        "/{}",
        segments
            .iter()
            .flat_map(|part| part.split('/'))
            .map(percent_encode)
            .collect::<Vec<_>>()
            .join("/")
    );
    let mut url = Url::parse(&format!("{scheme}://{authority}:{port}{path}"))
        .map_err(|_| invalid("MinIO 服务地址无效"))?;
    if url.path() != path {
        return Err(invalid("MinIO 对象路径无法安全编码"));
    }
    url.set_query(query);
    let tunnel = ssh
        .map(|target| super::open_database_tunnel_with_protocol(db, target, true))
        .transpose()?;
    Ok((url, params.tls, tunnel))
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(b"0123456789ABCDEF"[(byte >> 4) as usize]));
            encoded.push(char::from(b"0123456789ABCDEF"[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

fn canonical_query(parameters: &[(&str, &str)]) -> String {
    let mut parameters = parameters
        .iter()
        .map(|(name, value)| (percent_encode(name), percent_encode(value)))
        .collect::<Vec<_>>();
    parameters.sort();
    parameters
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(b"0123456789abcdef"[(byte >> 4) as usize]));
        output.push(char::from(b"0123456789abcdef"[(byte & 0x0f) as usize]));
    }
    output
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    ring::hmac::sign(&key, message).as_ref().to_vec()
}

fn host_header(url: &Url) -> Result<String, AppError> {
    let host = url
        .host_str()
        .ok_or_else(|| invalid("MinIO 服务主机为空"))?;
    Ok(url
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")))
}

fn signing_key(secret_key: &str, date: &str, region: &str) -> Vec<u8> {
    let secret = format!("AWS4{secret_key}");
    let date_key = hmac_sha256(secret.as_bytes(), date.as_bytes());
    let region_key = hmac_sha256(&date_key, region.as_bytes());
    let service_key = hmac_sha256(&region_key, b"s3");
    hmac_sha256(&service_key, b"aws4_request")
}

fn signed_request(
    connection: &DatabaseConnection,
    secret: Option<&str>,
    db: &Database,
    method: Method,
    segments: &[&str],
    query_parameters: &[(&str, &str)],
    if_match: Option<&str>,
) -> Result<RoutedResponse, AppError> {
    let (access_key, secret_key) = credentials(connection, secret)?;
    for value in segments
        .iter()
        .copied()
        .chain(query_parameters.iter().map(|(_, value)| *value))
    {
        reject_credential_echo(value, access_key, secret_key)?;
    }
    let region = validate_region(&connection.namespace)?;
    let query = canonical_query(query_parameters);
    let query = (!query.is_empty()).then_some(query.as_str());
    let (url, tls, tunnel) = request_url(connection, db, segments, query)?;
    let host = host_header(&url)?;
    let payload_hash = sha256_hex(b"");
    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let short_date = now.format("%Y%m%d").to_string();
    let scope = format!("{short_date}/{region}/s3/aws4_request");
    let (conditional_header, signed_headers) = match if_match {
        Some(etag) => (
            format!("if-match:{etag}\n"),
            "host;if-match;x-amz-content-sha256;x-amz-date",
        ),
        None => (String::new(), "host;x-amz-content-sha256;x-amz-date"),
    };
    let canonical_headers = format!(
        "host:{host}\n{conditional_header}x-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
    );
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.as_str(),
        url.path(),
        url.query().unwrap_or(""),
        canonical_headers,
        signed_headers,
        payload_hash,
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signature = hex(&hmac_sha256(
        &signing_key(secret_key, &short_date, region),
        string_to_sign.as_bytes(),
    ));
    let mut authorization = reqwest::header::HeaderValue::try_from(format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    )).map_err(|_| invalid("MinIO Access Key 格式无效"))?;
    authorization.set_sensitive(true);

    super::ensure_rustls_provider();
    let verify_cert = !matches!(tls, TlsMode::Required { verify: false });
    let mut builder = Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .danger_accept_invalid_certs(!verify_cert)
        .danger_accept_invalid_hostnames(!verify_cert);
    if let Some(tunnel) = &tunnel {
        let proxy = reqwest::Proxy::all(format!("socks5h://127.0.0.1:{}", tunnel.port))
            .map_err(|_| unavailable("无法初始化 MinIO SSH 隧道客户端"))?;
        builder = builder.proxy(proxy);
    }
    let client = builder
        .build()
        .map_err(|_| unavailable("无法初始化 MinIO HTTP 客户端"))?;
    let mut request = client
        .request(method, url)
        .header(reqwest::header::HOST, &host)
        .header("x-amz-date", &amz_date)
        .header("x-amz-content-sha256", &payload_hash)
        .header(header::AUTHORIZATION, authorization);
    if let Some(etag) = if_match {
        request = request.header(header::IF_MATCH, etag);
    }
    let response = request.send().map_err(|error| {
        use crate::error::RemoteDatabaseFailure;
        AppError::RemoteDatabase(if error.is_timeout() {
            RemoteDatabaseFailure::Timeout
        } else {
            RemoteDatabaseFailure::UnknownTransport
        })
    })?;
    Ok(RoutedResponse {
        response,
        _tunnel: tunnel,
    })
}

fn read_limited(mut response: Response, limit: usize) -> Result<Vec<u8>, AppError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(unavailable("MinIO 列表响应超过单页字节上限"));
    }
    let capacity = response.content_length().unwrap_or(0).min(limit as u64) as usize;
    let mut bytes = Vec::with_capacity(capacity);
    response
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable("无法读取 MinIO 列表响应"))?;
    if bytes.len() > limit {
        return Err(unavailable("MinIO 列表响应超过单页字节上限"));
    }
    Ok(bytes)
}

fn reject_credential_echo(value: &str, access_key: &str, secret_key: &str) -> Result<(), AppError> {
    if value.contains(access_key) || value.contains(secret_key) {
        return Err(unavailable(REDACTED_RESPONSE_ERROR));
    }
    Ok(())
}

#[derive(Deserialize)]
struct BucketListing {
    #[serde(rename = "Buckets")]
    buckets: Buckets,
}

#[derive(Deserialize)]
struct Buckets {
    #[serde(rename = "Bucket", default)]
    items: Vec<BucketEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BucketEntry {
    name: String,
    creation_date: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ObjectListing {
    #[serde(rename = "Contents", default)]
    items: Vec<ObjectEntry>,
    is_truncated: bool,
    next_continuation_token: Option<String>,
    encoding_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ObjectEntry {
    key: String,
    last_modified: Option<String>,
    #[serde(rename = "ETag")]
    etag: Option<String>,
    size: u64,
}

fn parse_xml<'a, T: Deserialize<'a>>(bytes: &'a [u8], root: &[u8]) -> Result<T, AppError> {
    let bad_xml = || unavailable("MinIO 返回的列表 XML 格式无效");
    let text = std::str::from_utf8(bytes).map_err(|_| bad_xml())?;
    let mut reader = XmlReader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut depth = 0;
    let mut found = false;
    loop {
        let event = reader.read_event().map_err(|_| bad_xml())?;
        let is_start = matches!(event, Event::Start(_));
        match event {
            Event::Start(event) | Event::Empty(event) if depth == 0 => {
                if found || event.local_name().as_ref() != root {
                    return Err(bad_xml());
                }
                found = true;
                depth = usize::from(is_start);
            }
            Event::Start(_) => {
                depth += 1;
                if depth > 16 {
                    return Err(bad_xml());
                }
            }
            Event::End(_) if depth > 0 => depth -= 1,
            Event::Decl(_) if !found => {}
            Event::Comment(_) => {}
            Event::Eof if found && depth == 0 => break,
            Event::DocType(_) | Event::Eof => return Err(bad_xml()),
            _ if depth == 0 => return Err(bad_xml()),
            _ => {}
        }
    }
    quick_xml::de::from_str(text).map_err(|_| bad_xml())
}

fn decode_key(value: &str) -> Result<String, AppError> {
    let invalid_key = || unavailable("MinIO 返回的对象键编码无效");
    let mut input = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let high = input
                .next()
                .and_then(|byte| char::from(byte).to_digit(16))
                .ok_or_else(invalid_key)?;
            let low = input
                .next()
                .and_then(|byte| char::from(byte).to_digit(16))
                .ok_or_else(invalid_key)?;
            decoded.push(((high << 4) + low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).map_err(|_| invalid_key())
}

fn validate_cursor(cursor: &str) -> Result<(), AppError> {
    if cursor.is_empty() || cursor.len() > 4096 || cursor.chars().any(char::is_control) {
        return Err(invalid("MinIO 分页游标无效"));
    }
    Ok(())
}

fn validate_response_fields<'a>(
    connection: &DatabaseConnection,
    secret: &str,
    fields: impl IntoIterator<Item = &'a str>,
) -> Result<(), AppError> {
    for value in fields {
        reject_credential_echo(value, connection.username.trim(), secret)?;
    }
    Ok(())
}

fn success_response(response: &Response) -> Result<(), AppError> {
    if response.status() == StatusCode::OK {
        Ok(())
    } else {
        Err(safe_status_error(response.status()))
    }
}

fn audit<T>(
    db: &Database,
    connection: &DatabaseConnection,
    action: &str,
    run: impl FnOnce() -> Result<T, AppError>,
) -> Result<T, AppError> {
    let alias = if connection.server_id > 0 {
        db.get_server_by_id(connection.server_id)?
            .map(|server| server.alias)
            .unwrap_or_else(|| "数据库连接".into())
    } else {
        "本机".into()
    };
    let command = format!("minio-read/{action}");
    AuditService::add_log(db, &alias, &command, "database-workbench", "started")?;
    let result = run();
    let status = if result.is_ok() { "success" } else { "failure" };
    if AuditService::add_log(db, &alias, &command, "database-workbench", status).is_err() {
        log::warn!("MinIO 操作结果审计写入失败");
    }
    result
}

fn list_buckets_inner(
    connection: &DatabaseConnection,
    secret: &str,
    db: &Database,
) -> Result<Vec<MinioBucket>, AppError> {
    let RoutedResponse { response, _tunnel } =
        signed_request(connection, Some(secret), db, Method::GET, &[], &[], None)?;
    success_response(&response)?;
    let bytes = read_limited(response, MAX_LIST_RESPONSE_BYTES)?;
    let parsed: BucketListing = parse_xml(&bytes, b"ListAllMyBucketsResult")?;
    if parsed.buckets.items.len() > MAX_BUCKETS {
        return Err(unavailable("MinIO Bucket 数量超过上限"));
    }
    parsed
        .buckets
        .items
        .into_iter()
        .map(|bucket| {
            validate_bucket(&bucket.name)
                .map_err(|_| unavailable("MinIO 返回了无效 Bucket 名称"))?;
            validate_response_fields(
                connection,
                secret,
                std::iter::once(bucket.name.as_str()).chain(bucket.creation_date.as_deref()),
            )?;
            Ok(MinioBucket {
                name: bucket.name,
                creation_date: bucket.creation_date,
            })
        })
        .collect()
}

pub fn list_buckets(
    connection: &DatabaseConnection,
    secret: Option<&str>,
    db: &Database,
) -> Result<Vec<MinioBucket>, AppError> {
    audit(db, connection, "list-buckets", || {
        let (_, secret) = credentials(connection, secret)?;
        list_buckets_inner(connection, secret, db)
    })
}

pub fn list_objects(
    connection: &DatabaseConnection,
    secret: Option<&str>,
    db: &Database,
    browses: &MinioBrowses,
    owner: &str,
    bucket: &str,
    prefix: &str,
    cursor: Option<uuid::Uuid>,
    limit: u16,
) -> Result<MinioObjectPage, AppError> {
    audit(db, connection, "list-objects", || {
        let (_, secret) = credentials(connection, secret)?;
        validate_bucket(bucket)?;
        if prefix.len() > 1024 || prefix.chars().any(char::is_control) {
            return Err(invalid("MinIO 对象前缀无效"));
        }
        if !(1..=MAX_OBJECTS_PER_PAGE).contains(&limit) {
            return Err(invalid("MinIO 每页对象数量必须在 1 到 100 之间"));
        }
        browses.page(
            owner,
            connection,
            bucket,
            prefix,
            limit,
            cursor,
            |upstream, max_keys| {
                let limit_text = max_keys.to_string();
                let mut query = vec![
                    ("encoding-type", "url"),
                    ("list-type", "2"),
                    ("max-keys", limit_text.as_str()),
                ];
                if !prefix.is_empty() {
                    query.push(("prefix", prefix));
                }
                if let Some(cursor) = upstream {
                    query.push(("continuation-token", cursor));
                }
                let RoutedResponse { response, _tunnel } = signed_request(
                    connection,
                    Some(secret),
                    db,
                    Method::GET,
                    &[bucket],
                    &query,
                    None,
                )?;
                success_response(&response)?;
                let bytes = read_limited(response, MAX_LIST_RESPONSE_BYTES)?;
                parse_objects(&bytes, connection, secret, max_keys)
            },
        )
    })
}

fn parse_objects(
    bytes: &[u8],
    connection: &DatabaseConnection,
    secret: &str,
    limit: u16,
) -> Result<(Vec<MinioObject>, Option<String>), AppError> {
    let parsed: ObjectListing = parse_xml(bytes, b"ListBucketResult")?;
    if parsed.items.len() > usize::from(limit) {
        return Err(unavailable("MinIO 对象列表超过单页条目上限"));
    }
    let next_cursor = if parsed.is_truncated {
        let token = parsed
            .next_continuation_token
            .ok_or_else(|| unavailable("MinIO 分页响应缺少游标"))?;
        validate_cursor(&token)?;
        validate_response_fields(connection, secret, [token.as_str()])?;
        Some(token)
    } else {
        None
    };
    let encoded = match parsed.encoding_type.as_deref() {
        Some("url") => true,
        None => false,
        Some(_) => return Err(unavailable("MinIO 返回了未知的对象键编码")),
    };
    let items = parsed
        .items
        .into_iter()
        .map(|object| {
            let key = if encoded {
                decode_key(&object.key)?
            } else {
                object.key
            };
            if key.is_empty() || key.len() > 1024 {
                return Err(unavailable("MinIO 返回的对象键无效"));
            }
            validate_response_fields(
                connection,
                secret,
                std::iter::once(key.as_str())
                    .chain(object.last_modified.as_deref())
                    .chain(object.etag.as_deref()),
            )?;
            Ok(MinioObject {
                key,
                last_modified: object.last_modified,
                etag: object.etag,
                size: object.size,
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    Ok((items, next_cursor))
}

pub fn object_metadata(
    connection: &DatabaseConnection,
    secret: Option<&str>,
    db: &Database,
    bucket: &str,
    key: &str,
) -> Result<MinioObjectMetadata, AppError> {
    audit(db, connection, "inspect-object-metadata", || {
        let (_, secret) = credentials(connection, secret)?;
        validate_object(bucket, key)?;
        let RoutedResponse { response, _tunnel } = signed_request(
            connection,
            Some(secret),
            db,
            Method::HEAD,
            &[bucket, key],
            &[],
            None,
        )?;
        success_response(&response)?;
        let headers = response.headers();
        let value = |name| headers.get(name).and_then(|value| value.to_str().ok());
        // HEAD 的 HTTP 响应体长度为零，对象长度以独立的 Content-Length 头为准。
        let content_length = value(reqwest::header::CONTENT_LENGTH)
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| unavailable("MinIO 未提供有效的对象大小"))?;
        let content_type = value(reqwest::header::CONTENT_TYPE);
        let etag = value(reqwest::header::ETAG);
        let last_modified = value(reqwest::header::LAST_MODIFIED);
        validate_response_fields(
            connection,
            secret,
            [content_type, etag, last_modified].into_iter().flatten(),
        )?;
        Ok(MinioObjectMetadata {
            bucket: bucket.into(),
            key: key.into(),
            content_length,
            content_type: content_type.map(str::to_owned),
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
        })
    })
}

pub fn download_object(
    connection: &DatabaseConnection,
    secret: Option<&str>,
    db: &Database,
    bucket: &str,
    key: &str,
    destination: &MinioDownloadTarget,
) -> Result<MinioDownloadResult, AppError> {
    audit(db, connection, "download-single-object", || {
        validate_object(bucket, key)?;
        let (_, secret) = credentials(connection, secret)?;
        let expected = {
            let RoutedResponse { response, _tunnel } = signed_request(
                connection,
                Some(secret),
                db,
                Method::HEAD,
                &[bucket, key],
                &[],
                None,
            )?;
            success_response(&response)?;
            let expected = download::DownloadExpectation::from_head(response.headers())?;
            validate_response_fields(connection, secret, expected.etag())?;
            expected
        };
        let RoutedResponse { response, _tunnel } = signed_request(
            connection,
            Some(secret),
            db,
            Method::GET,
            &[bucket, key],
            &[],
            expected.etag(),
        )?;
        if response.status() == StatusCode::PRECONDITION_FAILED {
            return Err(download::integrity_error());
        }
        success_response(&response)?;
        let expected = expected.check_get(response.headers())?;
        destination.write(response, expected)
    })
}

pub fn test_connection(
    connection: &DatabaseConnection,
    secret: Option<&str>,
    db: &Database,
) -> Result<(), AppError> {
    audit(db, connection, "test-connection", || {
        let (_, secret) = credentials(connection, secret)?;
        list_buckets_inner(connection, secret, db).map(|_| ())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    pub(super) fn connection(port: u16) -> DatabaseConnection {
        DatabaseConnection {
            id: 1,
            name: "synthetic minio".into(),
            server_id: 0,
            engine: "minio".into(),
            category: crate::models::ResourceCategory::ObjectStorage,
            connection_mode: crate::models::ConnectionMode::Native,
            capabilities: crate::models::ResourceCapabilities::for_engine("minio"),
            host: "127.0.0.1".into(),
            port: i32::from(port),
            username: "fixture-access".into(),
            database_name: String::new(),
            db_index: 0,
            is_prod_protect: false,
            prod_databases: String::new(),
            prod_db_list: String::new(),
            ssh_tunnel: false,
            ai_tier: "default".into(),
            created_at: String::new(),
            updated_at: String::new(),
            driver: "minio-s3".into(),
            namespace: String::new(),
            credentials_ref: "synthetic-reference".into(),
            tls_config: r#"{"enabled":false}"#.into(),
        }
    }

    fn fixture(reply: impl FnOnce(&mut TcpStream) + Send + 'static) -> (u16, JoinHandle<String>) {
        let (port, worker) = fixture_sequence(vec![reply]);
        (
            port,
            thread::spawn(move || worker.join().unwrap().remove(0)),
        )
    }

    fn fixture_sequence<F>(replies: Vec<F>) -> (u16, JoinHandle<Vec<String>>)
    where
        F: FnOnce(&mut TcpStream) + Send + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback bind");
        let port = listener.local_addr().expect("fixture address").port();
        let worker = thread::spawn(move || {
            replies
                .into_iter()
                .map(|reply| {
                    let (mut stream, _) = listener.accept().expect("accept fake request");
                    let request = read_request(&mut stream);
                    reply(&mut stream);
                    request
                })
                .collect()
        });
        (port, worker)
    }

    fn raw_sequence(replies: Vec<String>) -> (u16, JoinHandle<Vec<String>>) {
        fixture_sequence(
            replies
                .into_iter()
                .map(|reply| {
                    move |stream: &mut TcpStream| stream.write_all(reply.as_bytes()).unwrap()
                })
                .collect(),
        )
    }

    fn read_request(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("read timeout");
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).expect("read request header");
            request.push(byte[0]);
        }
        String::from_utf8(request).expect("fake request text")
    }

    fn respond(stream: &mut TcpStream, status: &str, body: &str) {
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .expect("write fake response");
    }

    #[test]
    fn bucket_and_object_validation_rejects_path_and_query_injection() {
        for value in [
            "",
            "ab",
            "../bucket",
            "bucket/name",
            "bucket?x=1",
            "a..b",
            "127.0.0.1",
        ] {
            assert!(validate_bucket(value).is_err());
        }
        for value in [
            "",
            "a\0b",
            "a\nb",
            "folder/../a",
            "folder/./a",
            &"a".repeat(1025),
        ] {
            assert!(validate_key(value).is_err());
        }
        assert!(validate_bucket("logs-2026.prod").is_ok());
        assert!(validate_key("folder/item ?#%/对象.json").is_ok());

        let db = Database::init(":memory:").expect("in-memory db");
        let mut record = connection(1234);
        for host in [
            "fixture.invalid/other",
            "x@fixture.invalid",
            "fixture.invalid?x=1",
        ] {
            record.host = host.into();
            assert!(request_url(&record, &db, &[], None).is_err());
        }
        record.host = "[::1]".into();
        let (url, _, _) =
            request_url(&record, &db, &["bucket", "/a%2f+雪/#?"], None).expect("encoded path");
        assert_eq!(host_header(&url).unwrap(), "[::1]:1234");
        assert_eq!(url.path(), "/bucket//a%252f%2B%E9%9B%AA/%23%3F");
    }

    #[test]
    fn signature_helpers_use_aws_percent_encoding_and_hmac_sha256() {
        assert_eq!(percent_encode("a b/对象"), "a%20b%2F%E5%AF%B9%E8%B1%A1");
        assert_eq!(
            canonical_query(&[("max-keys", "100"), ("continuation-token", "a/b +")]),
            "continuation-token=a%2Fb%20%2B&max-keys=100"
        );
        assert_eq!(
            hex(&hmac_sha256(
                b"key",
                b"The quick brown fox jumps over the lazy dog"
            )),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }

    #[test]
    fn listing_parser_preserves_keys_and_bounds_pagination() {
        let connection = connection(9000);
        let xml = br#"<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><EncodingType>url</EncodingType><Contents><Key>%20folder/a%26b%20</Key><LastModified>2026-12-05T00:00:00Z</LastModified><ETag>&quot;abc&quot;</ETag><Size>12</Size></Contents><IsTruncated>true</IsTruncated><NextContinuationToken>tok&amp;en+</NextContinuationToken></ListBucketResult>"#;
        let parse = |bytes, limit| parse_objects(bytes, &connection, "fixture-secret", limit);
        let (items, cursor) = parse(xml, 1).expect("parse fake listing");
        assert_eq!(items[0].key, " folder/a&b ");
        assert_eq!(items[0].etag.as_deref(), Some("\"abc\""));
        assert_eq!(cursor.as_deref(), Some("tok&en+"));
        assert!(parse(xml, 0).is_err());
        assert!(parse(b"<!DOCTYPE x><ListBucketResult/>", 1).is_err());
        assert!(parse(b"<Error/>", 1).is_err());
        assert!(parse(br#"<ListBucketResult><Contents><Key>fixture&#45;secret</Key><Size>12</Size></Contents><IsTruncated>false</IsTruncated></ListBucketResult>"#, 1).is_err());
        assert!(parse(br#"<ListBucketResult><Contents><Key>fixture%2Dsecret</Key><Size>12</Size></Contents><EncodingType>url</EncodingType><IsTruncated>false</IsTruncated></ListBucketResult>"#, 1).is_err());
    }

    #[test]
    fn local_fake_http_tests_connection_lists_buckets_and_pages_signed_requests() {
        let body = r#"<ListAllMyBucketsResult><Buckets><Bucket><Name>fixture-bucket</Name></Bucket></Buckets></ListAllMyBucketsResult>"#;
        let db = Database::init(":memory:").expect("in-memory db");
        let (port, worker) = fixture(move |stream| respond(stream, "200 OK", body));
        test_connection(&connection(port), Some("fixture-secret"), &db).expect("probe");
        assert!(worker.join().unwrap().starts_with("GET / HTTP/1.1"));
        let (port, worker) = fixture(move |stream| respond(stream, "200 OK", body));
        let buckets =
            list_buckets(&connection(port), Some("fixture-secret"), &db).expect("fake buckets");
        assert_eq!(buckets[0].name, "fixture-bucket");
        assert!(worker.join().unwrap().starts_with("GET / HTTP/1.1"));
        let replies = [
            "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>a/ +?</NextContinuationToken></ListBucketResult>",
            "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
        ];
        let (port, worker) = raw_sequence(
            replies
                .into_iter()
                .map(|body| {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                })
                .collect(),
        );
        let connection = connection(port);
        let browses = MinioBrowses::default();
        let list = |cursor, prefix| {
            list_objects(
                &connection,
                Some("fixture-secret"),
                &db,
                &browses,
                "fixture-window",
                "fixture-bucket",
                prefix,
                cursor,
                10,
            )
        };
        let cursor = list(None, "雪+").unwrap().next_cursor;
        assert!(cursor.is_some());
        assert!(list(cursor, "other-prefix").is_err());
        let page = list(cursor, "雪+").expect("fake last page");
        assert!(page.items.is_empty());
        assert!(page.next_cursor.is_none());
        assert!(!page.truncated);
        assert!(list(cursor, "雪+").is_err());
        let captured = worker.join().unwrap().remove(1);
        assert!(captured.starts_with("GET /fixture-bucket?continuation-token=a%2F%20%2B%3F&encoding-type=url&list-type=2&max-keys=10&prefix=%E9%9B%AA%2B HTTP/1.1"));
        assert!(captured.contains("authorization: AWS4-HMAC-SHA256 Credential=fixture-access/"));
        assert!(captured.contains("x-amz-content-sha256:"));
        assert!(!captured.contains("fixture-secret"));
        let logs = AuditService::get_logs(&db, 10).expect("audit log");
        assert!(logs
            .iter()
            .any(|log| log.command == "minio-read/list-objects" && log.result == "success"));
    }

    #[test]
    fn fake_http_metadata_preserves_object_length_and_filters_secrets() {
        let db = Database::init(":memory:").expect("in-memory db");
        let (port, worker) = fixture(|stream| {
            stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2147483648\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n"
        ).unwrap()
        });
        let metadata = object_metadata(
            &connection(port),
            Some("fixture-secret"),
            &db,
            "fixture-bucket",
            "folder/a+#.txt",
        )
        .expect("fake metadata");
        assert_eq!(metadata.content_length, 2_147_483_648);
        assert!(worker
            .join()
            .unwrap()
            .starts_with("HEAD /fixture-bucket/folder/a%2B%23.txt HTTP/1.1"));

        let (port, worker) = fixture(|stream| {
            stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nETag: fixture-secret\r\nConnection: close\r\n\r\n"
        ).unwrap()
        });
        let error = object_metadata(
            &connection(port),
            Some("fixture-secret"),
            &db,
            "fixture-bucket",
            "object",
        )
        .expect_err("redact echo");
        assert!(!error.to_string().contains("fixture-secret"));
        worker.join().unwrap();
    }

    #[test]
    fn fake_http_does_not_follow_redirects_or_echo_error_bodies() {
        let db = Database::init(":memory:").expect("in-memory db");
        for status in ["302 Found", "403 Forbidden"] {
            let (port, worker) = fixture(move |stream| {
                write!(stream, "HTTP/1.1 {status}\r\nLocation: /other\r\nContent-Length: 14\r\nConnection: close\r\n\r\nfixture-secret").unwrap();
            });
            let error = list_buckets(&connection(port), Some("fixture-secret"), &db)
                .expect_err("failed request");
            assert!(!error.to_string().contains("fixture-secret"));
            assert!(worker.join().unwrap().starts_with("GET / HTTP/1.1"));
        }
    }

    #[test]
    fn fake_download_is_bounded_and_never_replaces_files() {
        let directory = tempfile::tempdir().expect("temp directory");
        let parent = directory.path();
        let destination = parent.join("object.bin");
        let target = MinioDownloadTarget::bind(&destination).expect("pin selected directory");
        let db = Database::init(":memory:").expect("in-memory db");
        for (status, data, ok) in [
            ("200 OK", "object", true),
            ("200 OK", "replace", false),
            ("206 Partial Content", "part", false),
        ] {
            let (port, worker) = raw_sequence(vec![
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                ),
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                    data.len()
                ),
            ]);
            let result = download_object(
                &connection(port),
                Some("fixture-secret"),
                &db,
                "fixture-bucket",
                "object",
                &target,
            );
            assert_eq!(result.is_ok(), ok, "{status}: {result:?}");
            assert_eq!(std::fs::read(&destination).unwrap(), b"object");
            assert!(worker.join().unwrap()[1].starts_with("GET /fixture-bucket/object HTTP/1.1"));
        }
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
    }

    #[test]
    fn download_checks_independent_length_etag_and_checksum_before_publish() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("download.bin");
        let target = MinioDownloadTarget::bind(&path).unwrap();
        let db = Database::init(":memory:").unwrap();
        let md5 = "\"900150983cd24fb0d6963f7d28e17f72\"";
        let multipart = "\"f500ff0123456789f500ff0123456789-2\"";
        let weak = "W/\"f500ff0123456789f500ff0123456789\"";
        let sha256 = "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
        for (head_tag, get_tag, get_headers, body, ok) in [
            (md5, md5, "Content-Length: 3\r\n".into(), "abc", true),
            (md5, md5, "Content-Length: 3\r\n".into(), "xyz", false),
            (md5, multipart, "Content-Length: 3\r\n".into(), "abc", false),
            (md5, md5, "Content-Length: 2\r\n".into(), "ab", false),
            (md5, md5, "Content-Length: 3\r\n".into(), "ab", false),
            (md5, md5, "".into(), "abc", true),
            (md5, md5, "".into(), "abcd", false),
            (multipart, multipart, "".into(), "abc", true),
            (weak, weak, "".into(), "abc", true),
            (
                weak,
                weak,
                format!("x-amz-checksum-sha256: {sha256}\r\n"),
                "xyz",
                false,
            ),
            (
                weak,
                weak,
                format!("x-amz-checksum-sha256: {sha256}\r\n"),
                "abc",
                true,
            ),
        ] {
            let (port, worker) = raw_sequence(vec![
                format!("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: {head_tag}\r\nConnection: close\r\n\r\n"),
                format!("HTTP/1.1 200 OK\r\n{get_headers}ETag: {get_tag}\r\nConnection: close\r\n\r\n{body}"),
            ]);
            let result = download_object(
                &connection(port),
                Some("fixture-secret"),
                &db,
                "fixture-bucket",
                "a/雪+%? #.bin",
                &target,
            );
            assert_eq!(
                result.is_ok(),
                ok,
                "{head_tag}, {get_headers}, {body}: {result:?}"
            );
            let requests = worker.join().unwrap();
            assert!(requests[0]
                .starts_with("HEAD /fixture-bucket/a/%E9%9B%AA%2B%25%3F%20%23.bin HTTP/1.1"));
            assert!(requests[1]
                .starts_with("GET /fixture-bucket/a/%E9%9B%AA%2B%25%3F%20%23.bin HTTP/1.1"));
            if !head_tag.starts_with("W/") {
                assert!(requests[1].contains(&format!("if-match: {head_tag}\r\n")));
                assert!(requests[1]
                    .contains("SignedHeaders=host;if-match;x-amz-content-sha256;x-amz-date"));
            } else {
                assert!(!requests[1].contains("if-match:"));
            }
            assert!(requests
                .iter()
                .all(|request| !request.contains("fixture-secret")));
            if ok {
                assert_eq!(std::fs::read(&path).unwrap(), b"abc");
                std::fs::remove_file(&path).unwrap();
            }
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn unknown_get_length_stops_at_one_byte_over_download_limit() {
        let mut headers = header::HeaderMap::new();
        headers.insert(header::CONTENT_LENGTH, MAX_DOWNLOAD_BYTES.into());
        let expected = download::DownloadExpectation::from_head(&headers)
            .unwrap()
            .check_get(&header::HeaderMap::new())
            .unwrap();
        let mut source = io::repeat(0).take(MAX_DOWNLOAD_BYTES + 1024);
        let error = expected.verify_body(&mut source, io::sink()).unwrap_err();
        assert!(error.to_string().contains("128 MiB"));
        assert_eq!(source.limit(), 1023);
    }

    #[test]
    fn minio_adapter_only_registers_read_and_export_capabilities() {
        let adapter = super::super::ResourceAdapter::for_engine("minio").unwrap();
        let caps = adapter.capabilities;
        assert!(caps.test_connection && caps.list_namespaces && caps.list_objects);
        assert!(caps.inspect_object && caps.execute_read && caps.export);
        assert!(!caps.execute_write && !caps.schema_mutation);
    }

    #[test]
    fn local_socks_keeps_configured_http_authority_without_dns() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let (mut connection, _) = listener.accept().unwrap();
            accept_fixed_socks_request(&mut connection).unwrap();
            acknowledge_socks_request(&mut connection).unwrap();
            let request = read_request(&mut connection);
            respond(&mut connection, "200 OK", "");
            request
        });
        let app_client = Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::all(format!("socks5h://127.0.0.1:{port}")).unwrap())
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap();
        app_client
            .get("http://fixture.invalid:12345/bucket/object")
            .send()
            .unwrap();
        let request = worker.join().unwrap();
        assert!(request.starts_with("GET /bucket/object HTTP/1.1"));
        assert!(request.contains("host: fixture.invalid:12345"));
    }
}
