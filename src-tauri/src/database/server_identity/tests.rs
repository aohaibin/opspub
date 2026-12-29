use super::*;
use crate::{
    database::schema::{build_v26_fixture, get_version, migrate, SCHEMA_VERSION},
    models::{server_form::ServerFormRequest, server_import::ImportServerRow},
    services::server_identity::{read_ssh_binding_identity, SshBindingIdentity},
};
use rusqlite::{params, Connection};
use std::collections::HashSet;

const TARGET_INSTANCE: &str = "11111111-1111-4111-8111-111111111111";
const ROOT_INSTANCE: &str = "22222222-2222-4222-8222-222222222222";

fn fixture_db() -> Database {
    let conn = Connection::open_in_memory().expect("synthetic SQLite");
    migrate(&conn).expect("schema");
    Database {
        #[cfg(feature = "mqtt-observation")]
        mqtt_epochs: Default::default(),
        conn: std::sync::Mutex::new(conn),
        path: Default::default(),
    }
}

fn fp(byte: &str) -> String {
    format!("SHA256:{}", [byte; 32].join(":"))
}

fn add_plain(db: &Database, alias: &str) -> i64 {
    db.add_server(
        alias,
        "target.invalid",
        22,
        "user",
        "password",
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
    .expect("ordinary create")
}

fn instance(conn: &Connection, id: i64) -> String {
    conn.query_row(
        "SELECT asset_instance_id FROM servers WHERE id = ?1",
        [id],
        |row| row.get(0),
    )
    .expect("read asset instance ID")
}

fn asset(db: &Database, id: i64) -> String {
    instance(&db.conn.lock().expect("lock"), id)
}

fn read(db: &Database, id: i64) -> SshBindingIdentity {
    read_ssh_binding_identity(db, id).expect("read binding")
}

fn sql(db: &Database, statement: &str) {
    db.conn
        .lock()
        .expect("lock")
        .execute_batch(statement)
        .expect("fixture SQL");
}

fn bindable(db: &Database, alias: &str) -> i64 {
    let id = add_plain(db, alias);
    db.record_ssh_result(id, "verified", "fixture", &fp("aa"), "")
        .expect("confirm fixture fingerprint");
    id
}

fn assert_unbindable(db: &Database, id: i64, expected: SshBindingStatus) {
    let identity = read(db, id);
    assert_eq!(identity.binding_status, expected);
    assert_eq!(identity.identity_digest, None);
    assert_eq!(identity.route_digest, None);
}

#[test]
fn three_creation_entries_allocate_and_keep_immutable_instances() {
    let db = fixture_db();
    let ordinary = add_plain(&db, "ordinary");
    let mut input = ServerFormRequest {
        id: None,
        alias: "form".into(),
        hostname: "target.invalid".into(),
        port: 22,
        username: "user".into(),
        auth_type: "password".into(),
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
        connection_options: Default::default(),
        credentials: None,
        verification_token: None,
    };
    let form = db
        .save_server_form(&input, &fp("aa"), true, |_| Ok(()))
        .expect("form create");
    let imported = db
        .insert_imported_server_with_credential(
            &ImportServerRow {
                index: 0,
                alias: "imported".into(),
                hostname: "rdp.invalid".into(),
                port: 3389,
                username: "user".into(),
                group: "fixture".into(),
                tags: vec![],
                os_type: "windows".into(),
                protocol: "rdp".into(),
                auth_type: "password".into(),
                has_password: false,
                error: None,
                warning: None,
            },
            "password",
            "readonly",
            |_| Ok(()),
            |_| unreachable!("fixture import succeeded"),
        )
        .expect("import create");
    let ids = [asset(&db, ordinary), asset(&db, form), asset(&db, imported)];
    assert!(ids.iter().all(|id| is_asset_instance_id(id)));
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 3);
    assert_eq!(
        read(&db, imported).asset_instance_id.as_ref(),
        Some(&ids[2])
    );
    assert_unbindable(&db, imported, SshBindingStatus::NonSsh);

    input.id = Some(form);
    input.alias = "renamed-form".into();
    input.port = 2222;
    db.save_server_form(&input, &fp("bb"), true, |_| Ok(()))
        .expect("form edit");
    assert_eq!(asset(&db, form), ids[1]);

    let conn = db.conn.lock().expect("lock");
    assert!(conn
        .execute(
            "UPDATE servers SET asset_instance_id = ?1 WHERE id = ?2",
            params![new_asset_instance_id(), form]
        )
        .is_err());
    for invalid in [None, Some(""), Some("invalid"), Some(ids[0].as_str())] {
        assert!(conn.execute(
            "INSERT INTO servers (alias, hostname, asset_instance_id) VALUES ('rejected', 'fixture.invalid', ?1)",
            [invalid],
        ).is_err());
    }
    assert!(conn
        .execute(
            "INSERT INTO servers (alias, hostname) VALUES ('missing', 'fixture.invalid')",
            []
        )
        .is_err());
    assert_eq!(instance(&conn, form), ids[1]);
}

