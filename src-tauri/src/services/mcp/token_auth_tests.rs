use super::*;
use crate::models::server_import::ImportServerRow;
use axum::http::{header::AUTHORIZATION, HeaderValue};
use rusqlite::Connection;
use std::cell::Cell;

fn fixture() -> (tempfile::TempDir, Database, Connection) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("synthetic.db");
    let db = Database::init(path.to_str().expect("path")).expect("db");
    let sql = Connection::open(path).expect("fixture connection");
    (dir, db, sql)
}

fn server(db: &Database, alias: &str, bastion: Option<i64>) -> i64 {
    db.add_server(
        alias,
        "192.0.2.1",
        22,
        "synthetic",
        "agent",
        "[]",
        "fixture",
        "readonly",
        "linux",
        "",
        false,
        false,
        bastion,
        "",
    )
    .expect("synthetic asset")
}

fn input(ids: &[i64]) -> McpTokenInput {
    serde_json::from_value(serde_json::json!({
        "name": "synthetic", "client": "codex", "serverIds": ids,
        "toolScope": "get_skill,system_info"
    }))
    .expect("IPC input")
}

fn all_ssh() -> McpTokenInput {
    serde_json::from_value(serde_json::json!({
        "name": "synthetic", "client": "codex", "allCurrentSsh": true,
        "toolScope": "readonly"
    }))
    .expect("IPC input")
}

fn headers(key: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut value = HeaderValue::from_str(&format!("Bearer {key}")).expect("synthetic header");
    value.set_sensitive(true);
    headers.insert(AUTHORIZATION, value);
    headers
}

fn issue(db: &Database, input: McpTokenInput) -> McpTokenCreated {
    create_token_with_keys(db, input, |_, _| Ok(()), |_| panic!("unexpected cleanup"))
        .expect("synthetic token")
}

fn auth(db: &Database, issued: &McpTokenCreated) -> Result<McpAuth, StatusCode> {
    authenticate_http_with_keys(db, &headers(&issued.secret), |id| {
        (id == issued.token.id).then(|| issued.secret.clone())
    })
}

#[test]
fn ipc_explicit_ids_and_current_all_capture_only_the_confirmed_ssh_snapshot() {
    let (_dir, db, sql) = fixture();
    let comma_alias = server(&db, "alpha,beta", None);
    let alias_piece = server(&db, "alpha", None);
    let wildcard_alias = server(&db, "*", None);
    let rdp = server(&db, "remote-desktop", None);
    sql.execute("UPDATE servers SET protocol = 'rdp' WHERE id = ?1", [rdp])
        .expect("rdp");

    let scoped = issue(&db, input(&[comma_alias, comma_alias]));
    let all = issue(&db, all_ssh());
    let later = server(&db, "later", None);

    let scoped_auth = auth(&db, &scoped).expect("explicit scope");
    assert_eq!(scoped_auth.authorized_asset_ids, [comma_alias]);
    assert_eq!(scoped_auth.display_server_scope, "alpha,beta");
    assert!(scoped_auth.server_scope.is_empty());
    assert!(scoped_auth.can_dispatch_http_tool("get_skill"));
    for tool in [
        "system_info",
        "list_servers",
        "request_approval",
        "deployment_plan",
        "get_task_status",
    ] {
        assert!(!scoped_auth.can_dispatch_http_tool(tool), "{tool}");
    }
    let ids = auth(&db, &all).expect("all snapshot").authorized_asset_ids;
    assert_eq!(ids, [comma_alias, alias_piece, wildcard_alias]);
    assert!(!ids.contains(&later));
    assert!(!ids.contains(&rdp));
}

#[test]
fn issuance_rejects_legacy_conflicts_invalid_assets_and_expiry_before_key_access() {
    let (_dir, db, sql) = fixture();
    let id = server(&db, "alpha", None);
    let rdp = server(&db, "desktop", None);
    sql.execute("UPDATE servers SET protocol = 'rdp' WHERE id = ?1", [rdp])
        .expect("rdp");
    let unresolved = server(&db, "unresolved", Some(999));

    let reject = |input| {
        assert!(matches!(
            create_token_with_keys(
                &db,
                input,
                |_, _| panic!("key write"),
                |_| panic!("cleanup")
            ),
            Err(AppError::InvalidInput(_))
        ));
    };
    for legacy in ["*", "alpha", "alpha,beta", "", " "] {
        let old_input = serde_json::from_value(serde_json::json!({
            "name": "old", "client": "custom", "serverScope": legacy, "toolScope": "readonly"
        }))
        .expect("old IPC field names still deserialize");
        reject(old_input);
    }
    reject(McpTokenInput {
        all_current_ssh: true,
        ..input(&[id])
    });
    reject(McpTokenInput {
        server_scope: Some("alpha".into()),
        ..input(&[id])
    });
    reject(McpTokenInput {
        expires_at: Some("2000-01-01 00:00:00".into()),
        ..input(&[id])
    });
    reject(McpTokenInput {
        expires_at: Some("invalid".into()),
        ..input(&[id])
    });
    for ids in [&[][..], &[id, 999], &[id, rdp], &[id, unresolved], &[0]] {
        reject(input(ids));
    }
    reject(all_ssh());
    assert!(db.get_all_mcp_tokens().expect("token list").is_empty());

    let empty = Database::init(":memory:").expect("db");
    assert!(create_token_with_keys(&empty, all_ssh(), |_, _| panic!("key write"), |_| {}).is_err());
}

