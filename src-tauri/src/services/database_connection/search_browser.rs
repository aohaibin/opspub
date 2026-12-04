use std::io::Read;
use std::net::SocketAddr;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::{Method, StatusCode, Url};
use serde_json::{Map, Value};

use crate::database::Database;
use crate::error::AppError;
use crate::models::DatabaseConnection;
use crate::models::{SearchIndexItem, SearchPage};
use crate::services::audit::AuditService;
use crate::services::resource_connection::{ResourceParams, ResourceRoute, TlsMode};

const MAX_INDEX_NAME_BYTES: usize = 255;
const MAX_QUERY_BYTES: usize = 64 * 1024;
const MAX_PAGE_SIZE: u32 = 100;
const MAX_RESULT_OFFSET: u32 = 10_000;
const MAX_INDEX_COUNT: usize = 500;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_MAPPING_BYTES: usize = 512 * 1024;
const MAX_INDEX_LIST_BYTES: usize = 256 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const REDACTED_VALUE: &str = "[REDACTED]";

fn invalid(message: &str) -> AppError {
    AppError::ResourceInvalidConfig(message.into())
}

fn bounded_response() -> AppError {
    AppError::ResourceUnsupported("搜索服务返回超过单页字节上限，请缩小结果范围".into())
}

fn safe_server_error(status: StatusCode) -> AppError {
    match status {
        StatusCode::UNAUTHORIZED => AppError::ResourceAuthRequired("搜索服务认证失败".into()),
        StatusCode::FORBIDDEN => AppError::ResourceAuthRequired("搜索服务拒绝当前只读权限".into()),
        StatusCode::NOT_FOUND => AppError::NotFound("搜索索引不存在或无权访问".into()),
        StatusCode::TOO_MANY_REQUESTS
        | StatusCode::REQUEST_TIMEOUT
        | StatusCode::GATEWAY_TIMEOUT => {
            AppError::RemoteDatabase(crate::error::RemoteDatabaseFailure::Timeout)
        }
        _ => AppError::ResourceUnsupported("搜索服务请求失败，请检查连接状态和只读权限".into()),
    }
}

fn validate_index(index: &str) -> Result<(), AppError> {
    if index.is_empty()
        || index.len() > MAX_INDEX_NAME_BYTES
        || index == "."
        || index == ".."
        || !index
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(invalid("索引名无效，只支持字母、数字、点、下划线和连字符"));
    }
    Ok(())
}

fn validate_query(query: &str) -> Result<Map<String, Value>, AppError> {
    if query.len() > MAX_QUERY_BYTES || query.contains('\0') {
        return Err(invalid("Search JSON 不能超过 64 KiB 或包含 NUL"));
    }
    if query.trim().is_empty() {
        return Ok(Map::new());
    }
    let value: Value =
        serde_json::from_str(query).map_err(|_| invalid("Search 条件必须是有效 JSON 对象"))?;
    let body = value
        .as_object()
        .ok_or_else(|| invalid("Search 条件必须是有效 JSON 对象"))?;
    if body.keys().any(|key| {
        !matches!(
            key.as_str(),
            "query" | "sort" | "_source" | "track_total_hits"
        )
    }) {
        return Err(invalid(
            "Search 仅允许 query、sort、_source 和 track_total_hits 字段",
        ));
    }
    if contains_script(&value) {
        return Err(invalid("Search 脚本和运行时代码不受支持"));
    }
    Ok(body.clone())
}

fn contains_script(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "script" | "script_score" | "script_fields" | "runtime_mappings" | "terms_lookup"
            ) || contains_script(value)
        }),
        Value::Array(items) => items.iter().any(contains_script),
        _ => false,
    }
}

fn build_search_body(query: &str, from: u32, size: u32) -> Result<Vec<u8>, AppError> {
    if size == 0
        || size > MAX_PAGE_SIZE
        || from
            .checked_add(size)
            .is_none_or(|end| end > MAX_RESULT_OFFSET)
    {
        return Err(invalid("Search 分页最多 100 条，单次浏览最多 10,000 条"));
    }
    let mut body = validate_query(query)?;
    if !body.contains_key("query") {
        body.insert("query".into(), serde_json::json!({"match_all": {}}));
    }
    body.insert("from".into(), Value::from(from));
    body.insert("size".into(), Value::from(size));
    body.insert("track_total_hits".into(), Value::from(MAX_RESULT_OFFSET));
    serde_json::to_vec(&Value::Object(body)).map_err(|_| invalid("Search 条件无法编码"))
}