#[test]
fn recreated_asset_with_same_numeric_id_gets_a_different_instance_and_digest() {
    let db = fixture_db();
    let old_id = bindable(&db, "recreated");
    let previous = read(&db, old_id);
    assert!(db.delete_server(old_id).expect("delete"));
    sql(&db, "DELETE FROM sqlite_sequence WHERE name = 'servers'");
    let id = bindable(&db, "recreated");
    assert_eq!(id, old_id);
    let current = read(&db, id);
    assert_eq!(current.binding_status, SshBindingStatus::Ready);
    assert_ne!(current.asset_instance_id, previous.asset_instance_id);
    assert_ne!(current.identity_digest, previous.identity_digest);
    assert_ne!(current.route_digest, previous.route_digest);
}

#[test]
fn v26_migration_replaces_missing_invalid_and_all_duplicate_values() {
    let conn = Connection::open_in_memory().expect("synthetic SQLite");
    build_v26_fixture(&conn).expect("v26 schema");
    conn.execute_batch("ALTER TABLE servers ADD COLUMN asset_instance_id TEXT;")
        .expect("partial column");
    for (id, value) in [
        (1, None),
        (2, Some("")),
        (3, Some("   ")),
        (4, Some(TARGET_INSTANCE)),
        (5, Some(TARGET_INSTANCE)),
        (6, Some(ROOT_INSTANCE)),
        (7, Some("malformed")),
    ] {
        conn.execute(
            "INSERT INTO servers (id, alias, hostname, asset_instance_id) VALUES (?1, 'fixture-' || ?1, 'legacy.invalid', ?2)",
            params![id, value],
        ).expect("legacy row");
    }
    migrate(&conn).expect("upgrade");
    assert_eq!(get_version(&conn).expect("version"), SCHEMA_VERSION);
    let ids: Vec<_> = (1..=7).map(|id| instance(&conn, id)).collect();
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 7);
    assert!(ids
        .iter()
        .all(|id| is_asset_instance_id(id) && id != TARGET_INSTANCE));
    assert_eq!(ids[5], ROOT_INSTANCE);
    migrate(&conn).expect("idempotent restart");
    assert_eq!(
        ids,
        (1..=7).map(|id| instance(&conn, id)).collect::<Vec<_>>()
    );
}

#[test]
fn v26_migration_rolls_back_added_column_and_can_retry() {
    let conn = Connection::open_in_memory().expect("synthetic SQLite");
    build_v26_fixture(&conn).expect("v26 schema");
    conn.execute_batch(
        "INSERT INTO servers (alias, hostname) VALUES ('fixture', 'legacy.invalid');
         CREATE INDEX idx_servers_asset_instance_id ON servers(alias);",
    )
    .expect("inject DDL failure after backfill");
    assert!(migrate(&conn).is_err());
    assert_eq!(get_version(&conn).expect("version"), 26);
    assert!(conn
        .prepare("SELECT asset_instance_id FROM servers")
        .is_err());
    conn.execute_batch("DROP INDEX idx_servers_asset_instance_id")
        .expect("remove injected failure");
    migrate(&conn).expect("retry");
    assert!(is_asset_instance_id(&instance(&conn, 1)));
}

