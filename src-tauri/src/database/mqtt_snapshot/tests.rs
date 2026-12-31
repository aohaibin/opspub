use super::*;
use crate::database::schema;
use uuid::Uuid;

fn add(
    db: &Database,
    request: Option<Uuid>,
    prepare: impl FnOnce(&str) -> Result<(), AppError>,
) -> Result<DatabaseConnection, AppError> {
    db.add_database_connection(
        "fixture",
        0,
        "mqtt",
        "a.invalid",
        8883,
        "fixture",
        "",
        0,
        false,
        "",
        "",
        false,
        "default",
        "message-queue",
        "native",
        "{}",
        "mqtt-v5-observation",
        "",
        "{}",
        request,
        |id| format!("database-{id}-{}", Uuid::new_v4()),
        prepare,
    )
}

fn update(db: &Database, id: i64, host: &str, account: &str) -> Result<(), AppError> {
    db.update_database_connection(
        id,
        "fixture",
        0,
        "mqtt",
        host,
        8883,
        "fixture",
        "",
        0,
        false,
        "",
        "",
        false,
        "default",
        "message-queue",
        "native",
        "{}",
        "mqtt-v5-observation",
        "",
        account,
        "{}",
    )?
    .ok_or_else(|| AppError::NotFound("fixture".into()))?;
    Ok(())
}

fn snapshot(db: &Database, id: i64) -> MqttSnapshot {
    db.mqtt_snapshot(id).expect("read").expect("live MQTT row")
}

fn versions(saved: &MqttSnapshot) -> (NonZeroU64, NonZeroU64) {
    (saved.config_generation, saved.credential_generation)
}

#[test]
fn same_second_edits_rotation_and_request_replay_use_distinct_versions() {
    let db = Database::init(":memory:").expect("fixture");
    let request = Some(Uuid::new_v4());
    let row = add(&db, request, |_| Ok(())).expect("create");
    let initial = snapshot(&db, row.id);
    add(&db, request, |_| panic!("replay must not write")).expect("replay");
    assert_eq!(versions(&snapshot(&db, row.id)), versions(&initial));
    #[cfg(feature = "mqtt-observation")]
    assert!(initial.epoch.matches(&snapshot(&db, row.id).epoch));

    // 固定时间字段，跨整秒运行也能验证 A → B → A 不能恢复旧版本。
    db.conn
        .lock()
        .expect("db")
        .execute_batch(
            "CREATE TEMP TRIGGER fixed_time AFTER UPDATE OF host ON database_connections
         BEGIN UPDATE database_connections SET updated_at = OLD.updated_at WHERE id = NEW.id; END;",
        )
        .expect("freeze fixture timestamp");
    update(&db, row.id, "b.invalid", &row.credentials_ref).expect("edit");
    let changed = snapshot(&db, row.id);
    update(&db, row.id, "a.invalid", &row.credentials_ref).expect("revert");
    let reverted = snapshot(&db, row.id);
    assert_eq!(changed.connection.host, "b.invalid");
    assert_eq!(reverted.connection.host, initial.connection.host);
    assert_eq!(changed.connection.updated_at, initial.connection.updated_at);
    assert_eq!(
        reverted.connection.updated_at,
        initial.connection.updated_at
    );
    assert!(changed.config_generation > initial.config_generation);
    assert!(reverted.config_generation > changed.config_generation);
    assert_eq!(initial.credential_generation, changed.credential_generation);
    assert_eq!(
        initial.credential_generation,
        reverted.credential_generation
    );

    let account = format!("database-{}-{}", row.id, Uuid::new_v4());
    update(&db, row.id, &row.host, &account).expect("rotate");
    let rotated = snapshot(&db, row.id);
    assert_eq!(rotated.connection.credentials_ref, account);
    assert!(rotated.credential_generation > reverted.credential_generation);
    update(&db, row.id, &row.host, &row.credentials_ref).expect("rotate back");
    assert!(snapshot(&db, row.id).credential_generation > rotated.credential_generation);
}

#[test]
fn failed_prepare_and_deferred_commit_roll_back_both_generations_and_connection() {
    let db = Database::init(":memory:").expect("fixture");
    assert!(add(&db, None, |_| Err(AppError::Custom("fixture".into()))).is_err());
    let count: i64 = db
        .conn
        .lock()
        .expect("db")
        .query_row(
            "SELECT count(*) FROM mqtt_connection_generations",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(count, 0);
    let row = add(&db, None, |_| Ok(())).expect("save");
    let before = snapshot(&db, row.id);
    db.conn
        .lock()
        .expect("db")
        .execute_batch(
            "CREATE TABLE deferred_failure (
             id INTEGER REFERENCES database_connections(id) DEFERRABLE INITIALLY DEFERRED
         );
         CREATE TRIGGER fail_commit AFTER UPDATE ON mqtt_connection_generations
         BEGIN INSERT INTO deferred_failure VALUES (-1); END;",
        )
        .expect("defer failure until commit");
    assert!(update(&db, row.id, "b.invalid", "replacement").is_err());
    let after = snapshot(&db, row.id);
    assert_eq!(versions(&before), versions(&after));
    assert_eq!(after.connection.host, row.host);
    assert_eq!(after.connection.credentials_ref, row.credentials_ref);
    #[cfg(feature = "mqtt-observation")]
    {
        assert!(!before.epoch.current());
        assert!(after.epoch.current());
    }
}