fn request_url(
    connection: &DatabaseConnection,
    db: &Database,
    path: &str,
    query: &[(&str, &str)],
) -> Result<(Url, Option<SocketAddr>, Option<super::MysqlTunnel>), AppError> {
    let params = ResourceParams::from_connection(connection)?;
    let (host, port, resolve_to, tunnel) = match params.route {
        ResourceRoute::Direct { host, port } => (host, port, None, None),
        ResourceRoute::SshTunnel(target) => {
            let host = target.host;
            let port = target.port;
            let tunnel = super::open_database_tunnel(db, target)?;
            let address = SocketAddr::from(([127, 0, 0, 1], tunnel.port));
            (host, port, Some(address), Some(tunnel))
        }
        _ => {
            return Err(AppError::ResourceUnsupported(
                "当前搜索连接路由不受支持".into(),
            ))
        }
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
    let mut url = Url::parse(&format!("{scheme}://{authority}:{port}{path}"))
        .map_err(|_| invalid("搜索服务地址无效"))?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    Ok((url, resolve_to, tunnel))
}

fn request(
    connection: &DatabaseConnection,
    password: Option<&str>,
    db: &Database,
    method: Method,
    path: &str,
    query: &[(&str, &str)],
    body: Option<&[u8]>,
    limit: usize,
) -> Result<Value, AppError> {
    let (url, resolve_to, _tunnel) = request_url(connection, db, path, query)?;
    let params = ResourceParams::from_connection(connection)?;
    let verify_cert = !matches!(params.tls, TlsMode::Required { verify: false });
    let mut builder = Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .danger_accept_invalid_certs(!verify_cert)
        .danger_accept_invalid_hostnames(!verify_cert);
    if let Some(address) = resolve_to {
        builder = builder.resolve(
            url.host_str().ok_or_else(|| invalid("搜索服务主机为空"))?,
            address,
        );
    }
    let client = builder
        .build()
        .map_err(|_| AppError::ResourceUnsupported("无法初始化搜索服务 HTTP 客户端".into()))?;
    let mut request = client.request(method, url);
    if let Some(username) =
        (!connection.username.is_empty()).then_some(connection.username.as_str())
    {
        request = request.basic_auth(username, password);
    }
    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_vec());
    }
    let response = request.send().map_err(|_| {
        AppError::RemoteDatabase(crate::error::RemoteDatabaseFailure::UnknownTransport)
    })?;
    read_json_response(response, limit, password)
}

fn read_json_response(
    response: Response,
    limit: usize,
    password: Option<&str>,
) -> Result<Value, AppError> {
    if !response.status().is_success() {
        return Err(safe_server_error(response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(bounded_response());
    }
    let mut bytes =
        Vec::with_capacity(response.content_length().unwrap_or(0).min(limit as u64) as usize);
    response
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| AppError::ResourceUnsupported("无法读取搜索服务响应".into()))?;
    if bytes.len() > limit {
        return Err(bounded_response());
    }
    let mut value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::ResourceUnsupported("搜索服务返回格式无效或超过字节上限".into()))?;
    redact_response(&mut value, password);
    Ok(value)
}

fn redact_response(value: &mut Value, password: Option<&str>) {
    match value {
        Value::Object(object) => {
            let original = std::mem::take(object);
            let mut redacted = Map::new();
            for (key, mut child) in original {
                let key_lower = key.to_ascii_lowercase();
                let credential_field = [
                    "password",
                    "passwd",
                    "authorization",
                    "access_token",
                    "refresh_token",
                    "api_key",
                    "apikey",
                    "secret",
                    "private_key",
                ]
                .iter()
                .any(|part| key_lower.contains(part));
                if credential_field {
                    continue;
                }
                redact_response(&mut child, password);
                let safe_key = password
                    .filter(|password| !password.is_empty())
                    .map_or(key.clone(), |password| {
                        key.replace(password, redaction_marker(password))
                    });
                let safe_key = unique_redacted_key(&redacted, safe_key);
                redacted.insert(safe_key, child);
            }
            *object = redacted;
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| redact_response(item, password)),
        Value::String(text) => {
            if let Some(password) = password.filter(|password| !password.is_empty()) {
                *text = text.replace(password, redaction_marker(password));
            }
        }
        _ => {}
    }
}