#[test]
fn snapshot_preserves_current_ids_and_migrates_legacy_copies_without_touching_source() {
    let dir = tempfile::tempdir().expect("isolated synthetic snapshot dir");
    let old_path = dir.path().join("legacy.db");
    let old_db = Connection::open(&old_path).expect("legacy file");
    build_v26_fixture(&old_db).expect("v26 schema");
    old_db.execute(
        "INSERT INTO servers (alias, hostname, host_key_fingerprint) VALUES ('fixture','legacy.invalid',?1)",
        [fp("aa")],
    ).expect("legacy row");
    drop(old_db);

    let old_bytes = std::fs::read(&old_path).expect("read source snapshot");
    let target_path = dir.path().join("target.db");
    let db =
        Database::init(target_path.to_str().expect("Unicode path")).expect("fresh destination");
    db.restore_snapshot(&old_bytes).expect("restore old source");
    let first = read(&db, 1);
    assert_eq!(first.binding_status, SshBindingStatus::Ready);
    db.restore_snapshot(&old_bytes).expect("repeat old restore");
    let second = read(&db, 1);
    assert_eq!(second.binding_status, SshBindingStatus::Ready);
    assert_ne!(first.asset_instance_id, second.asset_instance_id);
    assert_ne!(first.identity_digest, second.identity_digest);
    assert_eq!(
        std::fs::read(&old_path).expect("unchanged source"),
        old_bytes
    );
    let portable = db.export_snapshot().expect("v27 snapshot");
    for _ in 0..2 {
        db.restore_snapshot(&portable)
            .expect("repeat current restore");
        assert_eq!(read(&db, 1), second);
    }
}

#[test]
fn connection_fields_change_digests_but_display_and_timing_fields_do_not() {
    let db = fixture_db();
    let target = bindable(&db, "fixture");
    let before = read(&db, target);
    assert_eq!(before.binding_status, SshBindingStatus::Ready);
    sql(
        &db,
        "UPDATE servers SET alias='name', `group`='group', tags='[\"tag\"]', favorite=1,
        connection_options='{\"networkEnv\":\"cross_border\",\"rdpPort\":3390}',
        ai_username='alternate', username='  user  ', last_connection_status='failed',
        last_connection_message='fixture' WHERE id=1",
    );
    assert_eq!(read(&db, target), before);
    for (change, revert) in [
        ("hostname='changed.invalid'", "hostname='target.invalid'"),
        ("port=2222", "port=22"),
        ("username='another'", "username='user'"),
        ("auth_type='key'", "auth_type='password'"),
    ] {
        sql(&db, &format!("UPDATE servers SET {change} WHERE id=1"));
        let changed = read(&db, target);
        assert_eq!(changed.binding_status, SshBindingStatus::Ready);
        assert_eq!(changed.asset_instance_id, before.asset_instance_id);
        assert_ne!(changed.identity_digest, before.identity_digest);
        assert_ne!(changed.route_digest, before.route_digest);
        sql(&db, &format!("UPDATE servers SET {revert} WHERE id=1"));
        assert_eq!(read(&db, target), before);
    }
    db.record_ssh_result(target, "verified", "fixture", &fp("bb"), "")
        .expect("replace fingerprint");
    assert_ne!(read(&db, target).identity_digest, before.identity_digest);
    sql(
        &db,
        "UPDATE servers SET host_key_fingerprint='SHA256:unverified' WHERE id=1",
    );
    assert_unbindable(&db, target, SshBindingStatus::UnconfirmedHostKey);
    sql(&db, "UPDATE servers SET protocol='rdp' WHERE id=1");
    assert_unbindable(&db, target, SshBindingStatus::NonSsh);
}

