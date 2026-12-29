use super::*;
use crate::models::{ResourceCapabilities, ResourceCategory};
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

const TOKEN: &str = "synthetic-consul-token-only";

fn connection() -> DatabaseConnection {
    DatabaseConnection {
        id: 31,
        name: "synthetic fixture".into(),
        server_id: 0,
        engine: "consul".into(),
        // 分类待后续产品批次确定，此候选不注册 ResourceAdapter。
        category: ResourceCategory::KeyValue,
        connection_mode: ConnectionMode::Native,
        capabilities: ResourceCapabilities {
            test_connection: true,
            list_objects: true,
            ..ResourceCapabilities::default()
        },
        host: "127.0.0.1".into(),
        port: 8501,
        username: String::new(),
        database_name: String::new(),
        db_index: 0,
        is_prod_protect: false,
        prod_databases: String::new(),
        prod_db_list: String::new(),
        ssh_tunnel: false,
        ai_tier: "default".into(),
        created_at: String::new(),
        updated_at: "synthetic-revision-1".into(),
        driver: "unavailable".into(),
        namespace: String::new(),
        credentials_ref: "resource-consul-synthetic-fixture".into(),
        tls_config: r#"{"enabled":true,"verify":true}"#.into(),
    }
}

fn prepared(
    connection: &DatabaseConnection,
) -> (Url, header::HeaderValue, super::super::DatabasePassword) {
    prepare(connection, connection, ConsulResource::Health, 2000, || {
        Ok(Some(super::super::DatabasePassword(TOKEN.into())))
    })
    .unwrap()
}

#[test]
fn fixed_paths_https_saved_port_and_sensitive_header() {
    let connection = connection();
    for (resource, path) in [
        (ConsulResource::Health, "/v1/health/state/any"),
        (ConsulResource::Services, "/v1/catalog/services"),
    ] {
        let url = request_url(&connection, resource, 2000).unwrap();
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        assert_eq!(url.port(), Some(8501));
        assert_eq!(url.path(), path);
        assert!(url.query().is_none());
    }
    assert!(prepared(&connection).1.is_sensitive());
}

