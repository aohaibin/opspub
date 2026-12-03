use super::*;
use crate::models::{server_form::ServerFormRequest, server_import::ImportServerRow};

fn token() -> McpTokenMetadata<'static> {
    McpTokenMetadata {
        name: "fixture",
        client: "fixture",
        server_scope: "untrusted-alias-text",
        tool_scope: "list_servers",
        expires_at: None,
        token_hint: "fixture-only",
    }
}

fn form(alias: &str) -> ServerFormRequest {
    ServerFormRequest {
        id: None,
        alias: alias.into(),
        hostname: "synthetic.invalid".into(),
        port: 22,
        username: "fixture".into(),
        auth_type: "agent".into(),
        protocol: "ssh".into(),
        os_type: "linux".into(),
        arch: String::new(),
        group: "fixture".into(),
        tags: "[]".into(),
        ai_policy: "readonly".into(),
        allow_sudo: false,
        use_local_proxy: false,
        bastion_id: None,
        ai_username: String::new(),
        connection_options: ServerConnectionOptions::default(),
        credentials: None,
        verification_token: None,
    }
}

fn save(db: &Database, form: &ServerFormRequest) -> Result<i64, AppError> {
    db.save_server_form(form, "", false, |_| Ok(()))
}

fn grant(db: &Database, ids: &[i64]) -> Result<i64, AppError> {
    db.add_confirmed_mcp_token(token(), McpAssetSelection::ServerIds(ids))
}

fn allowed(db: &Database, token: i64, server: i64) -> Result<bool, AppError> {
    let mut conn = db.conn.lock().expect("fixture connection");
    let tx = conn.transaction()?;
    Database::mcp_asset_allowed_in_transaction(&tx, token, server)
}

#[test]
fn status_source_restore_and_expiry_fail_closed() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let id = save(&db, &form("untrusted-alias-text"))?;
    let legacy = db.add_mcp_token("fixture", "fixture", "*", "readonly", None, "fixture")?;
    let confirmed = grant(&db, &[id, id])?;
    assert!(!allowed(&db, 999, id)?);
    assert!(!allowed(&db, legacy, id)?);
    assert!(db.read_mcp_asset_scope(legacy)?.is_none());

    for (column, value) in [
        ("status", "unrecognized"),
        ("revoked_at", "2000-01-01 00:00:00"),
        ("expires_at", "2000-01-01 00:00:00"),
        ("expires_at", "invalid"),
    ] {
        let candidate = grant(&db, &[id])?;
        db.conn.lock().expect("fixture connection").execute(
            &format!("UPDATE mcp_tokens SET {column} = ?1 WHERE id = ?2"),
            params![value, candidate],
        )?;
        assert!(!allowed(&db, candidate, id)?);
    }

    let disabled = grant(&db, &[id])?;
    db.conn.lock().expect("fixture connection").execute(
        "UPDATE mcp_token_asset_scopes SET restore_disabled = 1 WHERE token_id = ?1",
        [disabled],
    )?;
    assert!(!allowed(&db, disabled, id)?);
    assert!(db.read_mcp_asset_scope(disabled)?.is_none());

    assert!(db.revoke_mcp_token(confirmed)?);
    assert!(!allowed(&db, confirmed, id)?);
    Ok(())
}

#[test]
fn snapshot_is_exact_and_empty_legacy_snapshot_stays_empty() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let has_all = McpAssetSelection::AllCurrentSsh;
    assert!(db.add_confirmed_mcp_token(token(), has_all).is_err());
    let old = db.add_mcp_token("legacy", "fixture", "*", "readonly", None, "fixture")?;
    db.conn.lock().expect("fixture connection").execute(
        "INSERT INTO mcp_token_asset_scopes (token_id, source) VALUES (?1, 'legacy_v17_snapshot')",
        [old],
    )?;

    let ssh = save(&db, &form("a,b"))?;
    let mut rdp_form = form("desktop");
    rdp_form.protocol = "rdp".into();
    let rdp = save(&db, &rdp_form)?;
    let confirmed = db.add_confirmed_mcp_token(token(), McpAssetSelection::AllCurrentSsh)?;
    let later = save(&db, &form("later"))?;

    assert_eq!(
        db.read_mcp_asset_scope(confirmed)?,
        Some(McpAssetScope {
            source: McpAssetScopeSource::Confirmed,
            grants: vec![McpAssetGrant {
                server_id: ssh,
                generation: 1
            }],
        })
    );
    assert!(!allowed(&db, confirmed, rdp)?);
    assert!(!allowed(&db, confirmed, later)?);
    assert!(!allowed(&db, old, ssh)?);
    assert_eq!(
        db.read_mcp_asset_scope(old)?,
        Some(McpAssetScope {
            source: McpAssetScopeSource::LegacyV17Snapshot,
            grants: vec![],
        })
    );
    Ok(())
}