#[test]
fn full_chain_order_and_each_hop_matter_to_the_digest() {
    let db = fixture_db();
    let target = bindable(&db, "target");
    let middle = bindable(&db, "middle");
    let root = bindable(&db, "root");
    sql(
        &db,
        "UPDATE servers SET bastion_id=2 WHERE id=1;
              UPDATE servers SET bastion_id=3 WHERE id=2;",
    );
    let before = read(&db, target);
    assert_eq!(before.binding_status, SshBindingStatus::Ready);
    for id in [middle, root] {
        for (change, revert) in [
            ("hostname='changed.invalid'", "hostname='target.invalid'"),
            ("port=2222", "port=22"),
            ("username='relay'", "username='user'"),
            ("auth_type='agent'", "auth_type='password'"),
        ] {
            sql(&db, &format!("UPDATE servers SET {change} WHERE id={id}"));
            let changed = read(&db, target);
            assert_eq!(changed.binding_status, SshBindingStatus::Ready);
            assert_ne!(changed.route_digest, before.route_digest);
            assert_ne!(changed.identity_digest, before.identity_digest);
            sql(&db, &format!("UPDATE servers SET {revert} WHERE id={id}"));
            assert_eq!(read(&db, target), before);
        }
        db.record_ssh_result(id, "verified", "fixture", &fp("bb"), "")
            .expect("replace fingerprint");
        assert_ne!(read(&db, target).identity_digest, before.identity_digest);
        db.record_ssh_result(id, "verified", "fixture", &fp("aa"), "")
            .expect("restore fixture fingerprint");
    }
    sql(
        &db,
        "UPDATE servers SET bastion_id=3 WHERE id=1;
              UPDATE servers SET bastion_id=NULL WHERE id=2;
              UPDATE servers SET bastion_id=2 WHERE id=3;",
    );
    let reordered = read(&db, target);
    assert_eq!(reordered.binding_status, SshBindingStatus::Ready);
    assert_ne!(reordered.route_digest, before.route_digest);
    assert_ne!(reordered.identity_digest, before.identity_digest);
}

#[test]
fn bad_routes_fail_closed_at_existing_depth_limit() {
    let db = fixture_db();
    let target = bindable(&db, "target");
    assert_unbindable(&db, 99, SshBindingStatus::MissingAsset);
    assert_eq!(read(&db, 99).asset_instance_id, None);
    for n in 2..=7 {
        assert_eq!(bindable(&db, &format!("hop-{n}")), n);
    }
    sql(&db, "UPDATE servers SET bastion_id=id+1 WHERE id<6");
    assert_eq!(read(&db, target).binding_status, SshBindingStatus::Ready);
    sql(&db, "UPDATE servers SET bastion_id=7 WHERE id=6");
    assert_unbindable(&db, target, SshBindingStatus::BastionDepthExceeded);

    sql(&db, "UPDATE servers SET bastion_id=1 WHERE id=2");
    assert_unbindable(&db, target, SshBindingStatus::BastionCycle);
    sql(&db, "UPDATE servers SET bastion_id=99 WHERE id=2");
    assert_unbindable(&db, target, SshBindingStatus::MissingBastion);
    sql(
        &db,
        "UPDATE servers SET bastion_id=NULL, protocol='rdp' WHERE id=2",
    );
    assert_unbindable(&db, target, SshBindingStatus::NonSsh);
    sql(
        &db,
        "UPDATE servers SET protocol='ssh', host_key_fingerprint='' WHERE id=2",
    );
    assert_unbindable(&db, target, SshBindingStatus::UnconfirmedHostKey);
    db.record_ssh_result(2, "verified", "fixture", &fp("aa"), "")
        .expect("restore fixture fingerprint");
    sql(&db, "UPDATE servers SET port=65536 WHERE id=2");
    assert_unbindable(&db, target, SshBindingStatus::InvalidConnection);
    sql(
        &db,
        "UPDATE servers SET port=22 WHERE id=2; UPDATE servers SET use_local_proxy=1 WHERE id=1",
    );
    assert_unbindable(&db, target, SshBindingStatus::InvalidRoute);
}

