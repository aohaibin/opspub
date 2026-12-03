use super::*;
use rusqlite::OptionalExtension;

fn insert_asset(conn: &Connection, alias: &str, protocol: &str) -> i64 {
    if get_version(conn).expect("schema version") == SCHEMA_VERSION {
        conn.execute(
            "INSERT INTO servers (alias, hostname, protocol, asset_instance_id)
             VALUES (?1, 'asset.invalid', ?2, ?3)",
            rusqlite::params![alias, protocol, new_asset_instance_id()],
        )
    } else {
        conn.execute(
            "INSERT INTO servers (alias, hostname, protocol) VALUES (?1, 'asset.invalid', ?2)",
            [alias, protocol],
        )
    }
    .expect("insert synthetic asset");
    conn.last_insert_rowid()
}

fn insert_legacy_record(conn: &Connection, scope: &str, tools: &str) -> i64 {
    conn.execute(
        "INSERT INTO mcp_tokens (name, client, server_scope, tool_scope, token_hint)
         VALUES ('synthetic', 'fixture', ?1, ?2, 'fixture-only')",
        [scope, tools],
    )
    .expect("insert synthetic metadata");
    conn.last_insert_rowid()
}

fn scope_source(conn: &Connection, token_id: i64) -> Option<String> {
    conn.query_row(
        "SELECT source FROM mcp_token_asset_scopes WHERE token_id = ?1",
        [token_id],
        |row| row.get(0),
    )
    .optional()
    .expect("read source")
}

fn grants(conn: &Connection, token_id: i64) -> Vec<(i64, i64)> {
    conn.prepare(
        "SELECT server_id, asset_generation FROM mcp_token_asset_grants
         WHERE token_id = ?1 ORDER BY server_id",
    )
    .expect("prepare grant query")
    .query_map([token_id], |row| Ok((row.get(0)?, row.get(1)?)))
    .expect("query grants")
    .collect::<rusqlite::Result<_>>()
    .expect("read grants")
}

