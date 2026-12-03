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

fn preview(db: &Database, input: &McpTokenInput) -> McpTokenScopePreview {
    McpService::preview_token_scope(
        db,
        McpTokenScopeInput {
            server_ids: input.server_ids.clone(),
            all_current_ssh: input.all_current_ssh,
        },
    )
    .expect("synthetic scope preview")
}

fn confirm(db: &Database, mut input: McpTokenInput) -> McpTokenInput {
    input.scope_confirmation = Some(preview(db, &input).scope_confirmation);
    input
}

fn issue_confirmed(db: &Database, input: McpTokenInput) -> McpTokenCreated {
    create_token_with_keys(db, input, |_, _| Ok(()), |_| panic!("unexpected cleanup"))
        .expect("synthetic token")
}

fn issue(db: &Database, input: McpTokenInput) -> McpTokenCreated {
    issue_confirmed(db, confirm(db, input))
}

fn auth(db: &Database, issued: &McpTokenCreated) -> Result<McpAuth, StatusCode> {
    authenticate_http_with_keys(db, &headers(&issued.secret), |id| {
        (id == issued.token.id).then(|| issued.secret.clone())
    })
}

fn assert_scope_changed(db: &Database, request: McpTokenInput) {
    let before = db.get_all_mcp_tokens().expect("token list").len();
    let result = create_token_with_keys(
        db,
        request,
        |_, _| panic!("unexpected key write"),
        |_| panic!("unexpected cleanup"),
    );
    assert!(matches!(result, Err(AppError::InvalidInput(ref text)) if text.contains("请重新核对")));
    assert_eq!(db.get_all_mcp_tokens().expect("token list").len(), before);
}

#[test]
fn scope_confirmation_checks_current_members_and_accepts_reordered_ids() {
    let (_dir, db, _sql) = fixture();
    let a = server(&db, "fixture,a", None);
    let before_add = confirm(&db, all_ssh());
    let b = server(&db, "*", None);
    assert_scope_changed(&db, before_add);
    let before_remove = confirm(&db, all_ssh());
    let before_selected_remove = confirm(&db, input(&[a, b]));
    db.delete_server(b).expect("remove synthetic member");
    assert_scope_changed(&db, before_remove);
    assert_scope_changed(&db, before_selected_remove);
    let c = server(&db, "replacement", None);
    let issued = issue(&db, all_ssh());
    assert_eq!(
        auth(&db, &issued)
            .expect("current all")
            .authorized_asset_ids,
        [a, c]
    );

    let ordered = preview(&db, &input(&[a, c]));
    assert_eq!(
        serde_json::to_value(&ordered.servers[0]).expect("DTO"),
        serde_json::json!({
            "id": a, "alias": "fixture,a", "hostname": "192.0.2.1", "port": 22, "username": "synthetic"
        })
    );
    let mut reordered = input(&[c, a, c]);
    reordered.scope_confirmation = Some(ordered.scope_confirmation);
    let issued = issue_confirmed(&db, reordered);
    assert_eq!(
        auth(&db, &issued).expect("selected").authorized_asset_ids,
        [a, c]
    );
}

#[test]
fn scope_confirmation_checks_same_id_and_transitive_bastion_without_generations() {
    let (_dir, db, sql) = fixture();
    let outer = server(&db, "outer", None);
    let alternative = server(&db, "alternative", None);
    let inner = server(&db, "inner", Some(outer));
    let target = server(&db, "target", Some(inner));
    let confirmed = confirm(&db, input(&[target]));
    let count: i64 = sql
        .query_row("SELECT COUNT(*) FROM mcp_asset_identities", [], |r| {
            r.get(0)
        })
        .expect("identity rows");
    assert_eq!(count, 0, "preview does not start granting");

    // 保持秒级时间戳和目标展示不变，只修改一层上游跳板的连接身份。
    sql.execute(
        "UPDATE servers SET ai_username = 'changed' WHERE id = ?1",
        [outer],
    )
    .expect("edit bastion identity");
    assert_scope_changed(&db, confirmed);
    let confirmed = confirm(&db, input(&[target]));
    sql.execute(
        "UPDATE servers SET bastion_id = ?1 WHERE id = ?2",
        [alternative, inner],
    )
    .expect("edit indirect dependency");
    assert_scope_changed(&db, confirmed);
    let confirmed = confirm(&db, input(&[target]));
    sql.execute(
        "UPDATE servers SET hostname = 'new-fixture.invalid' WHERE id = ?1",
        [target],
    )
    .expect("edit same ID");
    assert_scope_changed(&db, confirmed);
    let issued = issue(&db, input(&[target]));
    assert_eq!(
        auth(&db, &issued)
            .expect("reconfirmed")
            .authorized_asset_ids,
        [target]
    );
    let confirmed = confirm(&db, input(&[target]));
    sql.execute(
        "UPDATE mcp_asset_identities SET generation = generation + 1 WHERE server_id = ?1",
        [target],
    )
    .expect("change generation");
    assert_scope_changed(&db, confirmed);
}

