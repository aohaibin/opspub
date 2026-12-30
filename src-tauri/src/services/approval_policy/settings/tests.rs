use super::*;
use crate::services::{
    approval_policy::{APPROVAL_REVISION_KEY, GATE_POLICY_KEY},
    config::ConfigService,
};
use serde_json::{json, Value};

fn request(mode: &str, production: bool, revision: &str) -> Result<PolicySettings, Failure> {
    parse(&InvokeBody::Json(json!({"input":{
        "mode":mode, "productionDoubleApproval":production, "revision":revision
    }})))
}

fn synthetic_actor() -> String {
    format!("windows:{}", "a".repeat(64))
}

#[test]
fn only_main_application_origin_is_accepted() -> Result<(), Box<dyn std::error::Error>> {
    let origin = "http://tauri.localhost";
    let local = Url::parse("http://tauri.localhost/index.html#/settings/security")?;
    assert!(trusted_page("main", &local, Some(origin), origin));
    assert!(!trusted_page("detached_1", &local, Some(origin), origin));
    assert!(!trusted_page(
        "main",
        &local,
        Some("http://localhost:1420"),
        origin
    ));
    #[cfg(windows)]
    assert!(!trusted_page("main", &local, None, origin));
    for source in [
        "http://tauri.localhost:1420/",
        "http://tauri.localhost.invalid/",
        "http://tauri.localhost/#/detached/1",
        "http://tauri.localhost/other.html",
        "http://tauri.localhost/?remote",
        "http://name@tauri.localhost/",
        "https://tauri.localhost/",
    ] {
        assert!(!trusted_page(
            "main",
            &Url::parse(source)?,
            Some(origin),
            origin
        ));
    }
    Ok(())
}

#[test]
fn only_a_strict_intent_is_accepted() {
    assert_eq!(request("unknown", true, "0"), Err(Failure::Invalid));
    let valid = json!({"mode":"single","productionDoubleApproval":true,"revision":"0"});
    for invalid in [
        json!({"input": valid, "actor":"not trusted"}),
        json!({"input": {"mode":"single","productionDoubleApproval":true,"revision":"0","proof":1}}),
        json!({"input": {"mode":"single","productionDoubleApproval":"true","revision":"0"}}),
        json!({"input": {"mode":"single","productionDoubleApproval":true}}),
        json!({"input": {"mode":"single","productionDoubleApproval":true,"revision":0}}),
        valid,
    ] {
        assert_eq!(parse(&InvokeBody::Json(invalid)), Err(Failure::Invalid));
    }
    assert_eq!(parse(&InvokeBody::Raw(vec![])), Err(Failure::Invalid));
}

#[tokio::test]
async fn first_save_preserves_concurrent_preferences_and_attributes_the_audit(
) -> Result<(), Failure> {
    let db = Arc::new(Database::init(":memory:")?);
    let before = read(db.clone()).await?;
    assert_eq!(
        serde_json::to_value(&before).ok(),
        Some(json!({
            "mode":"single","productionDoubleApproval":true,"revision":"0"
        }))
    );
    assert_eq!(
        db.approval_rows()?,
        ApprovalRows {
            mode: None,
            gate: None,
            revision: None
        }
    );
    let pending = Pending::new(before, request("adaptive", false, "0")?)?;
    ConfigService::set(
        &db,
        GATE_POLICY_KEY,
        r#"{"future":{"secretMarker":7},"nightMode":true}"#,
    )?;
    let id = Uuid::new_v4();
    let saved = pending.commit(&db, id, |_, current, proposed| {
        assert_eq!(current.mode, ApprovalMode::Single);
        assert_eq!(proposed.mode, ApprovalMode::Adaptive);
        Ok(synthetic_actor())
    })?;
    assert_eq!(saved, request("adaptive", false, &id.to_string())?);
    assert_eq!(saved, read(db.clone()).await?);
    assert_eq!(saved.policy, ApprovalPolicy::read(&db)?);
    assert_eq!(
        serde_json::from_str::<Value>(&ConfigService::get(&db, GATE_POLICY_KEY)?).ok(),
        Some(
            json!({"future":{"secretMarker":7},"nightMode":true,"productionDoubleApproval":false})
        )
    );
    let logs = db.get_audit_logs(5)?;
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].user, synthetic_actor());
    assert_eq!(logs[0].result, "success");
    assert!(logs[0].command.contains("single → adaptive"));
    assert!(!logs[0].command.contains("secretMarker"));
    Ok(())
}