#[cfg(feature = "mqtt-observation")]
#[test]
fn edit_and_delete_only_revoke_their_own_connection() {
    let db = Database::init(":memory:").expect("fixture");
    let one = add(&db, None, |_| Ok(())).expect("one");
    let before = snapshot(&db, one.id);
    let two = add(&db, None, |_| Ok(())).expect("two");
    let other = snapshot(&db, two.id);
    assert!(before.epoch.current());
    update(&db, one.id, "b.invalid", &one.credentials_ref).expect("edit");
    assert!(!before.epoch.current());
    let changed = snapshot(&db, one.id);
    assert!(db.delete_database_connection(one.id).expect("delete"));
    assert!(!changed.epoch.current());
    assert!(other.epoch.matches(&snapshot(&db, two.id).epoch));
}

#[cfg(feature = "mqtt-observation")]
#[tokio::test]
async fn restore_snapshot_revokes_before_sqlite_and_rollback_requires_new_bindings() {
    use std::{sync::Arc, time::Duration};

    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("restore.db");
    let db = Arc::new(Database::init(path.to_str().expect("path")).expect("fixture"));
    let one = add(&db, None, |_| Ok(())).expect("one");
    let two = add(&db, None, |_| Ok(())).expect("two");
    let bytes = db.export_snapshot().expect("backup");
    update(&db, one.id, "b.invalid", &one.credentials_ref).expect("changed");
    let before = snapshot(&db, one.id);
    let other = snapshot(&db, two.id);

    // 把恢复停在获取目标连接之前，核实旧工作已获通知，新绑定无须等 SQLite 解锁。
    let conn = db.conn.lock().expect("block target");
    conn.execute_batch(
        "CREATE TEMP TRIGGER reject_restore BEFORE INSERT ON database_connections
         BEGIN SELECT RAISE(ABORT, 'fixture copy failure'); END;",
    )
    .expect("reject restored rows");
    let target = Arc::clone(&db);
    let restore = std::thread::spawn(move || target.restore_snapshot(&bytes));
    tokio::time::timeout(Duration::from_secs(3), before.epoch.revoked())
        .await
        .expect("revoked before restore acquired connection");
    assert!(db.mqtt_epochs.available().is_err());
    assert!(!other.epoch.current());
    assert!(db.mqtt_snapshot(one.id).is_err());
    assert!(db.restore_snapshot(b"overlap").is_err());
    assert!(db.mqtt_epochs.available().is_err());
    drop(conn);
    assert!(restore.join().expect("restore worker").is_err());
    let after = snapshot(&db, one.id);
    assert_eq!(versions(&after), versions(&before));
    assert_eq!(after.connection.host, "b.invalid");
    assert!(after.epoch.current() && !before.epoch.current());
    assert!(db.restore_snapshot(b"invalid").is_err());
    assert!(!after.epoch.current());
    assert!(snapshot(&db, one.id).epoch.current());
}

#[test]
fn delete_reopen_and_reuse_id_preserve_generation_high_water_marks() {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("rebuild.db");
    let path = path.to_str().expect("path");
    let db = Database::init(path).expect("fixture");
    let row = add(&db, None, |_| Ok(())).expect("save");
    let before = snapshot(&db, row.id);
    assert!(db.delete_database_connection(row.id).expect("delete"));
    assert!(db.mqtt_snapshot(row.id).expect("absent").is_none());
    drop(db);
    let db = Database::init(path).expect("reopen");
    // 只在隔离空库中强制 SQLite 复用 ID，使重建也走真实新增事务。
    db.conn
        .lock()
        .expect("db")
        .execute(
            "DELETE FROM sqlite_sequence WHERE name='database_connections'",
            [],
        )
        .expect("reset fixture sequence");
    let rebuilt = add(&db, None, |_| Ok(())).expect("recreate");
    assert_eq!(rebuilt.id, row.id);
    let after = snapshot(&db, row.id);
    assert!(after.config_generation > before.config_generation);
    assert!(after.credential_generation > before.credential_generation);
}

