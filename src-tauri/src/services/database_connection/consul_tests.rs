use super::*;
use crate::error::CommandError;
use crate::models::ResourceCapabilities;
use crate::services::{
    database_connection::DatabaseConnectionService as Connections, resource_connection as center,
};
use serde_json::{json, Value};

fn input(port: u16) -> DatabaseConnectionInput {
    serde_json::from_value(json!({
        "name":"synthetic-name", "engine":"Consul", "host":"127.0.0.1",
        "port":port, "serverId":0
    }))
    .expect("合成连接")
}

fn request(value: Value) -> ReadRequest {
    serde_json::from_value(value).expect("合成只读请求")
}

fn code(error: AppError) -> String {
    CommandError::from(error).code
}

#[cfg(not(feature = "consul-product"))]
#[tokio::test]
async fn consul_disabled_also_blocks_reopened_connections() {
    let db = Arc::new(Database::init(":memory:").expect("内存库"));
    let invalid = |e| assert_eq!(code(e), "RESOURCE_UNSUPPORTED");
    assert_eq!(
        ResourceCapabilities::for_engine("consul"),
        ResourceCapabilities::default()
    );
    invalid(
        ResourceAdapter::for_engine("consul")
            .err()
            .expect("产品关闭"),
    );
    invalid(Connections::create(&db, input(8501)).expect_err("禁止新建"));
    invalid(Connections::test_draft(&db, input(8501)).expect_err("禁止草稿"));
    // 模拟启用构建中保存的配置，关闭后必须可见、不可执行，且不能丢失原始快照。
    let saved = db
        .add_database_connection(
            "synthetic",
            0,
            "consul",
            "127.0.0.1",
            8501,
            "",
            "",
            0,
            false,
            "",
            "",
            false,
            "default",
            "key-value",
            "native",
            r#"{"testConnection":true,"executeRead":true,"listObjects":true}"#,
            "consul-http",
            "",
            CONSUL_TLS,
            None,
            |_| "resource-consul-synthetic".into(),
            |_| Ok(()),
        )
        .expect("保存合成快照");
    let id = saved.id;
    invalid(center::connection_capabilities(&db, id).expect_err("快照关闭"));
    invalid(
        Connections::test_saved(&db, id)
            .await
            .expect_err("禁止测试"),
    );
    invalid(Connections::update(&db, id, input(8501)).expect_err("禁止更新"));
    invalid(Connections::delete(&db, id).expect_err("禁止删除"));
    for kind in ["health", "services"] {
        invalid(
            read(&db, request(json!({"kind":kind,"id":id})))
                .await
                .expect_err("禁止读取"),
        );
    }
    assert_eq!(
        center::list_connections(&db, None, None)
            .expect("列表")
            .items[0]
            .capabilities,
        ResourceCapabilities::default()
    );
    assert_eq!(
        Connections::list(&db).expect("旧版列表")[0].capabilities,
        ResourceCapabilities::default()
    );
    assert_eq!(
        lookup_connection(&db, id).expect("原记录").capabilities,
        saved.capabilities
    );
}

#[cfg(feature = "consul-product")]
pub(crate) use enabled::fixture_entry;