#[test]
fn scope_confirmation_is_required_and_pending_write_rolls_back_completely() {
    let (_dir, db, sql) = fixture();
    let first = server(&db, "first", None);
    let second = server(&db, "second", None);
    let reject = |input| {
        create_token_with_keys(
            &db,
            input,
            |_, _| panic!("unexpected key write"),
            |_| panic!("unexpected cleanup"),
        )
    };
    assert!(
        matches!(reject(input(&[first])), Err(AppError::InvalidInput(ref text)) if text.contains("请先核对"))
    );
    let confirmed = confirm(&db, input(&[first, second]));
    sql.execute_batch(&format!(
        "CREATE TRIGGER fail_grant BEFORE INSERT ON mcp_token_asset_grants
         WHEN NEW.server_id = {second} BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;"
    ))
    .expect("inject synthetic write failure");
    assert!(matches!(reject(confirmed), Err(AppError::Database(_))));
    for table in [
        "mcp_tokens",
        "mcp_token_asset_scopes",
        "mcp_token_asset_grants",
        "mcp_asset_identities",
    ] {
        let count: i64 = sql
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .expect("rolled-back table");
        assert_eq!(count, 0, "{table}");
    }
    let sequence: i64 = sql
        .query_row(
            "SELECT COUNT(*) FROM sqlite_sequence WHERE name = 'mcp_tokens'",
            [],
            |r| r.get(0),
        )
        .expect("rolled-back sequence");
    assert_eq!(sequence, 0);
    sql.execute_batch("DROP TRIGGER fail_grant;")
        .expect("remove synthetic failure");
    let issued = issue(&db, input(&[first, second]));
    assert_eq!(
        auth(&db, &issued).expect("retry").authorized_asset_ids,
        [first, second]
    );
}