#[test]
fn overflow_and_missing_versions_fail_closed() {
    let db = Database::init(":memory:").expect("fixture");
    let row = add(&db, None, |_| Ok(())).expect("save");
    db.conn
        .lock()
        .expect("db")
        .execute(
            "UPDATE mqtt_connection_generations SET credential_generation = ?1",
            [i64::MAX],
        )
        .expect("exhaust counter");
    let before = snapshot(&db, row.id);
    assert!(update(&db, row.id, "b.invalid", "replacement").is_err());
    let after = snapshot(&db, row.id);
    assert_eq!(versions(&before), versions(&after));
    assert_eq!(after.connection.host, row.host);
    db.conn
        .lock()
        .expect("db")
        .execute("DELETE FROM mqtt_connection_generations", [])
        .expect("missing metadata");
    assert!(db.mqtt_snapshot(row.id).is_err());
    assert!(update(&db, row.id, "b.invalid", "replacement").is_err());
}

#[test]
fn v30_upgrade_reopen_and_restore_preserve_legacy_rows_and_references() {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("legacy.db");
    let path = path.to_str().expect("path");
    let db = Database::init(path).expect("fixture");
    db.conn
        .lock()
        .expect("db")
        .execute_batch(
            "DROP TRIGGER mqtt_connection_insert;
         DROP TRIGGER mqtt_connection_update;
         DROP TABLE mqtt_connection_generations;
         DROP TABLE ai_approval_votes;
         DROP TABLE ai_approval_tickets;
         PRAGMA user_version = 30;
         INSERT INTO database_connections (id, name, server_id, engine, host, port, credentials_ref)
         VALUES (1, 'one', 0, 'MQTT', 'a.invalid', 8883, 'legacy-account'),
                (2, 'two', 0, 'mqtt', 'b.invalid', 8883, ''),
                (3, 'other', 0, 'mysql', 'c.invalid', 3306, 'other-account');",
        )
        .expect("synthetic v30");
    let legacy = db.export_snapshot().expect("old backup");
    drop(db);
    let db = Database::init(path).expect("upgrade");
    let first = snapshot(&db, 1);
    assert_eq!(first.connection.credentials_ref, "legacy-account");
    assert_eq!(snapshot(&db, 2).connection.credentials_ref, "database-2");
    assert!(db.mqtt_snapshot(3).expect("other").is_none());
    update(&db, 1, "b.invalid", "replacement").expect("edit");
    let changed = snapshot(&db, 1);
    assert!(changed.config_generation > first.config_generation);
    assert!(changed.credential_generation > first.credential_generation);
    drop(db);
    let db = Database::init(path).expect("reopen");
    schema::migrate(&db.conn.lock().expect("db")).expect("repeat migration");
    assert_eq!(versions(&snapshot(&db, 1)), versions(&changed));
    let current = db.export_snapshot().expect("current backup");
    for bytes in [&legacy, &current, &legacy] {
        db.restore_snapshot(bytes)
            .expect("restore synthetic backup");
        assert!(db.mqtt_snapshot(1).expect("restored").is_some());
        assert_eq!(snapshot(&db, 2).connection.credentials_ref, "database-2");
        let other = db
            .get_database_connection(3)
            .expect("mysql")
            .expect("saved");
        assert_eq!(other.credentials_ref, "other-account");
        let conn = db.conn.lock().expect("db");
        let refs: (String, i64) = conn
            .query_row(
                "SELECT credentials_ref, (SELECT count(*) FROM mqtt_connection_generations)
             FROM database_connections WHERE id=2",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("raw references");
        assert_eq!(refs, (String::new(), 2));
    }
    assert_eq!(
        snapshot(&db, 1).connection.credentials_ref,
        "legacy-account"
    );
}

#[test]
fn second_handle_never_sees_a_partially_committed_rotation() {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("snapshot.db");
    let path = path.to_str().expect("path");
    let db = Database::init(path).expect("writer");
    let reader = Database::init(path).expect("reader");
    let row = add(&db, None, |_| Ok(())).expect("save");
    let initial = snapshot(&reader, row.id);
    let mut conn = db.conn.lock().expect("db");
    let tx = conn.transaction().expect("write transaction");
    tx.execute(
        "UPDATE database_connections SET host='b.invalid', credentials_ref='replacement' WHERE id=?1",
        [row.id],
    ).expect("rotate");
    let during = snapshot(&reader, row.id);
    assert_eq!(versions(&during), versions(&initial));
    assert_eq!(during.connection.host, row.host);
    assert_eq!(during.connection.credentials_ref, row.credentials_ref);
    tx.commit().expect("commit");
    let after = snapshot(&reader, row.id);
    assert!(after.config_generation > initial.config_generation);
    assert!(after.credential_generation > initial.credential_generation);
    assert_eq!(after.connection.host, "b.invalid");
    assert_eq!(after.connection.credentials_ref, "replacement");
}