#[cfg(feature = "consul-product")]
mod enabled {
    use super::*;
    use crate::models::{ConnectionMode, DatabaseQueryRequest, ResourceCategory};
    use crate::services::database_connection::{ensure_rustls_provider, write_password};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            OnceLock,
        },
        time::Duration,
    };

    const TOKEN: &str = "synthetic-product-consul-token";
    static ACCOUNT: OnceLock<String> = OnceLock::new();
    static PROVISIONED: AtomicBool = AtomicBool::new(false);
    static ACCESSES: AtomicUsize = AtomicUsize::new(0);

    // 仅匹配本用例刚生成的随机引用，不替换全局 keyring 构造器。
    pub(crate) fn fixture_entry(account: &str) -> Option<Result<keyring::Entry, AppError>> {
        if ACCOUNT.get().map(String::as_str) != Some(account) {
            return None;
        }
        ACCESSES.fetch_add(1, Ordering::SeqCst);
        let entry =
            keyring::Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
        if PROVISIONED.load(Ordering::SeqCst) {
            write_password(&entry, TOKEN).expect("合成系统凭据");
        }
        Some(Ok(entry))
    }

    #[test]
    fn consul_save_rejects_secrets_insecure_tls_and_foreign_references() {
        let db = Database::init(":memory:").expect("内存库");
        for (field, value) in [
            ("password", json!(TOKEN)),
            ("token", json!(TOKEN)),
            ("credentialsRef", json!("database-2")),
            ("username", json!(TOKEN)),
            ("tlsConfig", json!(r#"{"enabled":true,"verify":false}"#)),
            ("tlsConfig", json!("[true,true]")),
            ("tlsConfig", json!("{}")),
            (
                "tlsConfig",
                json!(r#"{"enabled":true,"verify":true,"token":"synthetic"}"#),
            ),
            ("sshTunnel", json!(true)),
            ("serverId", json!(1)),
            ("databaseName", json!("kv")),
            ("host", json!("127.0.0.1/path")),
            ("port", json!(0)),
        ] {
            let mut raw = json!({"name":"fixture","engine":"consul","host":"127.0.0.1","port":8501,"serverId":0});
            raw[field] = value;
            let draft = serde_json::from_value(raw).expect("解析输入");
            let error = Connections::create(&db, draft).expect_err("必须拒绝非法输入");
            assert!(!error.to_string().contains(TOKEN));
            assert!(matches!(
                error,
                AppError::ResourceInvalidConfig(_) | AppError::InvalidInput(_)
            ));
        }
        assert!(Connections::list(&db).expect("无残留").is_empty());
    }

    #[tokio::test]
    async fn consul_snapshot_denies_policy_bypass_and_cross_engine_changes() {
        let db = Arc::new(Database::init(":memory:").expect("内存库"));
        let saved = db.add_database_connection(
            "synthetic", 0, "consul", "127.0.0.1", 8501, "", "", 0, false, "", "", false,
            "default", "key-value", "native",
            r#"{"testConnection":false,"listObjects":true,"executeWrite":true,"schemaMutation":true}"#,
            "consul-http", "", CONSUL_TLS, None, |_| "resource-consul-synthetic".into(), |_| Ok(()),
        ).expect("保存受限快照");
        let id = saved.id;
        assert_eq!(
            center::connection_capabilities(&db, id).expect("裁剪快照"),
            ResourceCapabilities::default()
        );
        for kind in ["health", "services"] {
            let err = read(&db, request(json!({"id":id,"kind":kind})))
                .await
                .expect_err("无读取权限");
            assert_eq!(code(err), "RESOURCE_UNSUPPORTED");
        }
        assert_eq!(
            code(
                Connections::test_saved(&db, id)
                    .await
                    .expect_err("无测试权限")
            ),
            "RESOURCE_UNSUPPORTED"
        );
        let mut other = input(3306);
        other.engine = "mysql".into();
        assert!(Connections::update(&db, id, other.clone()).is_err());
        other.connection_id = Some(id);
        assert!(Connections::test_draft(&db, other).is_err());
        assert!(Connections::test_draft(&db, input(8501)).is_err());
        assert!(Connections::update(&db, id, input(8502)).is_err());
        let mut renamed = input(8501);
        renamed.name = "renamed".into();
        let updated = Connections::update(&db, id, renamed).expect("保持受限快照");
        assert_eq!(updated.capabilities, ResourceCapabilities::default());
        assert_eq!(updated.credentials_ref, saved.credentials_ref);
        for sql in ["SELECT 1", "UPDATE example SET value=1"] {
            let err = Connections::execute_query(
                &db,
                DatabaseQueryRequest {
                    connection_id: id,
                    sql: sql.into(),
                    database_name: None,
                },
            )
            .expect_err("拒绝 SQL");
            assert_eq!(code(err), "RESOURCE_UNSUPPORTED");
        }
    }

    fn serve(listener: TcpListener) {
        ensure_rustls_provider();
        // 公开测试 CA 的合成回环证书含 127.0.0.1 SAN，客户端仍执行正常主机名校验。
        let cert = CertificateDer::from(include_bytes!("consul_fixture/loopback.der").to_vec());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            include_bytes!("consul_fixture/key.der").to_vec(),
        ));
        let config = Arc::new(
            rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .expect("测试证书"),
        );
        let catalog = r#"{"zeta":["tag-private"],"alpha":[]}"#;
        for (path, status, body) in [
            ("/v1/health/state/any", 200, r#"[{"Status":"passing"}]"#),
            (
                "/v1/health/state/any",
                200,
                r#"[{"Status":"warning","Output":"synthetic-product-consul-token"}]"#,
            ),
            ("/v1/catalog/services", 200, catalog),
            ("/v1/catalog/services", 200, catalog),
            ("/v1/catalog/services", 403, TOKEN),
            ("/v1/catalog/services", 504, TOKEN),
            (
                "/v1/catalog/services",
                200,
                r#"{"alpha":["synthetic-product-consul-token"]}"#,
            ),
        ] {
            let (socket, _) = listener.accept().expect("回环连接");
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .expect("限时");
            let conn = rustls::ServerConnection::new(Arc::clone(&config)).expect("TLS");
            let mut stream = rustls::StreamOwned::new(conn, socket);
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                let mut buf = [0; 512];
                let n = stream.read(&mut buf).expect("回环请求");
                assert!(n > 0 && header.len() + n <= 8192);
                header.extend_from_slice(&buf[..n]);
            }
            let header = String::from_utf8(header).expect("ASCII 请求");
            assert!(header.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
            assert!(header
                .to_ascii_lowercase()
                .contains(&format!("x-consul-token: {TOKEN}\r\n")));
            assert_eq!(header.matches(TOKEN).count(), 1);
            write!(stream,"HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).expect("回环响应");
            stream.flush().expect("发送");
        }
    }

    #[tokio::test]
    async fn consul_saved_crud_probe_and_paginated_https_reads_record_summaries_only() {
        let db = Arc::new(Database::init(":memory:").expect("内存库"));
        let listener = TcpListener::bind("127.0.0.1:0").expect("回环夹具");
        let port = listener.local_addr().expect("本地端口").port();
        let request_id = Some(uuid::Uuid::new_v4());
        let saved =
            Connections::create_with_request_id(&db, input(port), request_id).expect("保存");
        let id = saved.id;
        ACCOUNT
            .set(saved.credentials_ref.clone())
            .expect("注册唯一测试引用");
        let replay =
            Connections::create_with_request_id(&db, input(port), request_id).expect("幂等");
        assert_eq!(replay.id, id);
        assert_eq!(replay.credentials_ref, saved.credentials_ref);
        assert!(saved
            .credentials_ref
            .starts_with(&format!("database-{id}-")));
        assert_eq!(saved.driver, "consul-http");
        assert_eq!(saved.category, ResourceCategory::KeyValue);
        assert_eq!(saved.connection_mode, ConnectionMode::Native);
        assert_eq!(saved.tls_config, CONSUL_TLS);
        let expected = ResourceCapabilities {
            test_connection: true,
            list_objects: true,
            execute_read: true,
            ..Default::default()
        };
        assert_eq!(saved.capabilities, expected);
        assert_eq!(
            center::connection_capabilities(&db, id).expect("快照"),
            expected
        );
        let mut edit = input(port);
        edit.name = "new-name".into();
        let updated = Connections::update(&db, id, edit).expect("更新");
        assert_eq!(updated.credentials_ref, saved.credentials_ref);
        let page = center::list_connections(&db, Some(1), None).expect("列表");
        assert_eq!(page.items[0].name, "new-name");
        assert!(!serde_json::to_string(&page)
            .expect("连接投影")
            .contains(TOKEN));
        for bad in [
            json!({"limit":201}),
            json!({"cursor":500}),
            json!({"timeoutMs":99}),
            json!({"timeoutMs":30001}),
        ] {
            let mut req = bad;
            req["kind"] = json!("services");
            req["id"] = json!(id);
            assert_eq!(
                code(read(&db, request(req)).await.expect_err("越界")),
                "RESOURCE_INVALID_CONFIG"
            );
        }
        assert_eq!(ACCESSES.load(Ordering::SeqCst), 0);
        assert_eq!(
            code(Connections::test_saved(&db, id).await.expect_err("无凭据")),
            "RESOURCE_AUTH_REQUIRED"
        );
        PROVISIONED.store(true, Ordering::SeqCst);
        // 失败时不等待尚未发生的 accept，监听器由测试任务持有。
        let server = std::thread::spawn(move || serve(listener));
        let probe = Connections::test_saved(&db, id)
            .await
            .expect("测试健康接口");
        assert!(probe.ok && !probe.message.contains(TOKEN));
        let health = read(&db, request(json!({"kind":"health","id":id})))
            .await
            .expect("健康摘要");
        assert_eq!(
            serde_json::to_value(health).expect("投影"),
            json!({"kind":"health","passing":0,"warning":1,"critical":0})
        );
        for (cursor, name, next) in [(0, "alpha", Some(1)), (1, "zeta", None)] {
            let page = read(
                &db,
                request(json!({"kind":"services","id":id,"limit":1,"cursor":cursor})),
            )
            .await
            .expect("目录");
            let v = serde_json::to_value(page).expect("投影");
            assert_eq!(v["items"][0]["name"], name);
            assert_eq!(v["nextCursor"], json!(next));
            assert!(!v.to_string().contains(TOKEN));
        }
        for expected in [
            "RESOURCE_AUTH_REQUIRED",
            "RESOURCE_CONNECT_TIMEOUT",
            "RESOURCE_UNSUPPORTED",
        ] {
            let e = read(&db, request(json!({"kind":"services","id":id})))
                .await
                .expect_err("失败");
            assert!(!e.to_string().contains(TOKEN));
            assert_eq!(code(e), expected);
        }
        server.join().expect("回环夹具完成");
        let logs = db.get_audit_logs(20).expect("审计");
        assert_eq!(logs.len(), 8);
        assert!(logs.iter().any(|log| log.result == "ok services=1"));
        assert!(logs
            .iter()
            .any(|log| log.result == "RESOURCE_CONNECT_TIMEOUT"));
        let text = serde_json::to_string(&logs).expect("审计投影");
        for private in [
            TOKEN,
            "alpha",
            "tag-private",
            "new-name",
            "127.0.0.1",
            &saved.credentials_ref,
        ] {
            assert!(!text.contains(private));
        }
        assert_eq!(ACCESSES.load(Ordering::SeqCst), 8);
        assert!(Connections::delete(&db, id).expect("删除"));
        assert_eq!(ACCESSES.load(Ordering::SeqCst), 9);
        assert!(Connections::list(&db).expect("删除后").is_empty());
    }
}
