use super::*;
use crate::database::{approval_policy::PolicyUpdate, Database};
use serde_json::{json, Value};
use tempfile::TempDir;

fn fixture(dir: &TempDir, name: &str) -> Result<Database, AppError> {
    Database::init(dir.path().join(name).to_str().expect("synthetic path"))
}

fn sql(db: &Database, statement: &str) -> Result<(), AppError> {
    db.conn
        .lock()
        .expect("fixture lock")
        .execute_batch(statement)?;
    Ok(())
}

fn set_policy(db: &Database, mode: &'static str, production: bool) -> Result<String, AppError> {
    let revision = Uuid::new_v4().to_string();
    db.commit_approval_change::<AppError>(|_| {
        Ok(PolicyUpdate {
            mode,
            gate: json!({"productionDoubleApproval":production,"localOnly":true}).to_string(),
            revision: revision.clone(),
            actor: "fixture".into(),
            summary: mode.into(),
        })
    })?;
    Ok(revision)
}

fn events(db: &Database) -> Result<Vec<(String, String, String, String)>, AppError> {
    let conn = db.conn.lock().expect("fixture lock");
    let mut query = conn.prepare(
        "SELECT task_id,event_type,user,result FROM audit_logs WHERE event_type IS NOT NULL
         ORDER BY task_id",
    )?;
    let rows = query.query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[test]
fn old_snapshot_retains_explicit_false_and_local_mode() -> Result<(), AppError> {
    let dir = tempfile::tempdir()?;
    let db = fixture(&dir, "local.db")?;
    let old = fixture(&dir, "old.db")?;
    let initial = set_policy(&db, "adaptive", false)?;
    old.set_config("theme", "old")?;
    sql(
        &old,
        "DROP INDEX idx_audit_logs_approval_event;
        ALTER TABLE audit_logs DROP COLUMN approval_id;
        ALTER TABLE audit_logs DROP COLUMN event_type;
        DROP TABLE ai_approval_votes;
        DROP TABLE ai_approval_tickets;
        PRAGMA user_version=28;",
    )?;
    db.restore_snapshot(&old.export_snapshot()?)?;
    let saved = db.approval_rows()?;
    assert_eq!(saved.mode.as_deref(), Some("adaptive"));
    assert_eq!(
        saved.gate.as_deref(),
        Some(r#"{"productionDoubleApproval":false}"#)
    );
    assert_ne!(saved.revision, Some(initial));
    assert_eq!(db.get_config("theme")?.as_deref(), Some("old"));
    assert_eq!(events(&db)?.len(), 2);
    Ok(())
}

#[test]
fn missing_or_deleted_fields_stay_implicit_while_other_preferences_restore() -> Result<(), AppError>
{
    let dir = tempfile::tempdir()?;
    let db = fixture(&dir, "local.db")?;
    let source = fixture(&dir, "source.db")?;
    source.set_config(APPROVAL_MODE_KEY, "dual")?;
    source.set_config(
        GATE_POLICY_KEY,
        r#"{"productionDoubleApproval":false,"nightMode":true}"#,
    )?;
    let snapshot = source.export_snapshot()?;
    for deleted in [false, true] {
        if deleted {
            db.set_config(APPROVAL_MODE_KEY, "broken")?;
            db.set_config(GATE_POLICY_KEY, "broken")?;
            for key in [APPROVAL_MODE_KEY, GATE_POLICY_KEY, APPROVAL_REVISION_KEY] {
                db.delete_config(key)?;
            }
        }
        db.restore_snapshot(&snapshot)?;
        let saved = db.approval_rows()?;
        assert_eq!(saved.mode, None);
        assert_eq!(saved.gate.as_deref(), Some(r#"{"nightMode":true}"#));
        assert!(saved.revision.as_deref().is_some_and(valid_revision));
    }
    Ok(())
}

#[test]
fn weaker_snapshot_merges_colliding_ids_and_repeated_restores_once_per_event(
) -> Result<(), AppError> {
    let dir = tempfile::tempdir()?;
    let db = fixture(&dir, "local.db")?;
    let source = fixture(&dir, "source.db")?;
    let initial = set_policy(&db, "dual", true)?;
    let failed = Uuid::new_v4().to_string();
    db.record_policy_failure(&failed, "APPROVAL_AUTH_CANCELED")?;
    db.add_audit_log("local", "discard", "fixture", "success")?;
    source.add_audit_log("source", "retain", "fixture", "success")?;
    let imported = set_policy(&source, "single", false)?;
    source.set_config(
        GATE_POLICY_KEY,
        r#"{"productionDoubleApproval":false,"future":{"x":1}}"#,
    )?;
    let snapshot = source.export_snapshot()?;
    let mut expected = vec![
        (
            initial,
            "approval_policy_change".into(),
            "fixture".into(),
            "success".into(),
        ),
        (
            failed,
            "approval_policy_change".into(),
            "unverified".into(),
            "APPROVAL_AUTH_CANCELED".into(),
        ),
        (
            imported,
            "approval_policy_change".into(),
            "fixture".into(),
            "success".into(),
        ),
    ];
    for attempt in 0..3 {
        // 包含重编行号的同一历史也只能出现一次。
        let bytes = if attempt == 2 {
            db.export_snapshot()?
        } else {
            snapshot.clone()
        };
        db.restore_snapshot(&bytes)?;
        let saved = db.approval_rows()?;
        assert_eq!(saved.mode.as_deref(), Some("dual"));
        assert_eq!(
            serde_json::from_str::<Value>(&saved.gate.expect("gate"))?,
            json!({"productionDoubleApproval":true,"future":{"x":1}})
        );
        let revision = saved.revision.expect("new revision");
        assert!(valid_revision(&revision));
        assert!(expected.iter().all(|event| event.0 != revision));
        expected.push((
            revision,
            "approval_policy_restore".into(),
            "system".into(),
            "success".into(),
        ));
        expected.sort();
        assert_eq!(events(&db)?, expected);
        let audit = db.get_audit_logs(20)?;
        assert_eq!(audit.len(), expected.len() + 1);
        assert!(audit.iter().any(|r| r.id == 1 && r.command == "retain"));
        let local = audit.iter().find(|r| r.command == "dual").expect("change");
        let rejected = audit
            .iter()
            .find(|r| r.user == "unverified")
            .expect("failure");
        assert!(local.id < rejected.id);
        assert!(!audit.iter().any(|r| r.command.contains("future")));
    }
    Ok(())
}

#[test]
fn corrupt_local_or_backup_values_and_conflicting_task_ids_abort_restore() -> Result<(), AppError> {
    let dir = tempfile::tempdir()?;
    let db = fixture(&dir, "local.db")?;
    let source = fixture(&dir, "source.db")?;
    let revision = set_policy(&db, "dual", true)?;
    db.set_config("theme", "local")?;
    let history = events(&db)?;
    for target in [&db, &source] {
        for (key, bad) in [
            (APPROVAL_MODE_KEY, "unknown"),
            (APPROVAL_REVISION_KEY, "0"),
            (GATE_POLICY_KEY, r#"{"productionDoubleApproval":null}"#),
            (
                GATE_POLICY_KEY,
                r#"{"productionDoubleApproval":true,"productionDoubleApproval":false}"#,
            ),
        ] {
            let original = target.get_config(key)?;
            target.set_config(key, bad)?;
            assert_eq!(target.get_config(key)?.as_deref(), Some(bad));
            let before = db.approval_rows()?;
            assert!(db.restore_snapshot(&source.export_snapshot()?).is_err());
            assert_eq!(db.approval_rows()?, before);
            assert_eq!(db.get_config("theme")?.as_deref(), Some("local"));
            assert_eq!(events(&db)?, history);
            if let Some(value) = original {
                target.set_config(key, &value)?;
            } else {
                // set_config 不会清除软删除标记，下一轮必须从真正缺失的夹具开始。
                target.hard_delete_config(key)?;
            }
        }
    }
    source.record_policy_failure(&revision, "APPROVAL_AUTH_CHANGED")?;
    assert!(db.restore_snapshot(&source.export_snapshot()?).is_err());
    assert_eq!(db.get_config("theme")?.as_deref(), Some("local"));
    assert_eq!(events(&db)?, history);
    Ok(())
}

#[test]
fn silent_loss_or_audit_failure_rolls_back_the_entire_workspace_and_allows_retry(
) -> Result<(), AppError> {
    let dir = tempfile::tempdir()?;
    let db = fixture(&dir, "local.db")?;
    let snapshot = fixture(&dir, "source.db")?.export_snapshot()?;
    set_policy(&db, "dual", true)?;
    db.set_config("theme", "original")?;
    let history = events(&db)?;
    let before = db.approval_rows()?;
    for trigger in [
        "BEFORE INSERT ON audit_logs WHEN NEW.event_type='approval_policy_change' BEGIN SELECT RAISE(IGNORE); END",
        "BEFORE INSERT ON audit_logs WHEN NEW.event_type='approval_policy_restore' BEGIN SELECT RAISE(ABORT,'fixture'); END",
        "AFTER INSERT ON audit_logs WHEN NEW.event_type='approval_policy_restore' BEGIN DELETE FROM audit_logs WHERE id=NEW.id; END",
        "BEFORE INSERT ON app_config WHEN NEW.key='security.approvalRevision' BEGIN SELECT RAISE(IGNORE); END",
        "AFTER INSERT ON audit_logs BEGIN UPDATE app_config SET value='single' WHERE key='security.approvalMode'; END",
    ] {
        sql(&db, &format!("CREATE TEMP TRIGGER fault {trigger}"))?;
        assert!(db.restore_snapshot(&snapshot).is_err());
        assert_eq!(db.approval_rows()?, before);
        assert_eq!(db.get_config("theme")?.as_deref(), Some("original"));
        assert_eq!(events(&db)?, history);
        sql(&db, "DROP TRIGGER fault")?;
    }
    db.restore_snapshot(&snapshot)?;
    assert_eq!(events(&db)?.len(), 2);
    Ok(())
}