#[test]
fn mixed_invalid_targets_roll_back_token_scope_grants_and_identity() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let ssh = save(&db, &form("ssh"))?;
    let mut rdp_form = form("rdp");
    rdp_form.protocol = "rdp".into();
    let rdp = save(&db, &rdp_form)?;
    for invalid in [rdp, 999, 0, -1] {
        assert!(grant(&db, &[ssh, invalid]).is_err());
    }
    assert!(grant(&db, &[]).is_err());
    for table in [
        "mcp_tokens",
        "mcp_token_asset_scopes",
        "mcp_token_asset_grants",
        "mcp_asset_identities",
    ] {
        let count: i64 = db.conn.lock().expect("fixture connection").query_row(
            &format!("SELECT count(*) FROM {table}"),
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0, "{table}");
    }
    assert!(!allowed(&db, 1, ssh)?);
    Ok(())
}

#[test]
fn form_preserves_display_edits_and_invalidates_connection_changes() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let mut request = form("before");
    let ssh = save(&db, &request)?;
    request.id = Some(ssh);
    let first = grant(&db, &[ssh])?;
    request.alias = "after".into();
    request.group = "different-group".into();
    request.tags = "[\"tag\"]".into();
    request.connection_options.network_env = "lan".into();
    request.connection_options.rdp_display_mode = "system".into();
    save(&db, &request)?;
    db.set_favorite(ssh, true)?;
    db.record_ssh_result(ssh, "unknown", "fixture", "", "x86_64")?;
    assert_eq!(
        db.read_mcp_asset_scope(first)?
            .expect("confirmed scope")
            .grants[0]
            .generation,
        1
    );

    let edits: [fn(&mut ServerFormRequest); 7] = [
        |form| form.hostname = "other.invalid".into(),
        |form| form.port = 2222,
        |form| form.username = "other".into(),
        |form| form.auth_type = "key".into(),
        |form| form.ai_username = "automation".into(),
        |form| form.use_local_proxy = true,
        |form| form.connection_options.connection_proxy = "http://proxy.invalid:8888".into(),
    ];
    for edit in edits {
        let prior = grant(&db, &[ssh])?;
        edit(&mut request);
        save(&db, &request)?;
        assert!(!allowed(&db, prior, ssh)?);
    }

    let prior = grant(&db, &[ssh])?;
    db.record_ssh_result(ssh, "verified", "fixture", "synthetic-fingerprint", "")?;
    assert!(!allowed(&db, prior, ssh)?);

    let prior = grant(&db, &[ssh])?;
    request.protocol = "rdp".into();
    save(&db, &request)?;
    assert!(!allowed(&db, prior, ssh)?);
    request.protocol = "ssh".into();
    save(&db, &request)?;
    assert!(!allowed(&db, prior, ssh)?);
    assert!(!allowed(&db, first, ssh)?);
    Ok(())
}

#[test]
fn failed_form_and_legacy_edit_keep_asset_and_generation_atomic() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let mut request = form("before");
    let id = save(&db, &request)?;
    let token = grant(&db, &[id])?;
    request.id = Some(id);
    request.hostname = "edit.invalid".into();
    assert!(db
        .save_server_form(&request, "", false, |_| {
            Err(AppError::Custom("合成凭据存储故障".into()))
        })
        .is_err());
    let legacy_edit = || {
        db.update_server(
            id,
            "before",
            "edit.invalid",
            22,
            "fixture",
            "agent",
            "[]",
            "fixture",
            "readonly",
            "linux",
            "",
            false,
            false,
            None,
            "",
        )
    };
    db.conn.lock().expect("fixture connection").execute_batch(
        "CREATE TEMP TRIGGER fixture_generation_failure BEFORE UPDATE ON mcp_asset_identities
         BEGIN SELECT RAISE(ABORT, 'fixture generation failure'); END;",
    )?;
    assert!(legacy_edit().is_err());
    assert_eq!(
        db.get_server_by_id(id)?.expect("asset").hostname,
        "synthetic.invalid"
    );
    assert_eq!(
        db.read_mcp_asset_scope(token)?
            .expect("confirmed scope")
            .grants[0]
            .generation,
        1
    );
    db.conn
        .lock()
        .expect("fixture connection")
        .execute("DROP TRIGGER fixture_generation_failure", [])?;
    legacy_edit()?;
    assert!(!allowed(&db, token, id)?);
    Ok(())
}

