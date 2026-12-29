use super::*;
use serde_json::json;

#[test]
fn mqtt_generic_draft_stays_closed_without_a_host() {
    let db = Database::init(":memory:").expect("isolated database");
    for engine in ["mqtt", " MQTT "] {
        let draft = serde_json::from_value(json!({
            "name":"draft","engine":engine,"host":"fixture.invalid","port":8883,
            "serverId":0,"username":"fixture","password":"synthetic"
        }))
        .expect("draft");
        assert!(DatabaseConnectionService::test_draft_with(
            &db,
            draft,
            |_| panic!("no draft password"),
            |_, _| panic!("no saved password"),
            |_, _, _| panic!("no driver"),
        )
        .is_err());
    }
}

#[test]
fn mqtt_update_rejects_engine_and_driver_rebinding_before_store_access() {
    for (engine, driver) in [
        ("mqtt", "mqtt-v5-observation"),
        ("mariadb", "mysql-native"),
        ("mysql", "mqtt-v5-observation"),
    ] {
        let db = Database::init(":memory:").expect("isolated database");
        let entry = Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
        let saved = db
            .add_database_connection(
                "before",
                0,
                engine,
                "127.0.0.1",
                8883,
                "original",
                "",
                0,
                false,
                "",
                "",
                false,
                "default",
                if engine == "mqtt" {
                    "message-queue"
                } else {
                    "sql"
                },
                "native",
                r#"{"testConnection":true,"executeRead":true}"#,
                driver,
                "",
                r#"{"enabled":true,"verify":true}"#,
                None,
                versioned_credential_account,
                |_| write_password(&entry, "only-for-original"),
            )
            .expect("saved credential");
        if engine == "mqtt" {
            // 空库回查会返回 NotFound。误调用通用读取时应在回查前拒绝。
            let empty = Database::init(":memory:").expect("empty database");
            let mut snapshot = saved.clone();
            snapshot.engine = " MQTT ".into();
            assert!(matches!(
                get_password(&empty, &snapshot),
                Err(AppError::ResourceUnsupported(_))
            ));
        }
        let before = serde_json::to_value(&saved).expect("saved snapshot");
        for password in [None, Some(""), Some("replacement")] {
            let input = serde_json::from_value(json!({
                "name":"after","engine":"mysql","host":"other.invalid","port":3306,
                "serverId":0,"username":"changed","password":password
            }))
            .expect("edit");
            let result = DatabaseConnectionService::update_with_credential_store(
                &db,
                saved.id,
                input,
                |_, _| panic!("must not save"),
                |_| panic!("must not remove"),
            );
            assert!(result.is_err());
            let row = lookup_connection(&db, saved.id).expect("preserved");
            assert_eq!(serde_json::to_value(&row).expect("snapshot"), before);
            assert!(
                read_password(&entry, true).expect("mock read").as_deref()
                    == Some("only-for-original")
            );
            let draft = serde_json::from_value(json!({
                "name":"draft","engine":"mysql","host":"other.invalid","port":3306,
                "serverId":0,"connectionId":saved.id
            }))
            .expect("draft");
            assert!(DatabaseConnectionService::test_draft_with(
                &db,
                draft,
                |_| panic!("no draft password"),
                |_, _| panic!("no saved password"),
                |_, _, _| panic!("no driver"),
            )
            .is_err());
        }
    }
}

#[test]
fn credential_json_is_cleared_on_success_empty_and_parse_errors() {
    for (raw, valid) in [
        (r#"{"password":"fixture\u0021"}"#, true),
        (r#"{"password":""}"#, true),
        (r#"{"password":"fixture","password":"duplicate"}"#, false),
        (r#"{"password":"fixture"}oops"#, false),
        (r#"{"password":"fixture"#, false),
    ] {
        let mut buffer = Zeroizing::new(raw.to_owned());
        let result = parse_credential(&mut buffer);
        assert!(buffer.is_empty());
        assert_eq!(result.is_ok(), valid);
        match result {
            Ok(credential) => assert_eq!(format!("{:?}", credential.password), "[REDACTED]"),
            Err(error) => assert!(!format!("{error:?}").contains("fixture")),
        }
    }
    let empty = || Ok(r#"{"password":""}"#.to_owned());
    assert!(decode_password(empty(), false).expect("optional").is_none());
    assert!(decode_password(empty(), true).is_err());
    let invalid = KeyringError::BadEncoding(vec![0xff, 0xfe]);
    assert!(matches!(
        decode_password(Err(invalid), false),
        Err(AppError::ResourceAuthRequired(_))
    ));
    let entry = Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
    let sample = "synthetic\n\"\\中文";
    write_password(&entry, sample).expect("write escaped fixture");
    assert!(read_password(&entry, true).expect("round trip").as_deref() == Some(sample));
}