#[test]
fn pending_issuance_is_invisible_to_auth_and_credential_failure_cascades_cleanup() {
    let (_dir, db, sql) = fixture();
    let asset = server(&db, "synthetic", None);
    let pending = Cell::new(None);
    let cleaned = Cell::new(None);
    let failed = create_token_with_keys(
        &db,
        input(&[asset]),
        |id, key| {
            pending.set(Some(id));
            assert_eq!(
                db.get_mcp_token(id).expect("load").expect("pending").status,
                "pending"
            );
            assert!(matches!(
                authenticate_http_with_keys(&db, &headers(key), |_| panic!("pending key read")),
                Err(StatusCode::UNAUTHORIZED)
            ));
            Err(AppError::Custom("synthetic vault failure".into()))
        },
        |id| cleaned.set(Some(id)),
    );
    assert!(failed.is_err());
    assert_eq!(pending.get(), cleaned.get());
    for table in [
        "mcp_tokens",
        "mcp_token_asset_scopes",
        "mcp_token_asset_grants",
    ] {
        let count: i64 = sql
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count grants");
        assert_eq!(count, 0, "{table}");
    }
    assert!(issue(&db, input(&[asset])).token.id > pending.get().expect("reserved ID"));
}

#[test]
fn activation_rejects_a_selection_that_changes_during_key_save() {
    let (_dir, db, _sql) = fixture();
    let a = server(&db, "first", None);
    let b = server(&db, "second", None);
    let cleaned = Cell::new(false);
    assert!(create_token_with_keys(
        &db,
        input(&[a, b]),
        |_, _| {
            db.delete_server(b)?;
            Ok(())
        },
        |_| cleaned.set(true)
    )
    .is_err());
    assert!(cleaned.get());
    assert!(db.get_all_mcp_tokens().expect("tokens").is_empty());
}

#[test]
fn revoked_pending_token_cannot_activate() {
    let (_dir, db, _sql) = fixture();
    let asset = server(&db, "first", None);
    let cleaned = Cell::new(None);
    assert!(create_token_with_keys(
        &db,
        input(&[asset]),
        |id, _| {
            assert!(db.revoke_mcp_token(id)?);
            Ok(())
        },
        |id| cleaned.set(Some(id)),
    )
    .is_err());
    let token = db
        .get_mcp_token(cleaned.get().expect("cleaned key"))
        .expect("load")
        .expect("revocation record");
    assert_eq!(token.status, "revoked");
    assert!(db
        .read_mcp_http_authorization(token.id)
        .expect("scope")
        .is_none());
}

