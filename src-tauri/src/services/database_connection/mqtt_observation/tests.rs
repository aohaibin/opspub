use std::{
    cell::Cell,
    num::NonZeroU64,
    sync::{mpsc, Arc},
};

use tokio::{
    io::{duplex, AsyncReadExt},
    sync::oneshot,
};

use crate::database::Database;

use crate::services::database_connection_ref::AuthorizationScope;

use super::*;
use crate::services::database_connection::mqtt_protocol::{self, Budget, End, Session};

const TOPIC: &str = "fixture/allowed";

struct Fixture {
    db: Arc<Database>,
    connection: DatabaseConnection,
    _authority: watch::Sender<Option<ConnectionVersion>>,
    live: watch::Receiver<Option<ConnectionVersion>>,
    version: ConnectionVersion,
    scope: AuthorizationScope,
}

impl Fixture {
    fn new() -> Self {
        let db = Database::init(":memory:").expect("database");
        let capabilities = serde_json::to_string(&ResourceCapabilities {
            test_connection: true,
            execute_read: true,
            ..Default::default()
        })
        .expect("capabilities");
        let connection = db
            .add_database_connection(
                "MQTT fixture",
                0,
                "mqtt",
                "fixture.invalid",
                8883,
                "",
                "",
                0,
                false,
                "",
                "",
                false,
                "default",
                "message-queue",
                "native",
                &capabilities,
                DRIVER,
                "",
                r#"{"enabled":true,"verify":true}"#,
                None,
                |_| String::new(),
                |_| Ok(()),
            )
            .expect("fixture connection");
        let generation = NonZeroU64::new(1).expect("generation");
        let version = ConnectionVersion {
            id: connection.id,
            config_generation: generation,
            credential_generation: generation,
        };
        let scope = AuthorizationScope::new(
            [ReadOperation::TestConnection, ReadOperation::InspectObject],
            [],
            [(TOPIC_SCOPE.into(), TOPIC.into())],
        )
        .expect("scope");
        let (authority, live) = watch::channel(Some(version));
        Self {
            db: Arc::new(db),
            connection,
            version,
            scope,
            _authority: authority,
            live,
        }
    }

    fn policy(&self, valid_until: std::time::Instant) -> ResourcePolicy<'_> {
        ResourcePolicy {
            subject_id: "fixture-subject",
            connection: self.version,
            scope: &self.scope,
            valid_until,
        }
    }
}

#[tokio::test]
async fn saved_capabilities_and_exact_scope_gate_reference_issuance() {
    let fixture = Fixture::new();
    let expiry = std::time::Instant::now() + Duration::from_secs(2);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::InspectObject, ReadOperation::TestConnection],
        valid_until: expiry,
    };
    let service = MqttObservationService::default();
    let trust = Trust {
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    for topic in [
        "fixture/denied",
        "fixture/#",
        "fixture/+",
        "$share/team/topic",
        "$queue/topic",
    ] {
        assert!(service
            .issue(&fixture.connection, &trust, Some(topic.into()), None)
            .is_err());
    }
    assert!(service
        .issue(
            &fixture.connection,
            &trust,
            Some(TOPIC.into()),
            Some(30_001)
        )
        .is_err());
    assert!(service
        .issue(&fixture.connection, &trust, Some(TOPIC.into()), None)
        .is_ok());
}

#[tokio::test]
async fn stale_generations_are_denied_before_credentials_and_transport() {
    let fixture = Fixture::new();
    let expiry = std::time::Instant::now() + Duration::from_secs(2);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::InspectObject],
        valid_until: expiry,
    };
    let service = MqttObservationService::default();
    let trust = Trust {
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let new_generation = NonZeroU64::new(2).expect("generation");
    for version in [
        ConnectionVersion {
            config_generation: new_generation,
            ..fixture.version
        },
        ConnectionVersion {
            credential_generation: new_generation,
            ..fixture.version
        },
    ] {
        let reference = service
            .issue(&fixture.connection, &trust, Some(TOPIC.into()), None)
            .expect("reference");
        let changed = ResourcePolicy {
            connection: version,
            ..fixture.policy(expiry)
        };
        let changed = Trust {
            subject: &subject,
            policy: &changed,
            version,
            live: &fixture.live,
        };
        let result = service.run(&changed, reference, &CancellationToken::new());
        assert!(matches!(result, Err(AppError::ResourceAuthRequired(_))));
        assert!(fixture.db.get_audit_logs(10).expect("audit").is_empty());
    }
}

#[tokio::test]
async fn reference_is_single_use_and_rejection_leaves_no_audit() {
    let fixture = Fixture::new();
    let expiry = std::time::Instant::now() + Duration::from_secs(2);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::InspectObject],
        valid_until: expiry,
    };
    let service = MqttObservationService::default();
    let trust = Trust {
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let reference = service
        .issue(&fixture.connection, &trust, Some(TOPIC.into()), None)
        .expect("reference");
    let handle = String::from(reference);
    let cancel = CancellationToken::new();
    let result = service
        .run(&trust, reference, &cancel)
        .expect_err("unsupported observation");
    assert!(matches!(result, AppError::ResourceUnsupported(_)));
    assert!(!result.to_string().contains(TOPIC));
    assert!(!result.to_string().contains(&handle));
    let replay = ConnectionRef::try_from(handle).expect("reference");
    assert!(matches!(
        service.run(&trust, replay, &cancel),
        Err(AppError::ResourceAuthRequired(_))
    ));
    assert!(fixture.db.get_audit_logs(10).expect("audit").is_empty());
}

