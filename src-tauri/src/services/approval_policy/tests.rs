use super::*;
use crate::services::config::ConfigService;
use serde_json::{json, Value};

#[test]
fn reads_defaults_without_writing_and_preserves_explicit_legacy_choices() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    let policy = ApprovalPolicy::read(&db)?;
    assert_eq!(
        serde_json::to_value(&policy)?,
        json!({"mode": "single", "productionDoubleApproval": true})
    );
    assert_eq!(
        db.read_approval_config(APPROVAL_MODE_KEY, GATE_POLICY_KEY)?,
        (None, None)
    );
    db.set_config(GATE_POLICY_KEY, r#"{"nightMode":false}"#)?;
    assert_eq!(ApprovalPolicy::read(&db)?, policy);
    for enabled in [true, false] {
        let value = json!({"productionDoubleApproval":enabled,"zeroPresenceLock":true}).to_string();
        db.set_config(GATE_POLICY_KEY, &value)?;
        assert_eq!(
            ApprovalPolicy::read(&db)?.production_double_approval,
            enabled
        );
        assert_eq!(ConfigService::get(&db, GATE_POLICY_KEY)?, value);
    }
    for (raw, expected) in [
        ("single", ApprovalMode::Single),
        ("dual", ApprovalMode::Dual),
        ("adaptive", ApprovalMode::Adaptive),
    ] {
        db.set_config(APPROVAL_MODE_KEY, raw)?;
        assert_eq!(ApprovalPolicy::read(&db)?.mode, expected);
        assert_eq!(serde_json::to_value(expected)?, raw);
    }
    Ok(())
}

#[test]
fn malformed_policy_never_falls_back_to_single() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    for raw in ["", "DUAL", "invalid", " single", r#""dual""#] {
        db.set_config(APPROVAL_MODE_KEY, raw)?;
        assert!(ApprovalPolicy::read(&db).is_err());
    }
    db.set_config(APPROVAL_MODE_KEY, "single")?;
    for raw in [
        "{",
        "null",
        "[]",
        r#"{"productionDoubleApproval":"false"}"#,
        r#"{"productionDoubleApproval":null}"#,
        r#"{"productionDoubleApproval":true,"productionDoubleApproval":false}"#,
    ] {
        db.set_config(GATE_POLICY_KEY, raw)?;
        assert!(ApprovalPolicy::read(&db).is_err());
        assert!(ConfigService::set(&db, GATE_POLICY_KEY, "{}").is_err());
        assert_eq!(ConfigService::get(&db, GATE_POLICY_KEY)?, raw);
    }
    Ok(())
}

#[test]
fn generic_writes_cannot_change_or_erase_approval_settings() -> Result<(), AppError> {
    let db = Database::init(":memory:")?;
    for mode in ["single", "dual", "adaptive", ""] {
        assert!(ConfigService::set(&db, APPROVAL_MODE_KEY, mode).is_err());
    }
    db.set_config(APPROVAL_MODE_KEY, "dual")?;
    assert!(ConfigService::delete(&db, APPROVAL_MODE_KEY).is_err());
    assert_eq!(ConfigService::get(&db, APPROVAL_MODE_KEY)?, "dual");
    let off = r#"{"productionDoubleApproval":false}"#;
    let on = r#"{"productionDoubleApproval":true,"nightMode":false}"#;
    assert!(ConfigService::set(&db, GATE_POLICY_KEY, off).is_err());
    ConfigService::set(&db, GATE_POLICY_KEY, on)?;
    for raw in [off, "null", "[]", r#"{"productionDoubleApproval":0}"#] {
        assert!(ConfigService::set(&db, GATE_POLICY_KEY, raw).is_err());
        assert!(ApprovalPolicy::read(&db)?.production_double_approval);
    }
    db.set_config(
        GATE_POLICY_KEY,
        r#"{"productionDoubleApproval":false,"future":{"x":1}}"#,
    )?;
    assert!(ConfigService::set(&db, GATE_POLICY_KEY, on).is_err());
    assert!(ConfigService::delete(&db, GATE_POLICY_KEY).is_err());
    ConfigService::set(
        &db,
        GATE_POLICY_KEY,
        r#"{"nightMode":true,"testingAutofix":false}"#,
    )?;
    ConfigService::set(
        &db,
        GATE_POLICY_KEY,
        r#"{"productionDoubleApproval":false,"nightMode":false}"#,
    )?;
    let gate: Value = serde_json::from_str(&ConfigService::get(&db, GATE_POLICY_KEY)?)?;
    assert_eq!(
        gate,
        json!({"productionDoubleApproval":false,"future":{"x":1},"nightMode":false,"testingAutofix":false})
    );
    Ok(())
}

#[test]
fn modes_only_strengthen_existing_approvals() {
    use ActionRiskLevel::*;
    use ApprovalRequirement::*;
    use Environment::*;
    for mode in [
        ApprovalMode::Single,
        ApprovalMode::Dual,
        ApprovalMode::Adaptive,
    ] {
        for production_double_approval in [false, true] {
            let policy = ApprovalPolicy {
                mode,
                production_double_approval,
            };
            for environment in [Production, NonProduction, Environment::Unknown] {
                assert_eq!(policy.resolve(Denied, environment, &Medium, true), Denied);
                assert_eq!(
                    policy.resolve(NotRequired, environment, &LowReadonly, false),
                    NotRequired
                );
                assert_eq!(policy.resolve(Dual, environment, &Medium, false), Dual);
                assert_eq!(policy.resolve(Single, environment, &Extreme, false), Denied);
            }
            assert_eq!(policy.resolve(Single, Production, &High, false), Dual);
            assert_eq!(
                policy.resolve(Single, Production, &ActionRiskLevel::Unknown, false),
                Dual
            );
            assert_eq!(policy.resolve(Single, Production, &Medium, true), Dual);
            let ordinary = if mode == ApprovalMode::Dual {
                Dual
            } else {
                Single
            };
            let uncertain = if mode == ApprovalMode::Single {
                Single
            } else {
                Dual
            };
            assert_eq!(
                policy.resolve(Single, Production, &Medium, false),
                if production_double_approval {
                    Dual
                } else {
                    ordinary
                }
            );
            assert_eq!(
                policy.resolve(Single, NonProduction, &Medium, false),
                ordinary
            );
            assert_eq!(
                policy.resolve(Single, NonProduction, &ActionRiskLevel::Unknown, false),
                uncertain
            );
            assert_eq!(
                policy.resolve(Single, Environment::Unknown, &Medium, false),
                uncertain
            );
        }
    }
}