#[test]
fn v1_vectors_include_effective_root_proxy_and_return_only_contract_fields() {
    let db = fixture_db();
    {
        let conn = db.conn.lock().expect("lock");
        for (id, instance, host, port, user, auth, fingerprint) in [
            (
                1,
                TARGET_INSTANCE,
                "目标.invalid",
                22,
                "  user  ",
                "password",
                fp("aa"),
            ),
            (
                2,
                ROOT_INSTANCE,
                "root.invalid",
                2222,
                "relay",
                "key",
                fp("bb"),
            ),
        ] {
            conn.execute(
                "INSERT INTO servers (id, alias, asset_instance_id, hostname, port, username, auth_type, host_key_fingerprint)
                 VALUES (?1, 'fixture-' || ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, instance, host, port, user, auth, fingerprint],
            ).expect("fixed vector fixture");
        }
    }
    let direct = read(&db, 1);
    assert_eq!(
        serde_json::to_value(&direct).expect("DTO"),
        serde_json::json!({
            "asset_instance_id": TARGET_INSTANCE,
            "identity_version": 1,
            "identity_digest": "91ad38f7fb28fdcf50883d7ecd453956bb0ea2785ca546b1fa4c1cc269d453dd",
            "route_digest": "ab76f173f391e209b8d28aa91247a19a0559150529b8bcf16de6b8a9580cc6ec",
            "binding_status": "ready"
        })
    );
    sql(&db, "UPDATE servers SET bastion_id=2 WHERE id=1; UPDATE servers SET use_local_proxy=1 WHERE id=2;");
    assert_unbindable(&db, 1, SshBindingStatus::InvalidRoute);
    db.set_config(LOCAL_PROXY_CONFIG_KEY, "PROXY.invalid:80")
        .expect("set local proxy");
    let proxied = read(&db, 1);
    assert_eq!(proxied.binding_status, SshBindingStatus::Ready);
    assert_eq!(
        proxied.identity_digest.as_deref(),
        Some("a6e38678deab79b645204ef7bf0e1cabd61f2561d787eb585787dd4e7403fe3b")
    );
    assert_eq!(
        proxied.route_digest.as_deref(),
        Some("7258f99e342de4c74fd198fdefd0908431c78bb19788dc90c70227e1502938dd")
    );
    db.set_config(LOCAL_PROXY_CONFIG_KEY, "http://proxy.invalid/")
        .expect("canonical equivalent");
    assert_eq!(read(&db, 1), proxied);
    db.set_config(LOCAL_PROXY_CONFIG_KEY, "socks5://proxy.invalid:80")
        .expect("change scheme");
    assert_ne!(read(&db, 1).identity_digest, proxied.identity_digest);
    db.set_config(LOCAL_PROXY_CONFIG_KEY, "http://proxy.invalid:81")
        .expect("change port");
    assert_ne!(read(&db, 1).identity_digest, proxied.identity_digest);
    db.set_config(LOCAL_PROXY_CONFIG_KEY, "http://other.invalid:80")
        .expect("change proxy host");
    assert_ne!(read(&db, 1).identity_digest, proxied.identity_digest);

    sql(
        &db,
        "UPDATE servers SET use_local_proxy=0,
              connection_options='{\"connectionProxy\":\"http://proxy.invalid:80\"}' WHERE id=2",
    );
    let explicit = read(&db, 1);
    assert_eq!(explicit.binding_status, SshBindingStatus::Ready);
    assert_ne!(explicit.route_digest, proxied.route_digest);
    sql(
        &db,
        "UPDATE servers SET connection_options='{broken' WHERE id=2",
    );
    assert_unbindable(&db, 1, SshBindingStatus::InvalidRoute);
}