#[tokio::test]
async fn pre_cancelled_reference_avoids_credentials_and_transport() {
    let fixture = Fixture::new();
    let expiry = std::time::Instant::now() + Duration::from_secs(2);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::TestConnection],
        valid_until: expiry,
    };
    let service = MqttObservationService::default();
    let trust = Trust {
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let reference = service
        .issue(&fixture.connection, &trust, None, None)
        .expect("reference");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = service.run(&trust, reference, &cancel);
    assert!(matches!(result, Err(AppError::ResourceAuthRequired(_))));
    assert!(fixture.db.get_audit_logs(10).expect("audit").is_empty());
}

#[tokio::test]
async fn unsupported_credential_path_releases_single_use_grant() {
    let fixture = Fixture::new();
    let expiry = std::time::Instant::now() + Duration::from_secs(2);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::TestConnection],
        valid_until: expiry,
    };
    let trust = Trust {
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let service = MqttObservationService::default();
    let mut connection = fixture.connection.clone();
    connection.username = "fixture-account".into();
    connection.credentials_ref = "fixture-credential-ref".into();
    let reference = service
        .issue(&connection, &trust, None, Some(500))
        .expect("reference");
    assert!(matches!(
        service.run(&trust, reference, &CancellationToken::new()),
        Err(AppError::ResourceUnsupported(_))
    ));
    assert!(service
        .pending
        .try_lock()
        .expect("grant map released")
        .is_empty());
    assert!(fixture.db.get_audit_logs(10).expect("audit").is_empty());
}

async fn assert_no_connect_after_recheck_timeout() {
    let (stream, mut broker) = duplex(1024);
    let (started, entered) = oneshot::channel();
    let started = Cell::new(Some(started));
    let deadline = Instant::now() + Duration::from_millis(250);
    let run = mqtt_protocol::run(
        async { Ok(stream) },
        Session {
            topic: None,
            username: "",
            password: None,
            budget: Budget {
                cancel: None,
                deadline,
                live: None,
            },
        },
        |_| {
            started
                .take()
                .expect("one check")
                .send(())
                .expect("authorization lookup entered");
            std::future::pending()
        },
        |_| panic!("no payload expected"),
    );
    tokio::pin!(run);
    tokio::select! {
        result = &mut run => panic!("authorization lookup was never entered: {result:?}"),
        entered = entered => entered.expect("authorization check"),
    };
    let result = tokio::time::timeout(Duration::from_secs(1), &mut run)
        .await
        .expect("bounded protocol shutdown");
    assert_eq!(result.end, End::Deadline);
    tokio::time::sleep_until(deadline).await;
    let mut outbound = Vec::new();
    tokio::time::timeout(Duration::from_secs(1), broker.read_to_end(&mut outbound))
        .await
        .expect("client stream released")
        .expect("read until EOF");
    assert!(outbound.is_empty());
}

#[tokio::test]
async fn blocked_authorization_recheck_cannot_write_connect() {
    assert_no_connect_after_recheck_timeout().await;
}

#[tokio::test]
async fn blocked_sync_dependency_is_never_acquired_by_observation() {
    let fixture = Fixture::new();
    let expiry = std::time::Instant::now() + Duration::from_secs(5);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::TestConnection],
        valid_until: expiry,
    };
    let trust = Trust {
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let service = MqttObservationService::default();

    let (entered, locked) = oneshot::channel();
    let (release, wait) = mpsc::channel();
    let db = Arc::clone(&fixture.db);
    let worker = std::thread::spawn(move || {
        // 模拟同步凭据后端卡在事务内。SQLite 复查和审计会共享被持有的连接锁。
        db.add_database_connection(
            "blocked fixture",
            0,
            "mqtt",
            "fixture.invalid",
            8883,
            "",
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
            DRIVER,
            "",
            "{}",
            None,
            |_| "blocked-fixture-ref".into(),
            |_| {
                entered.send(()).expect("SQLite lock acquired");
                wait.recv_timeout(Duration::from_secs(3))
                    .expect("release test worker");
                Err(AppError::Custom("roll back test transaction".into()))
            },
        )
    });
    locked.await.expect("synchronous dependency is blocked");
    let duration = Duration::from_millis(200);
    let start = Instant::now();
    let reference = service
        .issue(
            &fixture.connection,
            &trust,
            None,
            Some(duration.as_millis() as u64),
        )
        .expect("issue from in-memory configuration while SQLite is locked");
    let result = service.run(&trust, reference, &CancellationToken::new());
    assert!(matches!(result, Err(AppError::ResourceUnsupported(_))));
    assert!(start.elapsed() < duration);
    assert!(service
        .pending
        .try_lock()
        .expect("grant map released")
        .is_empty());
    assert_eq!(
        Arc::strong_count(&fixture.db),
        2,
        "only the fixture and its blocker own SQLite"
    );

    assert_no_connect_after_recheck_timeout().await;
    assert!(start.elapsed() >= duration);
    assert!(
        !worker.is_finished(),
        "simulated dependency remained blocked beyond deadline"
    );
    release.send(()).expect("release only the fixture's worker");
    assert!(worker.join().expect("fixture worker joined").is_err());

    assert_eq!(Arc::strong_count(&fixture.db), 1);
    assert!(fixture
        .db
        .get_audit_logs(10)
        .expect("audit accessible")
        .is_empty());
    let connections = fixture
        .db
        .get_all_database_connections()
        .expect("SQLite lock released");
    assert_eq!(connections.len(), 1, "temporary credential row rolled back");
    assert_eq!(
        connections[0].credentials_ref,
        fixture.connection.credentials_ref
    );
}