#[tokio::test]
async fn stale_or_corrupt_revision_is_rejected_before_consumption_even_after_aba(
) -> Result<(), Failure> {
    let db = Arc::new(Database::init(":memory:")?);
    let pending = Pending::new(read(db.clone()).await?, request("dual", true, "0")?)?;
    for mode in ["adaptive", "single"] {
        let before = read(db.clone()).await?;
        let input = request(mode, true, &before.revision)?;
        Pending::new(before, input)?.commit(
            &db,
            Uuid::new_v4(),
            |_, _, _| Ok(synthetic_actor()),
        )?;
    }
    let current = read(db.clone()).await?;
    assert_eq!(current.policy.mode, ApprovalMode::Single);
    assert_ne!(current.revision, "0");
    assert!(matches!(
        Pending::new(current, request("dual", true, "0")?),
        Err(Failure::Conflict)
    ));
    let mut consumed = false;
    let outcome = pending.commit(&db, Uuid::new_v4(), |_, _, _| {
        consumed = true;
        Ok(synthetic_actor())
    });
    assert_eq!(outcome, Err(Failure::Conflict));
    assert!(!consumed);
    assert_eq!(db.get_audit_logs(5)?.len(), 2);
    assert!(ConfigService::set(&db, APPROVAL_REVISION_KEY, "0").is_err());
    assert!(ConfigService::delete(&db, APPROVAL_REVISION_KEY).is_err());
    db.set_config(APPROVAL_REVISION_KEY, "corrupt")?;
    assert_eq!(read(db).await, Err(Failure::Damaged));
    Ok(())
}

#[tokio::test]
async fn restore_invalidates_pending_change_even_when_policy_is_unchanged() -> Result<(), Failure> {
    let dir = tempfile::tempdir().map_err(|_| Failure::Storage)?;
    let db = Arc::new(Database::init(
        dir.path()
            .join("pending.db")
            .to_str()
            .ok_or(Failure::Storage)?,
    )?);
    let snapshot = db.export_snapshot()?;
    let mut before = read(db.clone()).await?;
    for _ in 0..2 {
        let requested = request("dual", true, &before.revision)?;
        let pending = Pending::new(before, requested)?;
        db.restore_snapshot(&snapshot)?;
        let mut consumed = false;
        let result = pending.commit(&db, Uuid::new_v4(), |_, _, _| {
            consumed = true;
            Ok(synthetic_actor())
        });
        assert_eq!(result, Err(Failure::Conflict));
        assert!(!consumed);
        before = read(db.clone()).await?;
        assert_eq!(before.policy, ApprovalPolicy::read(&db)?);
        assert_eq!(before.policy.mode, ApprovalMode::Single);
        assert!(before.policy.production_double_approval);
    }
    Ok(())
}

#[tokio::test]
async fn identity_failure_keeps_policy_intact_and_logs_only_a_fixed_code() -> Result<(), Failure> {
    let db = Arc::new(Database::init(":memory:")?);
    let initial = db.approval_rows()?;
    for err in [
        IdentityError::Changed,
        IdentityError::Canceled,
        IdentityError::Rejected,
        IdentityError::Timeout,
        IdentityError::Unsupported,
    ] {
        let pending = Pending::new(read(db.clone()).await?, request("dual", true, "0")?)?;
        let id = Uuid::new_v4();
        let result = pending.commit(&db, id, |_, _, _| Err(err));
        assert_eq!(result, Err(Failure::Auth(err)));
        let failure = finish(db.clone(), id, result)
            .await
            .expect_err("identity rejected");
        assert_eq!(failure.code, Failure::Auth(err).code());
        assert_eq!(initial, db.approval_rows()?);
    }
    let records = db.get_audit_logs(10)?;
    assert_eq!(records.len(), 5);
    assert!(records.iter().all(|r| r.user == "unverified"
        && r.result.starts_with("APPROVAL_AUTH_")
        && r.command == "审批策略变更未生效"));
    Ok(())
}