#[test]
fn import_duplicate_deletion_and_same_alias_recreation_do_not_transfer_scope(
) -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let original = save(&db, &form("same"))?;
    let token = grant(&db, &[original])?;
    let import = ImportServerRow {
        index: 0,
        alias: "same".into(),
        hostname: "import.invalid".into(),
        port: 22,
        username: "fixture".into(),
        group: "fixture".into(),
        tags: vec![],
        os_type: "linux".into(),
        protocol: "ssh".into(),
        auth_type: "agent".into(),
        has_password: false,
        error: None,
        warning: None,
    };

    assert!(db
        .insert_imported_server(&import, "agent", "readonly")
        .is_err());
    assert_eq!(
        db.get_server_by_id(original)?.expect("asset").hostname,
        "synthetic.invalid"
    );
    assert_eq!(db.batch_delete_servers(&[original])?, 1);
    let recreated = db.insert_imported_server(&import, "agent", "readonly")?;
    assert!(recreated > original);
    assert!(!allowed(&db, token, original)?);
    assert!(!allowed(&db, token, recreated)?);

    let conn = db.conn.lock().expect("fixture connection");
    let remaining: i64 = conn.query_row(
        "SELECT (SELECT count(*) FROM mcp_asset_identities) +
                (SELECT count(*) FROM mcp_token_asset_grants)",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(remaining, 0);
    Ok(())
}

#[test]
fn bastion_edits_and_deletes_invalidate_downstream_assets() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let mut bastion = form("bastion");
    let bastion_id = save(&db, &bastion)?;
    bastion.id = Some(bastion_id);
    let mut middle = form("middle");
    middle.bastion_id = Some(bastion_id);
    let middle_id = save(&db, &middle)?;
    let mut leaf = form("leaf");
    leaf.bastion_id = Some(middle_id);
    let leaf_id = save(&db, &leaf)?;
    let prior = grant(&db, &[leaf_id])?;
    bastion.hostname = "edited-bastion.invalid".into();
    save(&db, &bastion)?;
    assert!(!allowed(&db, prior, leaf_id)?);

    let prior = grant(&db, &[leaf_id])?;
    assert!(db.delete_server(bastion_id)?);
    assert!(!allowed(&db, prior, leaf_id)?);
    Ok(())
}

#[test]
fn transaction_reads_current_rows_and_rolls_back_with_caller() -> Result<(), AppError> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("synthetic.db");
    let path = path.to_str().expect("fixture SQLite path");
    let db = Database::init(path)?;
    let peer = Database::init(path)?;
    let id = save(&db, &form("asset"))?;
    let token = grant(&db, &[id])?;
    let mut conn = db.conn.lock().expect("fixture connection");
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE mcp_token_asset_scopes SET restore_disabled = 1 WHERE token_id = ?1",
        [token],
    )?;
    assert!(!Database::mcp_asset_allowed_in_transaction(&tx, token, id)?);
    assert!(allowed(&peer, token, id)?);
    tx.rollback()?;
    drop(conn);

    let mut request = form("asset");
    request.id = Some(id);
    request.hostname = "edited.invalid".into();
    save(&peer, &request)?;
    assert!(!allowed(&db, token, id)?);
    Ok(())
}

fn generation(db: &Database, id: i64) -> Result<i64, AppError> {
    let conn = db.conn.lock().expect("fixture connection");
    Ok(conn.query_row(
        "SELECT generation FROM mcp_asset_identities WHERE server_id = ?1",
        [id],
        |row| row.get(0),
    )?)
}