#[test]
fn identity_changes_rejected_before_credential_provider() {
    let expected = connection();
    let mut variants = Vec::new();
    macro_rules! changed {
        ($field:ident, $value:expr) => {{
            let mut saved = expected.clone();
            saved.$field = $value;
            variants.push(saved);
        }};
    }
    changed!(id, 32);
    changed!(host, "169.254.169.254".into());
    changed!(port, 443);
    changed!(credentials_ref, "resource-another-synthetic-fixture".into());
    changed!(updated_at, "synthetic-revision-2".into());
    changed!(tls_config, r#"{"enabled":true,"verify":false}"#.into());
    changed!(driver, "other".into());
    changed!(server_id, 4);
    changed!(namespace, "another".into());
    changed!(username, "unexpected".into());
    changed!(connection_mode, ConnectionMode::Agent);
    changed!(ssh_tunnel, true);
    changed!(engine, "nats".into());
    changed!(category, ResourceCategory::Sql);
    let mut changed_capabilities = expected.clone();
    changed_capabilities.capabilities.list_objects = false;
    variants.push(changed_capabilities);
    for saved in variants {
        let result = prepare(&expected, &saved, ConsulResource::Health, 2000, || {
            panic!("provider must not run for a changed identity")
        });
        assert!(result.is_err());
    }
}

#[test]
fn invalid_target_cannot_read_credentials_or_inject_paths() {
    for host in [
        "",
        "example.test/path",
        "example.test?x=y",
        "example.test#x",
        "user@example.test",
        "https://example.test",
        "example.test:8501",
        "example.test\\path",
        "example.test%2fpath",
        " example.test",
        "a\n.test",
    ] {
        let mut connection = connection();
        connection.host = host.into();
        assert!(prepare(
            &connection,
            &connection,
            ConsulResource::Health,
            2000,
            || { panic!("provider must not run for an invalid target") }
        )
        .is_err());
    }
    let mut ipv6 = connection();
    ipv6.host = "::1".into();
    assert_eq!(prepared(&ipv6).0.host_str(), Some("[::1]"));
}

#[test]
fn unsupported_mode_tls_scope_and_bounds_fail_before_provider() {
    let base = connection();
    let mut variants = Vec::new();
    for tls in [
        "",
        "{}",
        r#"{"enabled":false,"verify":true}"#,
        r#"{"enabled":true,"verify":false}"#,
        r#"{"enabled":true,"verify":true,"proxy":"x"}"#,
    ] {
        let mut connection = base.clone();
        connection.tls_config = tls.into();
        variants.push(connection);
    }
    for port in [0, -1, 65536] {
        let mut connection = base.clone();
        connection.port = port;
        variants.push(connection);
    }
    let mut disabled = base.clone();
    disabled.capabilities.test_connection = false;
    variants.push(disabled);
    let mut wrong_category = base.clone();
    wrong_category.category = ResourceCategory::Sql;
    variants.push(wrong_category);
    for connection in variants {
        assert!(prepare(
            &connection,
            &connection,
            ConsulResource::Health,
            2000,
            || { panic!("provider must not run for unsupported configuration") }
        )
        .is_err());
    }
    for timeout in [0, 99, 30_001, u64::MAX] {
        assert!(request_url(&base, ConsulResource::Health, timeout).is_err());
    }
}

#[test]
fn saved_tls_requires_named_object_before_provider() {
    let mut saved = connection();
    for tls in [
        "[true,true]",
        " [true,true] ",
        r#"{"enabled":true,"enabled":true,"verify":true}"#,
    ] {
        saved.tls_config = tls.into();
        let error = prepare(&saved, &saved, ConsulResource::Health, 2000, || {
            panic!("provider must not run for an invalid TLS object")
        })
        .unwrap_err();
        assert!(matches!(error, AppError::ResourceInvalidConfig(_)));
    }
    saved.tls_config = r#" {"verify":true,"enabled":true} "#.into();
    assert_eq!(prepared(&saved).0.scheme(), "https");
}

#[test]
fn missing_empty_invalid_and_provider_errors_are_redacted() {
    let connection = connection();
    for token in [
        None,
        Some(String::new()),
        Some(" ".into()),
        Some("a\r\nb".into()),
        Some("令牌".into()),
        Some("x".repeat(MAX_TOKEN_BYTES + 1)),
    ] {
        let error = prepare(
            &connection,
            &connection,
            ConsulResource::Health,
            2000,
            || Ok(token.map(super::super::DatabasePassword)),
        )
        .unwrap_err();
        assert!(matches!(error, AppError::ResourceAuthRequired(_)));
        assert!(!error.to_string().contains(TOKEN));
    }
    let error = prepare(
        &connection,
        &connection,
        ConsulResource::Health,
        2000,
        || Err(AppError::Custom(TOKEN.into())),
    )
    .unwrap_err();
    assert!(!error.to_string().contains(TOKEN));
}

#[test]
fn health_projects_counts_and_discards_check_output() {
    let bytes = serde_json::to_vec(&json!([
        {"Status":"passing","Output":TOKEN,"Node":TOKEN},
        {"Status":"warning"}, {"Status":"critical"}
    ]))
    .unwrap();
    let output = project(&bytes, ConsulResource::Health, TOKEN).unwrap();
    assert!(matches!(
        output,
        ConsulResponse::Health {
            passing: 1,
            warning: 1,
            critical: 1
        }
    ));
    assert!(!serde_json::to_string(&output).unwrap().contains(TOKEN));
}

#[test]
fn service_projection_rejects_token_in_names_or_tags() {
    for token in [TOKEN, "[REDACTED]", "REDACTED", "x"] {
        let at_limit = format!("{}{token}", "-".repeat(MAX_TEXT_BYTES - token.len()));
        for value in [token, &at_limit] {
            for body in [
                json!({(value): [], "ordinary": []}),
                json!({"ordinary": [value]}),
            ] {
                let bytes = serde_json::to_vec(&body).unwrap();
                let error = project(&bytes, ConsulResource::Services, token).unwrap_err();
                assert!(matches!(error, AppError::ResourceUnsupported(_)));
                assert_eq!(error.to_string(), "服务目录含敏感字段");
                assert!(!error.to_string().contains(token));
            }
        }
    }
}

#[test]
fn health_projection_requires_object_items() {
    for body in [
        r#"[["passing"]]"#,
        r#"[{"Status":"passing"}, ["warning"]]"#,
        r#"[{"Status":"passing","Status":"warning"}]"#,
    ] {
        assert!(matches!(
            project(body.as_bytes(), ConsulResource::Health, TOKEN),
            Err(AppError::ResourceUnsupported(_))
        ));
    }
}

#[test]
fn parser_and_semantic_bounds_fail_closed() {
    for body in [
        "null",
        "{}",
        "[{}]",
        r#"[{"Status":"unknown"}]"#,
        "not-json",
    ] {
        assert!(project(body.as_bytes(), ConsulResource::Health, TOKEN).is_err());
    }
    for body in [
        "null",
        "[]",
        r#"{"service":null}"#,
        r#"{"service":[1]}"#,
        r#"{"":[]}"#,
        r#"{"service":["\n"]}"#,
        r#"{"duplicate":[],"duplicate":[]}"#,
    ] {
        assert!(project(body.as_bytes(), ConsulResource::Services, TOKEN).is_err());
    }
    let too_many_checks =
        serde_json::to_vec(&vec![json!({"Status":"passing"}); MAX_ITEMS + 1]).unwrap();
    assert!(project(&too_many_checks, ConsulResource::Health, TOKEN).is_err());
    let services: BTreeMap<_, _> = (0..=MAX_ITEMS)
        .map(|i| (format!("s{i}"), Vec::<String>::new()))
        .collect();
    assert!(project(
        &serde_json::to_vec(&services).unwrap(),
        ConsulResource::Services,
        TOKEN
    )
    .is_err());
    let tags = serde_json::to_vec(&json!({"service": vec!["tag"; MAX_TAGS + 1]})).unwrap();
    assert!(project(&tags, ConsulResource::Services, TOKEN).is_err());
    let long = serde_json::to_vec(&json!({"x".repeat(MAX_TEXT_BYTES + 1):[]})).unwrap();
    assert!(project(&long, ConsulResource::Services, TOKEN).is_err());
    assert!(project(
        &vec![b' '; MAX_RESPONSE_BYTES + 1],
        ConsulResource::Health,
        TOKEN
    )
    .is_err());
}

#[test]
fn exact_item_tag_text_and_byte_limits_are_accepted() {
    let checks = serde_json::to_vec(&vec![json!({"Status":"passing"}); MAX_ITEMS]).unwrap();
    assert!(matches!(
        project(&checks, ConsulResource::Health, TOKEN).unwrap(),
        ConsulResponse::Health {
            passing: MAX_ITEMS,
            warning: 0,
            critical: 0
        }
    ));
    // 语义上限可以被独立的字节上限进一步收紧，所以分别验证各上限。
    let small_services: BTreeMap<_, _> = (0..MAX_ITEMS)
        .map(|index| (format!("service-{index}"), Vec::<String>::new()))
        .collect();
    let output = project(
        &serde_json::to_vec(&small_services).unwrap(),
        ConsulResource::Services,
        TOKEN,
    )
    .unwrap();
    assert!(matches!(output, ConsulResponse::Services(items) if items.len() == MAX_ITEMS));
    let tags = serde_json::to_vec(
        &json!({"x".repeat(MAX_TEXT_BYTES): vec!["x".repeat(MAX_TEXT_BYTES); MAX_TAGS]}),
    )
    .unwrap();
    assert!(project(&tags, ConsulResource::Services, TOKEN).is_ok());
    let mut full_body = b"[]".to_vec();
    full_body.resize(MAX_RESPONSE_BYTES, b' ');
    assert!(project(&full_body, ConsulResource::Health, TOKEN).is_ok());
}

struct Fixture {
    url: Url,
    task: JoinHandle<String>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fixture(response: Vec<u8>, delay: Duration) -> Fixture {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut saved = connection();
    saved.port = i32::from(port);
    let mut url = request_url(&saved, ConsulResource::Health, 2000).unwrap();
    // 仅传输单测把已验证 URL 改为回环 HTTP，生产入口强制 HTTPS。
    url.set_scheme("http").unwrap();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
            assert!(request.len() <= 8192);
        }
        let split = response
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .map(|index| index + 4)
            .unwrap_or(response.len());
        let _ = stream.write_all(&response[..split]).await;
        tokio::time::sleep(delay).await;
        let _ = stream.write_all(&response[split..]).await;
        String::from_utf8(request).unwrap()
    });
    Fixture { url, task }
}