fn redaction_marker(password: &str) -> &'static str {
    if REDACTED_VALUE.contains(password) {
        ""
    } else {
        REDACTED_VALUE
    }
}

fn unique_redacted_key(object: &Map<String, Value>, key: String) -> String {
    if !object.contains_key(&key) {
        return key;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{key}#{suffix}");
        if !object.contains_key(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn audited<T>(
    db: &Database,
    connection: &DatabaseConnection,
    action: &str,
    result: Result<T, AppError>,
) -> Result<T, AppError> {
    let server_alias = if connection.server_id > 0 {
        db.get_server_by_id(connection.server_id)?
            .map(|server| server.alias)
            .unwrap_or_else(|| "数据库连接".into())
    } else {
        "本机".into()
    };
    AuditService::add_log(
        db,
        &server_alias,
        "search-read",
        "database-workbench",
        action,
    )?;
    result
}

pub(super) fn cluster_health(
    connection: &DatabaseConnection,
    password: Option<&str>,
    db: &Database,
) -> Result<Value, AppError> {
    let result = request(
        connection,
        password,
        db,
        Method::GET,
        "/_cluster/health",
        &[],
        None,
        64 * 1024,
    )
    .and_then(|value| {
        value
            .as_object()
            .cloned()
            .map(Value::Object)
            .ok_or_else(|| AppError::ResourceUnsupported("集群状态响应格式无效".into()))
    });
    audited(db, connection, "cluster-health", result)
}

pub(super) fn list_indices(
    connection: &DatabaseConnection,
    password: Option<&str>,
    db: &Database,
) -> Result<Vec<SearchIndexItem>, AppError> {
    let result = request(
        connection,
        password,
        db,
        Method::GET,
        "/_cat/indices",
        &[
            ("format", "json"),
            ("h", "index,health,status,docs.count,store.size"),
            ("s", "index"),
        ],
        None,
        MAX_INDEX_LIST_BYTES,
    )
    .and_then(|value| {
        let items = value
            .as_array()
            .ok_or_else(|| AppError::ResourceUnsupported("索引列表响应格式无效".into()))?;
        if items.len() > MAX_INDEX_COUNT {
            return Err(bounded_response());
        }
        items
            .iter()
            .map(|item| {
                let item = item
                    .as_object()
                    .ok_or_else(|| AppError::ResourceUnsupported("索引列表响应格式无效".into()))?;
                let index = item
                    .get("index")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AppError::ResourceUnsupported("索引列表响应缺少索引名".into()))?
                    .to_owned();
                validate_index(&index)?;
                Ok(SearchIndexItem {
                    index,
                    health: item
                        .get("health")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    status: item
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    docs_count: item
                        .get("docs.count")
                        .and_then(Value::as_str)
                        .and_then(|count| count.parse().ok()),
                    store_size: item
                        .get("store.size")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                })
            })
            .collect()
    });
    audited(db, connection, "list-indices", result)
}

pub(super) fn mapping(
    connection: &DatabaseConnection,
    password: Option<&str>,
    db: &Database,
    index: &str,
) -> Result<Value, AppError> {
    validate_index(index)?;
    let path = format!("/{index}/_mapping");
    let result = request(
        connection,
        password,
        db,
        Method::GET,
        &path,
        &[],
        None,
        MAX_MAPPING_BYTES,
    );
    audited(db, connection, "read-mapping", result)
}

pub(super) fn search(
    connection: &DatabaseConnection,
    password: Option<&str>,
    db: &Database,
    index: &str,
    query: &str,
    from: u32,
    size: u32,
) -> Result<SearchPage, AppError> {
    validate_index(index)?;
    let body = build_search_body(query, from, size)?;
    let path = format!("/{index}/_search");
    let result = request(
        connection,
        password,
        db,
        Method::POST,
        &path,
        &[],
        Some(&body),
        MAX_RESPONSE_BYTES,
    )
    .and_then(|value| parse_search_page(index, value, from, size));
    audited(db, connection, "read-search-page", result)
}

fn parse_search_page(
    index: &str,
    value: Value,
    from: u32,
    size: u32,
) -> Result<SearchPage, AppError> {
    let hits = value
        .get("hits")
        .and_then(Value::as_object)
        .ok_or_else(|| AppError::ResourceUnsupported("Search 响应缺少 hits".into()))?;
    let total = match hits.get("total") {
        Some(Value::Number(number)) => number.as_u64(),
        Some(Value::Object(total)) => total.get("value").and_then(Value::as_u64),
        _ => None,
    }
    .ok_or_else(|| AppError::ResourceUnsupported("Search 命中数格式无效".into()))?;
    let items = hits
        .get("hits")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::ResourceUnsupported("Search 文档列表格式无效".into()))?;
    if items.len() > size as usize {
        return Err(bounded_response());
    }
    let items = items.iter().cloned().collect::<Vec<_>>();
    Ok(SearchPage {
        index: index.into(),
        total: total.min(u64::from(MAX_RESULT_OFFSET)),
        from,
        size,
        has_more: from.saturating_add(items.len() as u32)
            < total.min(u64::from(MAX_RESULT_OFFSET)) as u32,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    fn fixture_connection(port: u16) -> DatabaseConnection {
        DatabaseConnection {
            id: 7,
            name: "local-fixture".into(),
            server_id: 0,
            engine: "elasticsearch".into(),
            category: crate::models::ResourceCategory::Search,
            connection_mode: crate::models::ConnectionMode::Native,
            capabilities: crate::models::ResourceCapabilities::for_engine("elasticsearch"),
            host: "127.0.0.1".into(),
            port: i32::from(port),
            username: "fixture-user".into(),
            database_name: String::new(),
            db_index: 0,
            is_prod_protect: false,
            prod_databases: String::new(),
            prod_db_list: String::new(),
            ssh_tunnel: false,
            ai_tier: "default".into(),
            created_at: String::new(),
            updated_at: String::new(),
            driver: "search-http".into(),
            namespace: String::new(),
            credentials_ref: "fixture-reference".into(),
            tls_config: r#"{"enabled":false}"#.into(),
        }
    }

    fn local_http_fixture(status: &str, body: &'static str) -> (u16, JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind local fixture");
        let port = listener.local_addr().expect("fixture address").port();
        let status = status.to_owned();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept local request");
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .expect("set read timeout");
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).expect("read request headers");
                request.push(byte[0]);
            }
            let headers = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let mut body_bytes = vec![0; content_length];
            stream
                .read_exact(&mut body_bytes)
                .expect("read request body");
            request.extend_from_slice(&body_bytes);
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ).expect("write fixture response");
            request
        });
        (port, worker)
    }

    #[test]
    fn search_request_is_json_serialized_bounded_and_read_only() {
        let body = build_search_body(
            r#"{"query":{"match":{"message":"x"}},"sort":[{"createdAt":"desc"}]}"#,
            100,
            50,
        )
        .expect("bounded request");
        let body: Value = serde_json::from_slice(&body).expect("json request");
        assert_eq!(body["from"], 100);
        assert_eq!(body["size"], 50);
        assert_eq!(body["track_total_hits"], MAX_RESULT_OFFSET);
        assert_eq!(body["query"]["match"]["message"], "x");
        assert!(build_search_body(r#"{} , "path":"/_delete_by_query""#, 0, 10).is_err());
        assert!(build_search_body(
            r#"{"query":{"script":{"source":"ctx._source.x=1"}}}"#,
            0,
            10
        )
        .is_err());
        assert!(build_search_body("{}", 0, 101).is_err());
        assert!(build_search_body("{}", 9_999, 2).is_err());
    }

    #[test]
    fn index_names_cannot_change_rest_method_or_path() {
        for index in [
            "a/b",
            "a,b",
            "*",
            "..",
            "name?pretty",
            "name#frag",
            "name%2f_other",
        ] {
            assert!(validate_index(index).is_err(), "accepted {index}");
        }
        for index in ["logs-2026", ".kibana", "tenant_data.1"] {
            assert!(validate_index(index).is_ok(), "rejected {index}");
        }
    }

    #[test]
    fn response_parser_preserves_page_bounds_and_redacts_credentials() {
        let mut response = serde_json::json!({
            "hits": {
                "total": { "value": 3, "relation": "eq" },
                "hits": [
                    { "_id": "1", "_source": { "message": "contains fixture-secret", "password": "fixture-secret", "count": 1 } }
                ]
            }
        });
        redact_response(&mut response, Some("fixture-secret"));
        let page = parse_search_page("logs", response, 0, 1).expect("page");
        assert!(page.has_more);
        assert_eq!(page.items[0]["_source"]["message"], "contains [REDACTED]");
        assert!(page.items[0]["_source"].get("password").is_none());
        assert!(parse_search_page("logs", serde_json::json!({}), 0, 1).is_err());
    }

    #[test]
    fn redaction_never_reintroduces_a_password_that_matches_the_marker() {
        let password = "REDACTED";
        let mut response = serde_json::json!({
            "_id": "REDACTED",
            "_source": {
                "key-REDACTED": "value-REDACTED",
                "[REDACTED]": "ordinary"
            }
        });
        redact_response(&mut response, Some(password));
        let serialized = serde_json::to_string(&response).expect("serialize redacted response");
        assert!(!serialized.contains(password));
        assert_eq!(response["_id"], "");
        assert_eq!(response["_source"]["key-"], "value-");
        assert_eq!(response["_source"]["[]"], "ordinary");
    }

    #[test]
    fn response_body_reader_rejects_oversized_content_length_before_parsing() {
        let (port, worker) = local_http_fixture("200 OK", r#"{"ok":true}"#);
        let connection = fixture_connection(port);
        let db = Database::init(":memory:").expect("in-memory database");
        let error = request(
            &connection,
            Some("fixture-secret"),
            &db,
            Method::GET,
            "/_cluster/health",
            &[],
            None,
            2,
        )
        .expect_err("reject oversized response");
        assert!(error.to_string().contains("超过单页字节上限"));
        assert!(String::from_utf8(worker.join().expect("fixture request"))
            .expect("request bytes")
            .contains("GET /_cluster/health HTTP/1.1"));
        assert_eq!(MAX_RESPONSE_BYTES, 1024 * 1024);
    }

    #[test]
    fn local_fake_http_transport_keeps_auth_out_of_url_and_redacts_response() {
        let body = r#"{"cluster_name":"fixture","password":"fixture-secret","authorization":"Basic fixture-secret","message":"fixture-secret"}"#;
        let (port, worker) = local_http_fixture("200 OK", body);
        let connection = fixture_connection(port);
        let db = Database::init(":memory:").expect("in-memory database");
        let response = request(
            &connection,
            Some("fixture-secret"),
            &db,
            Method::GET,
            "/_cluster/health",
            &[],
            None,
            64 * 1024,
        )
        .expect("local fake request");
        let captured =
            String::from_utf8(worker.join().expect("fixture request")).expect("request bytes");
        assert!(captured.starts_with("GET /_cluster/health HTTP/1.1"));
        assert!(captured
            .to_ascii_lowercase()
            .contains("authorization: basic"));
        assert!(!captured.contains("fixture-secret"));
        assert_eq!(response["message"], "[REDACTED]");
        assert!(response.get("password").is_none());
        assert!(response.get("authorization").is_none());
        assert!(!serde_json::to_string(&response)
            .expect("serialize fixture")
            .contains("fixture-secret"));
        assert!(!request_url(&connection, &db, "/_cluster/health", &[])
            .expect("safe URL")
            .0
            .as_str()
            .contains('@'));
    }

    #[test]
    fn local_fake_transport_receives_only_fixed_search_path_and_serialized_bounded_body() {
        let (port, worker) = local_http_fixture(
            "200 OK",
            r#"{"hits":{"total":{"value":2,"relation":"eq"},"hits":[{"_id":"1","_source":{"message":"fixture"}}]}}"#,
        );
        let connection = fixture_connection(port);
        let db = Database::init(":memory:").expect("in-memory database");
        let page = search(
            &connection,
            Some("fixture-secret"),
            &db,
            "logs-2026",
            r#"{"query":{"match":{"message":"quote \" ; /_delete_by_query"}}}"#,
            0,
            1,
        )
        .expect("bounded fake search");
        let captured =
            String::from_utf8(worker.join().expect("fixture request")).expect("request bytes");
        let headers_end = captured.find("\r\n\r\n").expect("request header end");
        let request_line = captured.lines().next().expect("request line");
        assert_eq!(request_line, "POST /logs-2026/_search HTTP/1.1");
        let request_body = &captured[headers_end + 4..];
        let request_body: Value = serde_json::from_str(request_body).expect("serialized JSON body");
        assert_eq!(
            request_body["query"]["match"]["message"],
            "quote \" ; /_delete_by_query"
        );
        assert_eq!(request_body["size"], 1);
        assert_eq!(request_body["from"], 0);
        assert_eq!(page.items.len(), 1);
        assert!(page.has_more);
        assert!(!captured.contains("fixture-secret"));
    }

    #[test]
    fn local_fake_search_redacts_passwords_in_object_keys_and_values_without_losing_collisions() {
        let body = r#"{"hits":{"total":{"value":1,"relation":"eq"},"hits":[{"_id":"fixture-phrase-908","_source":{"fixture-phrase-908":"value fixture-phrase-908","[REDACTED]":"existing value","nested":{"child-fixture-phrase-908":"nested fixture-phrase-908","message":"ordinary text"},"array":[{"array-fixture-phrase-908":"array value fixture-phrase-908"}]}}]}}"#;
        let (port, worker) = local_http_fixture("200 OK", body);
        let connection = fixture_connection(port);
        let db = Database::init(":memory:").expect("in-memory database");
        let page = search(
            &connection,
            Some("fixture-phrase-908"),
            &db,
            "logs",
            "{}",
            0,
            10,
        )
        .expect("sanitized fake search");
        let captured =
            String::from_utf8(worker.join().expect("fixture request")).expect("request bytes");
        assert!(!captured.contains("fixture-phrase-908"));

        let hit = &page.items[0];
        assert_eq!(hit["_id"], "[REDACTED]");
        let source = hit["_source"].as_object().expect("source object");
        assert_eq!(source.len(), 4);
        assert!(source.contains_key("[REDACTED]"));
        assert!(source.contains_key("[REDACTED]#2"));
        let collision_values = [
            source["[REDACTED]"].as_str().expect("first collided value"),
            source["[REDACTED]#2"]
                .as_str()
                .expect("second collided value"),
        ];
        assert!(collision_values.contains(&"existing value"));
        assert!(collision_values.contains(&"value [REDACTED]"));
        assert_eq!(source["nested"]["child-[REDACTED]"], "nested [REDACTED]");
        assert_eq!(source["nested"]["message"], "ordinary text");
        assert_eq!(
            source["array"][0]["array-[REDACTED]"],
            "array value [REDACTED]"
        );

        let serialized_page = serde_json::to_string(&page).expect("serialize SearchPage");
        assert!(!serialized_page.contains("fixture-secret"));
        assert!(serialized_page.contains("[REDACTED]#2"));
        assert!(serialized_page.contains("ordinary text"));
    }

    #[test]
    fn local_fake_auth_failure_does_not_echo_server_body() {
        let (port, worker) =
            local_http_fixture("401 Unauthorized", r#"{"error":"fixture-secret rejected"}"#);
        let connection = fixture_connection(port);
        let db = Database::init(":memory:").expect("in-memory database");
        let error = request(
            &connection,
            Some("fixture-secret"),
            &db,
            Method::GET,
            "/_cluster/health",
            &[],
            None,
            64 * 1024,
        )
        .expect_err("auth failure");
        let captured =
            String::from_utf8(worker.join().expect("fixture request")).expect("request bytes");
        assert_eq!(error.to_string(), "搜索服务认证失败");
        assert!(captured.starts_with("GET /_cluster/health HTTP/1.1"));
    }
}