fn add_legacy_server(db: &Database, alias: &str, bastion: Option<i64>) -> Result<i64, AppError> {
    db.add_server(
        alias,
        "fixture.invalid",
        22,
        "fixture",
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
}

#[test]
fn new_ssh_bastion_invalidates_historical_grants_through_each_insert_path() -> Result<(), AppError>
{
    for entry in ["legacy", "form", "import"] {
        let db = Database::init(":memory:")?;
        let middle = add_legacy_server(&db, "middle", Some(3))?;
        let leaf = add_legacy_server(&db, "leaf", Some(middle))?;
        let historical = db.add_mcp_token("legacy", "fixture", "*", "readonly", None, "fixture")?;
        // 合成旧迁移快照。当时的 v17 迁移保存 SSH 成员，未验证跳板依赖。
        {
            let conn = db.conn.lock().expect("fixture connection");
            conn.execute(
                "INSERT INTO mcp_token_asset_scopes (token_id, source)
                 VALUES (?1, 'legacy_v17_snapshot')",
                [historical],
            )?;
            for id in [middle, leaf] {
                conn.execute("INSERT INTO mcp_asset_identities VALUES (?1, 1)", [id])?;
                conn.execute(
                    "INSERT INTO mcp_token_asset_grants VALUES (?1, ?2, 1)",
                    params![historical, id],
                )?;
            }
            conn.execute_batch(
                "CREATE TEMP TRIGGER deny_generation_write
                 BEFORE UPDATE ON mcp_asset_identities
                 BEGIN SELECT RAISE(ABORT, 'synthetic SQLite write error'); END;",
            )?;
        }
        assert!(!allowed(&db, historical, middle)?);
        assert!(!allowed(&db, historical, leaf)?);
        assert!(grant(&db, &[leaf]).is_err());

        let insert = || match entry {
            "legacy" => add_legacy_server(&db, "jump", None),
            "form" => save(&db, &form("jump")),
            "import" => db.insert_imported_server(
                &ImportServerRow {
                    index: 0,
                    alias: "jump".into(),
                    hostname: "fixture.invalid".into(),
                    port: 22,
                    username: "fixture".into(),
                    group: "fixture".into(),
                    tags: vec![],
                    os_type: "linux".into(),
                    protocol: "ssh".into(),
                    auth_type: "agent".into(),
                    has_password: false,
                    error: None,
                    warning: None,
                },
                "agent",
                "readonly",
            ),
            _ => unreachable!("fixture entry"),
        };
        assert!(insert().is_err(), "{entry}");
        assert!(db.get_server_by_id(3)?.is_none(), "{entry}");
        assert_eq!(
            [generation(&db, middle)?, generation(&db, leaf)?],
            [1, 1],
            "{entry}"
        );
        db.conn
            .lock()
            .expect("fixture connection")
            .execute_batch("DROP TRIGGER deny_generation_write;")?;

        if entry == "form" {
            let mut rdp = form("rdp");
            rdp.protocol = "rdp".into();
            assert!(db
                .save_server_form(&rdp, "", false, |_| {
                    Err(AppError::Custom("合成表单失败".into()))
                })
                .is_err());
            assert!(db.get_server_by_id(3)?.is_none());
            assert!(db
                .save_server_form(&form("jump"), "", false, |_| {
                    Err(AppError::Custom("合成表单失败".into()))
                })
                .is_err());
            assert!(db.get_server_by_id(3)?.is_none());
            assert_eq!([generation(&db, middle)?, generation(&db, leaf)?], [1, 1]);
        }

        assert_eq!(insert()?, 3, "{entry}");
        assert_eq!(
            [generation(&db, middle)?, generation(&db, leaf)?],
            [2, 2],
            "{entry}"
        );
        assert!(!allowed(&db, historical, middle)?);
        assert!(!allowed(&db, historical, leaf)?);
        let current = grant(&db, &[middle, leaf])?;
        assert_eq!(
            db.read_mcp_asset_scope(current)?
                .expect("confirmed scope")
                .grants,
            vec![
                McpAssetGrant {
                    server_id: middle,
                    generation: 2
                },
                McpAssetGrant {
                    server_id: leaf,
                    generation: 2
                },
            ]
        );
    }
    Ok(())
}

#[test]
fn signing_rejects_unresolved_non_ssh_cyclic_and_overlong_bastion_chains() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let valid = save(&db, &form("valid"))?;
    let mut rdp = form("rdp");
    rdp.protocol = "rdp".into();
    let rdp_id = save(&db, &rdp)?;
    let rdp_jump = add_legacy_server(&db, "rdp-jump", Some(rdp_id))?;
    let missing = add_legacy_server(&db, "missing", Some(100))?;
    let cycle_first = add_legacy_server(&db, "cycle-first", Some(missing + 2))?;
    let cycle_second = add_legacy_server(&db, "cycle-second", Some(cycle_first))?;
    assert_eq!(cycle_second, missing + 2);

    let mut prev = valid;
    for hop in 1..=5 {
        prev = add_legacy_server(&db, &format!("jump-{hop}"), Some(prev))?;
    }
    let too_long = add_legacy_server(&db, "over-limit", Some(prev))?;
    for id in [missing, rdp_jump, cycle_first, cycle_second, too_long] {
        assert!(grant(&db, &[valid, id]).is_err(), "unresolved fixture {id}");
    }
    assert!(db
        .add_confirmed_mcp_token(token(), McpAssetSelection::AllCurrentSsh)
        .is_err());
    {
        let conn = db.conn.lock().expect("fixture connection");
        let remaining: i64 = conn.query_row(
            "SELECT (SELECT count(*) FROM mcp_tokens) +
                    (SELECT count(*) FROM mcp_token_asset_scopes) +
                    (SELECT count(*) FROM mcp_token_asset_grants) +
                    (SELECT count(*) FROM mcp_asset_identities)",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(remaining, 0);
    }
    let max_valid = grant(&db, &[prev])?;
    assert_eq!(
        db.read_mcp_asset_scope(max_valid)?
            .expect("confirmed scope")
            .grants,
        vec![McpAssetGrant {
            server_id: prev,
            generation: 1
        }]
    );
    Ok(())
}