#[test]
fn http_rejects_unusable_token_scope_and_credentials_with_a_stable_status() {
    for (label, mutation) in [
        ("missing token", "DELETE FROM mcp_tokens"),
        ("revoked", "UPDATE mcp_tokens SET status = 'revoked'"),
        ("revocation time", "UPDATE mcp_tokens SET revoked_at = '2000-01-01 00:00:00'"),
        ("unknown status", "UPDATE mcp_tokens SET status = 'unknown'"),
        ("expired", "UPDATE mcp_tokens SET expires_at = '2000-01-01 00:00:00'"),
        ("bad expiry", "UPDATE mcp_tokens SET expires_at = 'invalid'"),
        ("restore disabled", "UPDATE mcp_token_asset_scopes SET restore_disabled = 1"),
        ("missing source", "DELETE FROM mcp_token_asset_scopes"),
        ("unknown source", "PRAGMA ignore_check_constraints = ON; UPDATE mcp_token_asset_scopes SET source = 'unknown'"),
        ("empty proven scope", "DELETE FROM mcp_token_asset_grants"),
        ("mixed stale generation", "UPDATE mcp_asset_identities SET generation = generation + 1 WHERE server_id = 1"),
        ("rdp", "UPDATE servers SET protocol = 'rdp' WHERE id = 1"),
        ("unresolved route", "UPDATE servers SET bastion_id = 1000 WHERE id = 1"),
        ("empty tools", "UPDATE mcp_tokens SET tool_scope = ''"),
        ("unknown tool", "UPDATE mcp_tokens SET tool_scope = 'system_info,unknown'"),
        ("dynamic tools", "UPDATE mcp_tokens SET tool_scope = 'readonly'"),
    ] {
        let (_dir, db, sql) = fixture();
        let a = server(&db, "first", None);
        let b = server(&db, "second", None);
        let issued = issue(&db, input(&[a, b]));
        assert!(auth(&db, &issued).is_ok());
        sql.execute_batch(mutation).expect("mutate synthetic state");
        assert!(matches!(auth(&db, &issued), Err(StatusCode::UNAUTHORIZED)), "{label}");
    }

    let (_dir, db, sql) = fixture();
    let id = server(&db, "first", None);
    let issued = issue(&db, input(&[id]));
    let supplied = headers(&issued.secret);
    assert!(matches!(
        authenticate_http_with_keys(&db, &HeaderMap::new(), |_| panic!("missing bearer")),
        Err(StatusCode::UNAUTHORIZED)
    ));
    assert!(matches!(
        authenticate_http_with_keys(&db, &supplied, |_| None),
        Err(StatusCode::UNAUTHORIZED)
    ));
    assert!(matches!(
        authenticate_http_with_keys(&db, &supplied, |_| Some("different synthetic key".into())),
        Err(StatusCode::UNAUTHORIZED)
    ));
    sql.execute_batch("DROP TABLE mcp_token_asset_grants")
        .expect("inject DAO failure");
    assert!(matches!(
        auth(&db, &issued),
        Err(StatusCode::INTERNAL_SERVER_ERROR)
    ));
}

#[test]
fn http_rechecks_live_state_after_key_access_and_ignores_legacy_display_text() {
    let (_dir, db, sql) = fixture();
    let target = server(&db, "first", None);
    let issued = issue(&db, input(&[target]));
    sql.execute_batch(
        "UPDATE mcp_token_asset_scopes SET source = 'legacy_v17_snapshot';
         UPDATE mcp_tokens SET server_scope = '*';",
    )
    .expect("synthetic migration snapshot");
    let authorized = auth(&db, &issued).expect("authorized by historical ID");
    assert_eq!(authorized.authorized_asset_ids, [target]);
    assert_eq!(authorized.display_server_scope, "*");
    assert!(!authorized.can_dispatch_http_tool("list_servers"));
    assert!(matches!(
        authenticate_http_with_keys(&db, &headers(&issued.secret), |id| {
            assert!(db.revoke_mcp_token(id).expect("concurrent revoke"));
            Some(issued.secret.clone())
        }),
        Err(StatusCode::UNAUTHORIZED)
    ));
}

#[test]
fn import_asset_is_hidden_until_mocked_key_save_commits() {
    let (_dir, db, sql) = fixture();
    let existing = server(&db, "existing", None);
    let row = ImportServerRow {
        index: 0,
        alias: "imported".into(),
        hostname: "192.0.2.2".into(),
        port: 22,
        username: "synthetic".into(),
        group: String::new(),
        tags: vec![],
        os_type: "linux".into(),
        protocol: "ssh".into(),
        auth_type: "password".into(),
        has_password: true,
        error: None,
        warning: None,
    };
    sql.busy_timeout(Duration::ZERO).expect("no wait");
    let observe_pending = |id| {
        let count: i64 = sql
            .query_row("SELECT COUNT(*) FROM servers WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .expect("read independent WAL snapshot");
        assert_eq!(count, 0);
        let err = sql
            .execute_batch("BEGIN IMMEDIATE")
            .expect_err("signing write must wait");
        assert_eq!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
    };
    let cleaned = Cell::new(None);
    assert!(db
        .insert_imported_server_with_credential(
            &row,
            "password",
            "readonly",
            |id| {
                observe_pending(id);
                Err(AppError::Custom("synthetic key write failure".into()))
            },
            |id| cleaned.set(Some(id))
        )
        .is_err());
    let failed_scope = issue(&db, all_ssh());
    assert_eq!(
        auth(&db, &failed_scope)
            .expect("scope")
            .authorized_asset_ids,
        [existing]
    );

    let imported = db
        .insert_imported_server_with_credential(
            &row,
            "password",
            "readonly",
            |id| {
                observe_pending(id);
                Ok(())
            },
            |_| panic!("successful commit"),
        )
        .expect("publish import");
    assert!(imported > cleaned.get().expect("discarded import ID"));
    let after = issue(&db, all_ssh());
    assert_eq!(
        auth(&db, &after).expect("scope").authorized_asset_ids,
        [existing, imported]
    );
    assert_eq!(
        auth(&db, &failed_scope)
            .expect("previous scope")
            .authorized_asset_ids,
        [existing]
    );
}