fn reply(status: u16, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 {status} fixture\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

async fn run(
    fixture: &Fixture,
    resource: ConsulResource,
    budget: Duration,
) -> Result<ConsulResponse, AppError> {
    let mut url = fixture.url.clone();
    url.set_path(resource.path());
    query(url, prepared(&connection()).1, TOKEN, resource, budget).await
}

#[tokio::test]
async fn mock_only_fixed_get_and_token_header_are_sent() {
    for resource in [ConsulResource::Health, ConsulResource::Services] {
        let body = if resource == ConsulResource::Health {
            b"[]"
        } else {
            b"{}"
        };
        let mut fixture = fixture(reply(200, "", body), Duration::ZERO).await;
        run(&fixture, resource, Duration::from_secs(2))
            .await
            .unwrap();
        let request = (&mut fixture.task).await.unwrap();
        assert!(request.starts_with(&format!("GET {} HTTP/1.1\r\n", resource.path())));
        assert!(request
            .to_ascii_lowercase()
            .contains(&format!("x-consul-token: {TOKEN}\r\n")));
        assert!(request
            .to_ascii_lowercase()
            .contains("accept-encoding: identity\r\n"));
        assert!(!request.contains("?"));
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
    }
}

#[tokio::test]
async fn mock_redirect_never_sends_token_to_second_target() {
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let location = format!(
        "Location: http://127.0.0.1:{}/secret\r\n",
        second.local_addr().unwrap().port()
    );
    for status in [301, 302, 303, 307, 308] {
        let fixture = fixture(reply(status, &location, TOKEN.as_bytes()), Duration::ZERO).await;
        let error = run(&fixture, ConsulResource::Health, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(!error.to_string().contains(TOKEN));
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), second.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn mock_status_acl_compression_and_content_length_fail_closed() {
    for response in [
        reply(401, "", TOKEN.as_bytes()),
        reply(403, "", TOKEN.as_bytes()),
        reply(500, "", TOKEN.as_bytes()),
        reply(408, "", TOKEN.as_bytes()),
        reply(504, "", TOKEN.as_bytes()),
        reply(200, "", TOKEN.as_bytes()),
        reply(200, "Content-Encoding: gzip\r\n", b"[]"),
        reply(200, "X-Consul-Results-Filtered-By-ACLs: true\r\n", b"[]"),
        reply(200, "X-Consul-Results-Filtered-By-ACLs: false\r\nX-Consul-Results-Filtered-By-ACLs: true\r\n", b"[]"),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_RESPONSE_BYTES + 1
        )
        .into_bytes(),
    ] {
        let fixture = fixture(response, Duration::ZERO).await;
        let error = run(&fixture, ConsulResource::Health, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(!error.to_string().contains(TOKEN));
    }
}

#[tokio::test]
async fn mock_chunked_response_byte_limit() {
    let body = vec![b' '; MAX_RESPONSE_BYTES + 1];
    let mut response =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
    response.extend_from_slice(format!("{:x}\r\n", body.len()).as_bytes());
    response.extend_from_slice(&body);
    response.extend_from_slice(b"\r\n0\r\n\r\n");
    let fixture = fixture(response, Duration::ZERO).await;
    assert!(
        run(&fixture, ConsulResource::Health, Duration::from_secs(2))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn mock_deadline_includes_response_body() {
    let fixture = fixture(reply(200, "", b"[]"), Duration::from_secs(2)).await;
    let start = Instant::now();
    let error = run(&fixture, ConsulResource::Health, Duration::from_millis(100))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        AppError::RemoteDatabase(RemoteDatabaseFailure::Timeout)
    ));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn mock_untrusted_tls_never_sends_application_credentials() {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use std::{io::Read, net::TcpListener as SyncListener, sync::Arc};

    super::super::ensure_rustls_provider();
    // 这些 DER 仅为本测试生成，证书及私钥属于公开合成夹具。
    let cert = CertificateDer::from(include_bytes!("consul_fixture/cert.der").to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        include_bytes!("consul_fixture/key.der").to_vec(),
    ));
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let listener = SyncListener::bind("127.0.0.1:0").unwrap();
    let mut saved = connection();
    saved.port = i32::from(listener.local_addr().unwrap().port());
    let (url, header, token) = prepared(&saved);
    let server = tokio::task::spawn_blocking(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let conn = rustls::ServerConnection::new(Arc::new(config)).unwrap();
        let mut stream = rustls::StreamOwned::new(conn, socket);
        let mut plaintext = Vec::new();
        assert!(stream.read_to_end(&mut plaintext).is_err());
        assert!(plaintext.is_empty());
    });
    let error = query(
        url,
        header,
        &token,
        ConsulResource::Health,
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    assert!(!error.to_string().contains(TOKEN));
    server.await.unwrap();
}

#[tokio::test]
async fn mock_environment_proxy_cannot_receive_credentials() {
    const CHILD_MARKER: &str = "OPSPUB_CONSUL_PROXY_FIXTURE";
    if std::env::var_os(CHILD_MARKER).is_some() {
        let fixture = fixture(reply(200, "", b"[]"), Duration::ZERO).await;
        run(&fixture, ConsulResource::Health, Duration::from_secs(2))
            .await
            .unwrap();
        return;
    }
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    // 代理环境仅传给本测试的子进程，避免全套测试并发时更改全局环境。
    let test_name = concat!(
        module_path!(),
        "::mock_environment_proxy_cannot_receive_credentials"
    )
    .split_once("::")
    .unwrap()
    .1;
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test_name, "--nocapture"])
        .env(CHILD_MARKER, "1");
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        command.env(
            key,
            if key.eq_ignore_ascii_case("no_proxy") {
                ""
            } else {
                &proxy_url
            },
        );
    }
    let output = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), proxy.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn saved_entry_missing_connection_fails_without_credentials() {
    let db = Arc::new(Database::init(":memory:").unwrap());
    let error = query_saved(db, &connection(), ConsulResource::Health, 2000)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::ResourceInvalidConfig(_)));
}

#[tokio::test]
async fn saved_entry_deadline_includes_credential_lock_wait() {
    let db = Arc::new(Database::init(":memory:").unwrap());
    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let holder = tokio::task::spawn_blocking(move || {
        let _lock = super::super::DATABASE_CONNECTION_WRITES.lock().unwrap();
        locked_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    });
    locked_rx.await.unwrap();
    let start = Instant::now();
    let error = query_saved(db, &connection(), ConsulResource::Health, 100)
        .await
        .unwrap_err();
    let elapsed = start.elapsed();
    release_tx.send(()).unwrap();
    holder.await.unwrap();
    assert!(matches!(
        error,
        AppError::RemoteDatabase(RemoteDatabaseFailure::Timeout)
    ));
    assert!(elapsed < Duration::from_secs(1));
}

#[cfg(not(feature = "consul-product"))]
#[test]
fn public_capability_stays_disabled() {
    assert!(crate::services::resource_connection::ResourceAdapter::for_engine("consul").is_err());
}