#[test]
fn scope_confirmation_is_invalid_after_restoring_even_identical_assets() {
    let (_dir, db, _sql) = fixture();
    let target = server(&db, "target", None);
    let before = confirm(&db, input(&[target]));
    let backup = db.export_snapshot().expect("synthetic backup");
    db.restore_snapshot(&backup)
        .expect("restore identical assets");
    assert_scope_changed(&db, before);
    let issued = issue(&db, input(&[target]));
    assert_eq!(
        auth(&db, &issued)
            .expect("post-restore reissue")
            .authorized_asset_ids,
        [target]
    );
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
        ..confirm(&db, input(&[id]))
    });
    reject(McpTokenInput {
        expires_at: Some("invalid".into()),
        ..confirm(&db, input(&[id]))
    });
    for ids in [&[][..], &[id, 999], &[id, rdp], &[id, unresolved], &[0]] {
        let mut request = confirm(&db, input(&[id]));
        request.server_ids = Some(ids.to_vec());
        reject(request);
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
        confirm(&db, input(&[asset])),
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
        confirm(&db, input(&[a, b])),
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
        confirm(&db, input(&[asset])),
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

#[test]
fn restore_disables_snapshot_tokens_and_keeps_their_audit_links() {
    let (_dir, db, sql) = fixture();
    let asset = server(&db, "snapshot-asset", None);
    let active = issue(&db, input(&[asset]));
    let expired = issue(&db, input(&[asset]));
    let revoked = issue(&db, input(&[asset]));
    sql.execute(
        "UPDATE mcp_tokens SET expires_at = '2000-01-01 00:00:00' WHERE id = ?1",
        [expired.token.id],
    )
    .expect("expire synthetic token");
    assert!(db.revoke_mcp_token(revoked.token.id).expect("revoke"));
    let revoked_at = db
        .get_mcp_token(revoked.token.id)
        .expect("read")
        .expect("revocation record")
        .revoked_at;
    sql.execute(
        "INSERT INTO mcp_operation_tasks
         (id, token_id, source_client, idempotency_key, request_sha256, summary, status,
          created_at, updated_at, expires_at)
         VALUES ('snapshot-task', ?1, 'codex', 'fixture', 'fixture', 'fixture', 'queued', 1, 1, 100)",
        [active.token.id],
    )
    .expect("task");
    sql.execute(
        "INSERT INTO ai_approvals
         (id, server_id, server_alias, action, command, requested_at, expires_at)
         VALUES (1, ?1, 'snapshot-asset', 'fixture', 'fixture', 1, 100)",
        [asset],
    )
    .expect("approval");
    sql.execute(
        "INSERT INTO mcp_approval_bindings (approval_id, task_id, token_id, source_client, created_at)
         VALUES (1, 'snapshot-task', ?1, 'codex', 1)",
        [active.token.id],
    )
    .expect("binding");
    sql.execute(
        "INSERT INTO audit_logs (server_alias, command) VALUES ('snapshot-asset', 'fixture-audit')",
        [],
    )
    .expect("audit");
    db.set_config("restore-fixture", "snapshot")
        .expect("config");
    let snapshot = db.export_snapshot().expect("snapshot");

    // 凭据读取开始时令牌仍有效。恢复提交之后，当前授权复核必须拒绝这次请求。
    assert!(auth(&db, &active).is_ok());
    db.set_config("restore-fixture", "live").expect("config");
    let loaded = Cell::new(false);
    let result = authenticate_http_with_keys(&db, &headers(&active.secret), |id| {
        assert_eq!(id, active.token.id);
        db.restore_snapshot(&snapshot)
            .expect("restore during mock lookup");
        loaded.set(true);
        Some(active.secret.clone())
    });
    assert!(loaded.get());
    assert!(matches!(result, Err(StatusCode::UNAUTHORIZED)));

    for snapshot_again in [&snapshot, &db.export_snapshot().expect("disabled snapshot")] {
        db.restore_snapshot(snapshot_again).expect("repeat restore");
        for token in [&active, &expired, &revoked] {
            assert!(matches!(auth(&db, token), Err(StatusCode::UNAUTHORIZED)));
            assert!(db
                .read_mcp_asset_scope(token.token.id)
                .expect("scope")
                .is_none());
        }
    }
    let mut expected = serde_json::to_value(&active.token).expect("metadata");
    expected["status"] = serde_json::json!("restored_disabled");
    let restored = db
        .get_mcp_token(active.token.id)
        .expect("read")
        .expect("restored");
    assert_eq!(serde_json::to_value(restored).expect("metadata"), expected);
    let expired = db
        .get_mcp_token(expired.token.id)
        .expect("read")
        .expect("expired");
    assert_eq!(expired.expires_at.as_deref(), Some("2000-01-01 00:00:00"));
    assert_eq!(expired.status, "restored_disabled");
    let revoked = db
        .get_mcp_token(revoked.token.id)
        .expect("read")
        .expect("revoked");
    assert_eq!(revoked.status, "revoked");
    assert_eq!(revoked.revoked_at, revoked_at);
    assert_eq!(
        db.get_config("restore-fixture").expect("config").as_deref(),
        Some("snapshot")
    );

    let links: (i64, i64, String, i64, i64, String) = sql
        .query_row(
            "SELECT task.token_id, approval.id, scope.source, scope.restore_disabled,
                    grant_row.asset_generation, audit.command
             FROM mcp_approval_bindings AS binding
             JOIN mcp_tokens AS token ON token.id = binding.token_id
             JOIN mcp_operation_tasks AS task ON task.id = binding.task_id AND task.token_id = token.id
             JOIN ai_approvals AS approval ON approval.id = binding.approval_id
             JOIN mcp_token_asset_scopes AS scope ON scope.token_id = token.id
             JOIN mcp_token_asset_grants AS grant_row ON grant_row.token_id = token.id
             JOIN audit_logs AS audit ON audit.server_alias = approval.server_alias
             WHERE grant_row.server_id = ?1",
            [asset],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .expect("restored task, approval, scope, grant and audit");
    assert_eq!(
        links,
        (
            active.token.id,
            1,
            "confirmed".into(),
            1,
            1,
            "fixture-audit".into()
        )
    );
    let (disabled, violations): (i64, i64) = sql
        .query_row(
            "SELECT (SELECT count(*) FROM mcp_token_asset_scopes WHERE restore_disabled = 1),
                    (SELECT count(*) FROM pragma_foreign_key_check)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("restored disabled records and foreign keys");
    assert_eq!((disabled, violations), (3, 0));
}

#[test]
fn restore_cancels_pending_issuance_and_keeps_post_restore_credentials_disjoint() {
    let (_dir, db, sql) = fixture();
    let asset = server(&db, "snapshot-asset", None);
    let older = db.export_snapshot().expect("snapshot before any issuance");
    let keys = std::cell::RefCell::new(std::collections::BTreeMap::new());
    let pending = std::cell::RefCell::new(None);
    let replacement = std::cell::RefCell::new(None);
    let cleanup = Cell::new(None);
    let failure = create_token_with_keys(
        &db,
        confirm(&db, input(&[asset])),
        |id, key| {
            keys.borrow_mut().insert(id, key.to_owned());
            pending.replace(Some((id, key.to_owned())));
            let pending_snapshot = db.export_snapshot()?;
            db.restore_snapshot(&pending_snapshot)?;
            let token = db.get_mcp_token(id)?.expect("restored pending metadata");
            assert_eq!(token.status, "restored_disabled");
            let disabled: i64 = sql.query_row(
                "SELECT restore_disabled FROM mcp_token_asset_scopes WHERE token_id = ?1",
                [id],
                |row| row.get(0),
            )?;
            assert_eq!(disabled, 1);
            db.restore_snapshot(&older)?;
            assert!(db.get_mcp_token(id)?.is_none());
            let new_token = create_token_with_keys(
                &db,
                confirm(&db, input(&[asset])),
                |new_id, new_key| {
                    assert!(keys
                        .borrow_mut()
                        .insert(new_id, new_key.to_owned())
                        .is_none());
                    Ok(())
                },
                |_| panic!("unexpected replacement cleanup"),
            )?;
            replacement.replace(Some(new_token));
            Ok(())
        },
        // 模拟凭据删除失败，旧槽仍保留原密钥。
        |id| cleanup.set(Some(id)),
    );
    assert!(failure.is_err());
    let (old_id, old_key) = pending.into_inner().expect("reserved token");
    let replacement = replacement.into_inner().expect("replacement");
    assert_eq!(cleanup.get(), Some(old_id));
    assert!(replacement.token.id > old_id);
    let authenticate =
        |key| authenticate_http_with_keys(&db, &headers(key), |id| keys.borrow().get(&id).cloned());
    assert!(authenticate(&replacement.secret).is_ok());
    assert!(matches!(
        authenticate(&old_key),
        Err(StatusCode::UNAUTHORIZED)
    ));

    // 第二次恢复删除新令牌行后，也不能回收其凭据槽。
    db.restore_snapshot(&older).expect("second restore");
    assert!(matches!(
        authenticate(&replacement.secret),
        Err(StatusCode::UNAUTHORIZED)
    ));
    assert!(issue(&db, input(&[asset])).token.id > replacement.token.id);
}

#[test]
fn restore_rolls_back_workspace_and_authorization_when_token_invalidation_fails() {
    let (_source_dir, source, _source_sql) = fixture();
    let backup_asset = server(&source, "snapshot-asset", None);
    let backup_token = issue(&source, input(&[backup_asset]));
    source
        .set_config("restore-fixture", "snapshot")
        .expect("config");
    let snapshot = source.export_snapshot().expect("snapshot");

    let (_dir, db, sql) = fixture();
    let asset = server(&db, "live-asset", None);
    let live = issue(&db, input(&[asset]));
    let removed = issue(&db, input(&[asset]));
    sql.execute("DELETE FROM mcp_tokens WHERE id = ?1", [removed.token.id])
        .expect("delete unused fixture token");
    db.set_config("restore-fixture", "live").expect("config");
    sql.execute_batch(
        "CREATE TRIGGER fixture_stop_restore BEFORE UPDATE OF status ON mcp_tokens
         WHEN NEW.status = 'restored_disabled'
           AND (SELECT value FROM app_config WHERE key = 'restore-fixture') = 'snapshot'
           AND (SELECT restore_disabled FROM mcp_token_asset_scopes WHERE token_id = NEW.id) = 1
         BEGIN SELECT RAISE(ABORT, 'fixture stop after snapshot copy'); END;",
    )
    .expect("inject late write failure");

    let error = db
        .restore_snapshot(&snapshot)
        .expect_err("restore must roll back");
    assert!(error
        .to_string()
        .contains("fixture stop after snapshot copy"));
    assert_eq!(
        db.get_config("restore-fixture").expect("config").as_deref(),
        Some("live")
    );
    let auth_live = auth(&db, &live).expect("original authorization");
    assert_eq!(auth_live.authorized_asset_ids, [asset]);
    assert_eq!(auth_live.display_server_scope, "live-asset");
    assert!(matches!(
        auth(&db, &backup_token),
        Err(StatusCode::UNAUTHORIZED)
    ));
    let sequence: i64 = sql
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'mcp_tokens'",
            [],
            |row| row.get(0),
        )
        .expect("live sequence");
    assert_eq!(sequence, removed.token.id);

    sql.execute_batch("DROP TRIGGER fixture_stop_restore")
        .expect("remove fault");
    db.restore_snapshot(&snapshot).expect("retry restore");
    assert_eq!(
        db.get_config("restore-fixture").expect("config").as_deref(),
        Some("snapshot")
    );
    assert!(matches!(
        auth(&db, &backup_token),
        Err(StatusCode::UNAUTHORIZED)
    ));
    assert!(issue(&db, input(&[backup_asset])).token.id > removed.token.id);
}