fn legacy_text(conn: &Connection, token_id: i64) -> (String, String) {
    conn.query_row(
        "SELECT server_scope, tool_scope FROM mcp_tokens WHERE id = ?1",
        [token_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .expect("read legacy text")
}

fn assert_integrity(conn: &Connection) {
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("integrity check");
    let violations: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .expect("foreign key check");
    assert_eq!(integrity, "ok");
    assert_eq!(violations, 0);
}

#[test]
fn v17_snapshot_uses_exact_ssh_ids_and_keeps_legacy_tools() {
    let conn = Connection::open_in_memory().expect("open fixture");
    build_v17_fixture(&conn).expect("build real v17 schema");
    let normal = insert_asset(&conn, "ordinary", "ssh");
    let comma = insert_asset(&conn, "alpha,beta", "ssh");
    let star = insert_asset(&conn, "*", "ssh");
    let sentinel = insert_asset(&conn, "__no_servers_at_migration__", "ssh");
    insert_asset(&conn, "remote-desktop", "rdp");
    let wildcard = insert_legacy_record(&conn, "*", "readonly");
    let explicit = insert_legacy_record(&conn, "ordinary", "system_info");
    let ambiguous = insert_legacy_record(&conn, "alpha,beta", "*");

    migrate(&conn).expect("upgrade v17");
    assert_eq!(get_version(&conn).expect("version"), SCHEMA_VERSION);
    let expected = vec![(normal, 1), (comma, 1), (star, 1), (sentinel, 1)];
    assert_eq!(grants(&conn, wildcard), expected);
    assert_eq!(
        scope_source(&conn, wildcard).as_deref(),
        Some("legacy_v17_snapshot")
    );
    let frozen_tools = "disk_usage,list_servers,port_check,service_status,system_info,tail_log";
    assert_eq!(legacy_text(&conn, wildcard).1, frozen_tools);
    assert_eq!(
        legacy_text(&conn, explicit),
        ("ordinary".into(), "system_info".into())
    );
    assert_eq!(
        legacy_text(&conn, ambiguous),
        ("alpha,beta".into(), frozen_tools.into())
    );
    for token_id in [explicit, ambiguous] {
        assert_eq!(scope_source(&conn, token_id), None);
        assert!(grants(&conn, token_id).is_empty());
    }
    assert_integrity(&conn);
    println!("v17 -> current: exact SSH ID/generation pairs {expected:?}, one RDP excluded, two explicit scopes unverified");
}

#[test]
fn v17_empty_snapshot_stays_distinct_after_assets_are_added() {
    let conn = Connection::open_in_memory().expect("open fixture");
    build_v17_fixture(&conn).expect("build real v17 schema");
    insert_asset(&conn, "remote-desktop", "rdp");
    let wildcard = insert_legacy_record(&conn, "*", "*");
    let explicit = insert_legacy_record(&conn, "__no_servers_at_migration__", "system_info");
    migrate_v17_to_v18(&conn).expect("capture empty snapshot");
    assert_eq!(get_version(&conn).expect("version"), 18);
    insert_asset(&conn, "__no_servers_at_migration__", "ssh");

    migrate_v17_to_v18(&conn).expect("ignore stale v17 transition");
    migrate(&conn).expect("upgrade to latest");
    migrate(&conn).expect("rerun latest");
    assert_eq!(
        scope_source(&conn, wildcard).as_deref(),
        Some("legacy_v17_snapshot")
    );
    assert_eq!(scope_source(&conn, explicit), None);
    assert_eq!(
        legacy_text(&conn, wildcard).0,
        legacy_text(&conn, explicit).0
    );
    assert!(grants(&conn, wildcard).is_empty());
    assert!(grants(&conn, explicit).is_empty());
    println!("empty snapshot and unverified text: same displayed text, distinct source, 0 grants after add and rerun");
}

fn build_intermediate(conn: &Connection, version: i32, capture: bool) -> i64 {
    build_v17_fixture(conn).expect("build real v17 schema");
    insert_asset(conn, "original,ssh", "ssh");
    let id = insert_legacy_record(conn, "*", "readonly");
    if capture {
        migrate_v17_to_v18(conn).expect("capture on v17");
    } else {
        migrate_original_v17_to_v18_fixture(conn).expect("use original v18 text-only schema");
    }
    let later: [fn(&Connection) -> Result<(), AppError>; 7] = [
        migrate_v18_to_v19,
        migrate_v19_to_v20,
        migrate_v20_to_v21,
        migrate_v21_to_v22,
        migrate_v22_to_v23,
        migrate_v23_to_v24,
        migrate_v24_to_v25,
    ];
    for migrate in later.iter().take((version - 18) as usize) {
        migrate(conn).expect("advance historical schema");
    }
    assert_eq!(get_version(conn).expect("version"), version);
    id
}

#[test]
fn reopens_every_intermediate_version_with_and_without_proof() {
    let dir = tempfile::tempdir().expect("create isolated fixture directory");
    for version in 18..=25 {
        for capture in [false, true] {
            let path = dir.path().join(format!("v{version}-{capture}.sqlite"));
            let conn = Connection::open(&path).expect("create historical database");
            conn.pragma_update(None, "journal_mode", "WAL")
                .expect("use WAL");
            let id = build_intermediate(&conn, version, capture);
            let text_before = legacy_text(&conn, id);
            conn.execute(
                "INSERT INTO audit_logs (server_alias, command) VALUES ('original,ssh', 'fixture-event')",
                [],
            )
            .expect("insert synthetic audit event");
            if version >= 22 {
                conn.execute_batch(
                    "INSERT INTO mcp_operation_tasks
                     (id, token_id, source_client, idempotency_key, request_sha256, summary, status,
                      created_at, updated_at, expires_at)
                     VALUES ('fixture-task', 1, 'fixture', 'fixture-key', 'fixture-hash', 'fixture',
                             'queued', 1, 1, 100);
                     INSERT INTO ai_approvals
                        (id, server_id, server_alias, action, command, requested_at, expires_at)
                     VALUES (1, 1, 'original,ssh', 'fixture', 'fixture-event', 1, 100);
                     INSERT INTO mcp_approval_bindings (approval_id, task_id, token_id, source_client, created_at)
                     VALUES (1, 'fixture-task', 1, 'fixture', 1);",
                )
                .expect("insert synthetic operation and approval relationship");
            }
            drop(conn);

            let conn = Connection::open(&path).expect("reopen historical database");
            insert_asset(&conn, "added-after-capture", "ssh");
            migrate(&conn).expect("finish upgrade");
            drop(conn);
            let conn = Connection::open(path).expect("reopen upgraded database");
            migrate(&conn).expect("rerun migration");
            assert_eq!(get_version(&conn).expect("version"), SCHEMA_VERSION);
            assert_eq!(legacy_text(&conn, id), text_before);
            let (expected_source, expected_grants) = if capture {
                (Some("legacy_v17_snapshot"), vec![(1, 1)])
            } else {
                (None, vec![])
            };
            assert_eq!(scope_source(&conn, id).as_deref(), expected_source);
            assert_eq!(grants(&conn, id), expected_grants);
            let audit: String = conn
                .query_row("SELECT command FROM audit_logs", [], |row| row.get(0))
                .expect("read preserved audit");
            assert_eq!(audit, "fixture-event");
            if version >= 22 {
                let binding: (i64, i64, String, String) = conn.query_row(
                    "SELECT approval.id, task.token_id, task.status, binding.source_client
                     FROM mcp_approval_bindings AS binding
                     JOIN ai_approvals AS approval ON approval.id = binding.approval_id
                     JOIN mcp_operation_tasks AS task ON task.id = binding.task_id
                     JOIN mcp_tokens AS token ON token.id = binding.token_id AND token.id = task.token_id",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                ).expect("read preserved approval binding");
                assert_eq!(binding, (1, id, "queued".into(), "fixture".into()));
            }
            assert_integrity(&conn);
        }
    }
    println!("16 WAL fixtures v18-v25: verified snapshots retain 1 grant, text-only records retain 0, audit and seeded approval/task links intact");
}

#[test]
fn v17_failure_rolls_back_schema_text_and_snapshot_before_retry() {
    let conn = Connection::open_in_memory().expect("open fixture");
    build_v17_fixture(&conn).expect("build real v17 schema");
    let id = insert_legacy_record(&conn, "*", "readonly");
    let server = insert_asset(&conn, "original", "ssh");
    conn.execute_batch(
        "CREATE TEMP TRIGGER stop_tool_freeze BEFORE UPDATE OF tool_scope ON mcp_tokens
         BEGIN SELECT RAISE(ABORT, 'synthetic migration failure'); END;",
    )
    .expect("inject failure after capture and text update");

    let error = migrate(&conn).expect_err("injected failure");
    assert!(error.to_string().contains("synthetic migration failure"));
    assert!(conn.is_autocommit());
    assert_eq!(get_version(&conn).expect("version"), 17);
    assert_eq!(legacy_text(&conn, id), ("*".into(), "readonly".into()));
    assert!(conn
        .prepare("SELECT * FROM mcp_token_asset_scopes")
        .is_err());
    assert!(conn
        .prepare("SELECT * FROM mcp_token_asset_grants")
        .is_err());
    assert!(conn.prepare("SELECT * FROM mcp_asset_identities").is_err());
    conn.execute_batch("DROP TRIGGER stop_tool_freeze")
        .expect("remove fault");
    migrate(&conn).expect("retry");
    insert_asset(&conn, "after-commit", "ssh");
    migrate(&conn).expect("rerun");
    assert_eq!(get_version(&conn).expect("version"), SCHEMA_VERSION);
    assert_eq!(grants(&conn, id), vec![(server, 1)]);
    println!("v17 injected failure: v17, original text, 0 new tables; retry/rerun: current, 1 grant");
}

#[test]
fn v26_failure_rolls_back_ddl_and_never_infers_legacy_grants() {
    let conn = Connection::open_in_memory().expect("open fixture");
    let id = build_intermediate(&conn, 25, false);
    conn.execute_batch("CREATE TABLE idx_mcp_token_asset_grants_server (fixture INTEGER);")
        .expect("inject an index name collision");
    assert!(migrate(&conn).is_err());
    assert!(conn.is_autocommit());
    assert_eq!(get_version(&conn).expect("version"), 25);
    assert!(conn
        .prepare("SELECT * FROM mcp_token_asset_grants")
        .is_err());
    assert!(conn
        .prepare("SELECT * FROM mcp_token_asset_scopes")
        .is_err());
    assert!(conn.prepare("SELECT * FROM mcp_asset_identities").is_err());
    conn.execute_batch("DROP TABLE idx_mcp_token_asset_grants_server")
        .expect("remove fault");
    migrate(&conn).expect("retry");
    migrate_v25_to_v26(&conn).expect("ignore stale v25 transition");
    assert_eq!(get_version(&conn).expect("version"), SCHEMA_VERSION);
    assert_eq!(scope_source(&conn, id), None);
    assert!(grants(&conn, id).is_empty());
    assert_integrity(&conn);
    println!(
        "v26 injected DDL failure: v25 and 0 new tables; retry/rerun: current and 0 inferred grants"
    );
}

fn assert_v25_validation_failed(conn: &Connection, expected_error: &str, legacy_id: i64) {
    let schema_before = mcp_asset_scope_schema(conn).expect("read original schema");
    let text_before = legacy_text(conn, legacy_id);
    let error = migrate(conn).expect_err("reject incompatible intermediate snapshot");
    assert!(error.to_string().contains(expected_error), "{error}");
    assert!(conn.is_autocommit());
    assert_eq!(get_version(conn).expect("version"), 25);
    assert_eq!(
        mcp_asset_scope_schema(conn).expect("read schema after failure"),
        schema_before
    );
    assert_eq!(legacy_text(conn, legacy_id), text_before);
}

#[test]
fn v26_rejects_partial_snapshot_and_retains_available_records() {
    let conn = Connection::open_in_memory().expect("open fixture");
    let id = build_intermediate(&conn, 25, true);
    conn.execute_batch("DROP TABLE mcp_token_asset_grants")
        .expect("prepare partial snapshot");

    assert_v25_validation_failed(&conn, "结构与迁移定义不符", id);
    assert_eq!(
        scope_source(&conn, id).as_deref(),
        Some("legacy_v17_snapshot")
    );
    let identity: (i64, i64) = conn
        .query_row(
            "SELECT server_id, generation FROM mcp_asset_identities",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read preserved identity");
    assert_eq!(identity, (1, 1));
    println!("partial snapshot: v25 and existing source, identity, and legacy text retained");
}

#[test]
fn v26_rejects_same_named_tables_with_incompatible_definitions() {
    for (original, change) in [
        ("generation INTEGER NOT NULL", "generation TEXT NOT NULL"),
        ("CHECK (restore_disabled IN (0, 1))", ""),
        (
            "PRIMARY KEY (token_id, server_id)",
            "PRIMARY KEY (token_id)",
        ),
        (
            "REFERENCES servers(id) ON DELETE CASCADE",
            "REFERENCES servers(id)",
        ),
        (
            "ON mcp_token_asset_grants(server_id)",
            "ON mcp_token_asset_grants(token_id)",
        ),
    ] {
        let conn = Connection::open_in_memory().expect("open fixture");
        let id = build_intermediate(&conn, 25, false);
        assert!(MCP_ASSET_SCOPE_SCHEMA.contains(original));
        conn.execute_batch(&MCP_ASSET_SCOPE_SCHEMA.replacen(original, change, 1))
            .expect("prepare incompatible snapshot");
        assert_v25_validation_failed(&conn, "结构与迁移定义不符", id);
        assert_eq!(scope_source(&conn, id), None);
        assert!(grants(&conn, id).is_empty());
    }
    println!(
        "five same-name mismatches rejected: column type, CHECK, primary key, foreign key, index"
    );
}

#[test]
fn v26_rejects_existing_orphans_in_all_authorization_relationships() {
    for (remove_parent, child) in [
        ("DELETE FROM servers", "mcp_asset_identities"),
        (
            "DELETE FROM mcp_tokens WHERE id = 1",
            "mcp_token_asset_scopes",
        ),
        ("DELETE FROM mcp_asset_identities", "mcp_token_asset_grants"),
        (
            "DELETE FROM mcp_token_asset_scopes",
            "mcp_token_asset_grants",
        ),
    ] {
        let conn = Connection::open_in_memory().expect("open fixture");
        build_intermediate(&conn, 25, true);
        let unrelated = insert_legacy_record(&conn, "preserve", "system_info");
        conn.pragma_update(None, "foreign_keys", false)
            .expect("prepare orphan fixture");
        conn.execute_batch(remove_parent)
            .expect("remove fixture parent");
        conn.pragma_update(None, "foreign_keys", true)
            .expect("restore normal foreign key enforcement");

        assert_v25_validation_failed(&conn, &format!("外键校验失败（{child}）"), unrelated);
        assert_eq!(grants(&conn, 1), vec![(1, 1)]);
        let remaining: i64 = conn
            .query_row(
                "SELECT count(*) FROM pragma_foreign_key_check(?1, 'main')",
                [child],
                |row| row.get(0),
            )
            .expect("count preserved orphan");
        assert_eq!(remaining, 1);
    }
    println!("four orphaned relationships rejected: v25 and original data retained");
}

#[test]
fn confirmed_storage_keeps_generation_and_restore_disable_separate() {
    let conn = Connection::open_in_memory().expect("open fixture");
    conn.pragma_update(None, "foreign_keys", true)
        .expect("enable foreign keys");
    migrate(&conn).expect("create current schema");
    let server = insert_asset(&conn, "confirmed,asset", "ssh");
    let token = insert_legacy_record(&conn, "display only", "system_info");
    conn.execute_batch(
        "INSERT INTO mcp_asset_identities VALUES (1, 1);
         INSERT INTO mcp_token_asset_scopes (token_id, source) VALUES (1, 'confirmed');
         INSERT INTO mcp_token_asset_grants VALUES (1, 1, 1);",
    )
    .expect("store a synthetic confirmed selection");
    assert_eq!(scope_source(&conn, token).as_deref(), Some("confirmed"));
    assert_eq!(grants(&conn, token), vec![(server, 1)]);
    assert!(conn
        .execute("INSERT INTO mcp_token_asset_grants VALUES (1, 1, 2)", [])
        .is_err());
    assert!(conn
        .execute("INSERT INTO mcp_token_asset_grants VALUES (999, 1, 1)", [])
        .is_err());
    conn.execute_batch(
        "UPDATE servers SET alias = 'renamed' WHERE id = 1;
         UPDATE mcp_asset_identities SET generation = 2 WHERE server_id = 1;
         UPDATE mcp_token_asset_scopes SET restore_disabled = 1 WHERE token_id = 1;",
    )
    .expect("exercise future generation and restore storage fields");
    assert_eq!(grants(&conn, token), vec![(server, 1)]);
    let current: (i64, bool) = conn
        .query_row(
            "SELECT identity.generation, scope.restore_disabled
         FROM mcp_token_asset_grants AS grant_row
         JOIN mcp_asset_identities AS identity ON identity.server_id = grant_row.server_id
         JOIN mcp_token_asset_scopes AS scope ON scope.token_id = grant_row.token_id",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read current generation and disable bit");
    assert_eq!(current, (2, true));
    conn.execute("DELETE FROM servers WHERE id = ?1", [server])
        .expect("delete asset");
    let replacement = insert_asset(&conn, "renamed", "ssh");
    assert_ne!(server, replacement);
    assert!(grants(&conn, token).is_empty());
    assert_integrity(&conn);
    println!("confirmed: 1 exact grant, old/current generations 1/2, restore flag independent, 0 grants after same-name replacement");
}

#[test]
fn restore_disables_legacy_tokens_after_snapshot_migration() {
    use crate::database::Database;

    let dir = tempfile::tempdir().expect("isolated snapshots");
    let live_path = dir.path().join("live.db");
    let db = Database::init(live_path.to_str().expect("live path")).expect("live database");
    let live = Connection::open(live_path).expect("read live database");
    for (version, capture) in [(17, true), (25, true), (25, false)] {
        let path = dir.path().join(format!("v{version}-{capture}.db"));
        let source = Connection::open(&path).expect("historical database");
        let token_id = if version == 17 {
            build_v17_fixture(&source).expect("v17 schema");
            insert_asset(&source, "original,ssh", "ssh");
            insert_legacy_record(&source, "*", "readonly")
        } else {
            build_intermediate(&source, version, capture)
        };
        let source_text = legacy_text(&source, token_id);
        drop(source);
        let snapshot = std::fs::read(&path).expect("pre-migration snapshot");

        db.restore_snapshot(&snapshot)
            .expect("restore historical snapshot");
        assert_eq!(get_version(&live).expect("version"), SCHEMA_VERSION);
        let token = db
            .get_mcp_token(token_id)
            .expect("read")
            .expect("legacy metadata");
        assert_eq!(
            (token.id, token.name.as_str(), token.token_hint.as_str()),
            (token_id, "synthetic", "fixture-only")
        );
        assert_eq!(token.status, "restored_disabled");
        if version == 25 {
            assert_eq!(legacy_text(&live, token_id), source_text);
        }
        assert!(db
            .read_mcp_http_authorization(token_id)
            .expect("authorization")
            .is_none());
        let restore_disabled: Option<i64> = live
            .query_row(
                "SELECT restore_disabled FROM mcp_token_asset_scopes WHERE token_id = ?1",
                [token_id],
                |row| row.get(0),
            )
            .optional()
            .expect("flag");
        if capture {
            assert_eq!(restore_disabled, Some(1));
            assert_eq!(
                scope_source(&live, token_id).as_deref(),
                Some("legacy_v17_snapshot")
            );
            assert_eq!(grants(&live, token_id), [(1, 1)]);
        } else {
            assert_eq!(restore_disabled, None);
            assert!(grants(&live, token_id).is_empty());
        }
        assert_integrity(&live);
        let original = Connection::open(&path).expect("reopen original");
        assert_eq!(get_version(&original).expect("source version"), version);
        assert_eq!(legacy_text(&original, token_id), source_text);
    }
}
