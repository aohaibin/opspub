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
use crate::services::database_agent::host_audit::mqtt::Journal;

use crate::services::database_connection_ref::AuthorizationScope;

use super::*;
use crate::services::database_connection::mqtt_protocol::{self, Budget, End, Session};

const TOPIC: &str = "fixture/allowed";

#[path = "confirmation_tests.rs"]
mod confirmation_tests;

fn source() -> approval::Authority {
    approval::Authority::fixture(approval::Requirement::PerRequest)
}

// 从宿主接收的请求和测试指定的动作独立构造决定，不能直接把 Attempt 回显为批准。
fn reviewed(request: &MqttRequest, trust: &Trust<'_>, topic: Option<&str>) -> approval::Request {
    let authorization_expires_at =
        Instant::from_std(trust.subject.valid_until.min(trust.policy.valid_until));
    let (operation, target) = match topic {
        Some(name) => (
            ReadOperation::InspectObject,
            ReadTarget::object(TOPIC_SCOPE, name).expect("topic"),
        ),
        None => (ReadOperation::TestConnection, ReadTarget::Connection),
    };
    approval::Request {
        id: request.id(),
        subject: trust.subject.id.into(),
        audit_subject: trust.audit_subject,
        version: trust.version,
        operation,
        target,
        duration_ms: request.duration_ms(),
        authorization_expires_at,
        deadline: request.deadline().min(authorization_expires_at) - RETURN_RESERVE,
    }
}

// 旧夹具没有排队步骤，统一在签发前接收；涉及入口时间的测试显式分两步。
impl MqttObservationService {
    fn issue_now(
        &self,
        snapshot: &SavedSnapshot,
        trust: &Trust<'_>,
        topic: Option<String>,
        duration_ms: Option<u64>,
    ) -> Result<ConnectionRef, AppError> {
        self.issue(MqttRequest::receive(duration_ms)?, snapshot, trust, topic)
    }
}

struct Fixture {
    db: Arc<Database>,
    snapshot: SavedSnapshot,
    _authority: watch::Sender<Option<ConnectionVersion>>,
    live: BoundAuthority,
    version: ConnectionVersion,
    scope: AuthorizationScope,
}

impl Fixture {
    fn new() -> Self {
        Self::saved("fixture.invalid", 8883)
    }

    fn saved(host: &str, port: u16) -> Self {
        let db = Database::init(":memory:").expect("database");
        Self::with_db(db, host, port)
    }

    fn with_db(db: Database, host: &str, port: u16) -> Self {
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
                host,
                i32::from(port),
                "fixture-account",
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
                super::super::versioned_credential_account,
                |_| Ok(()),
            )
            .expect("fixture connection");
        let connection = saved_snapshot(&db, connection.id).expect("saved snapshot");
        let version = connection.version;
        let scope = AuthorizationScope::new(
            [ReadOperation::TestConnection, ReadOperation::InspectObject],
            [],
            [(TOPIC_SCOPE.into(), TOPIC.into())],
        )
        .expect("scope");
        let (authority, live) = connection.bind(Some(source())).expect("live snapshot");
        Self {
            db: Arc::new(db),
            snapshot: connection,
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

    fn credential(&self) -> PreparedCredential {
        let entry =
            keyring::Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
        super::super::write_password(&entry, SYNTHETIC).expect("mock credential");
        PreparedCredential::load(&self.snapshot, |reference| {
            assert!(reference.required && reference.owned);
            assert_eq!(reference.account, self.snapshot.connection.credentials_ref);
            super::super::read_password(&entry, true)
        })
        .expect("prepared")
    }

    fn edit(&self, rotate: bool) {
        let row = &self.snapshot.connection;
        let account = if rotate {
            super::super::versioned_credential_account(row.id)
        } else {
            row.credentials_ref.clone()
        };
        self.db
            .update_database_connection(
                row.id,
                "edited",
                0,
                "mqtt",
                &row.host,
                row.port,
                &row.username,
                "",
                0,
                false,
                "",
                "",
                false,
                "default",
                "message-queue",
                "native",
                &serde_json::to_string(&row.capabilities).expect("capabilities"),
                DRIVER,
                "",
                &account,
                &row.tls_config,
            )
            .expect("edit")
            .expect("existing row");
    }
}

#[test]
fn saved_change_during_preparation_rejects_password_and_late_binding() {
    for rotate in [false, true] {
        let fixture = Fixture::saved("127.0.0.1", 8883);
        let before = &fixture.snapshot;
        let result = PreparedCredential::load_saved(&fixture.db, before, |_| {
            fixture.edit(rotate);
            Ok(Some(DatabasePassword(SYNTHETIC.into())))
        });
        assert!(matches!(result, Err(AppError::ResourceAuthRequired(_))));
        assert!(!before.epoch.current());
        assert!(before.bind(Some(source())).is_err());
        let after = saved_snapshot(&fixture.db, fixture.version.id).expect("fresh");
        assert!(after.version.config_generation > before.version.config_generation);
        assert_eq!(
            after.version.credential_generation > before.version.credential_generation,
            rotate
        );
        assert!(after.epoch.current());
    }
}

#[tokio::test]
async fn saved_restore_same_versions_never_revives_approval_grant_or_credential() {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("restore.db");
    let db = Database::init(path.to_str().expect("path")).expect("db");
    let fixture = Fixture::with_db(db, "127.0.0.1", 8883);
    let backup = fixture.db.export_snapshot().expect("backup");
    let expiry = std::time::Instant::now() + Duration::from_secs(120);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::TestConnection],
        valid_until: expiry,
    };
    let trust = Trust {
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let service = MqttObservationService::default();
    let old = &fixture.snapshot;
    let credential = fixture.credential();
    let received = MqttRequest::receive(Some(MAX_MS)).expect("receive");
    let original = reviewed(&received, &trust, None);
    let confirmation = approval::Confirmation::fixture(original.clone(), trust.live);
    let reference = service.issue(received, old, &trust, None).expect("old");
    // 只改工作区的其他数据。ID、配置、凭据及两个 SQLite 版本始终完全相同。
    fixture.db.set_config("fixture", "newer").expect("newer");
    fixture.db.restore_snapshot(&backup).expect("restore");
    let fresh = saved_snapshot(&fixture.db, fixture.version.id).expect("restored");
    assert!(fresh.version == old.version);
    assert!(validate_broker(&fresh.connection, false).expect("broker") == credential.broker);
    assert!(old.bind(Some(source())).is_err());
    assert!(PreparedCredential::load_saved(&fixture.db, old, |_| panic!("old read")).is_err());
    assert!(service.issue_now(old, &trust, None, None).is_err());
    assert!(service.issue_now(&fresh, &trust, None, None).is_err());
    assert!(matches!(
        service
            .run(&trust, reference, &CancellationToken::new(), None)
            .await,
        Err(AppError::ResourceAuthRequired(_))
    ));

    let (_authority, live) = fresh.bind(Some(source())).expect("rebind");
    let new_trust = Trust {
        live: &live,
        ..trust
    };
    // 即便逐项复刻请求编号和时限，恢复前的确认证明也不属于新授权实例。
    assert!(!confirmation.consume(&original, new_trust.live));
    assert!(service.issue_now(old, &new_trust, None, None).is_err());
    let reference = service
        .issue_now(&fresh, &new_trust, None, None)
        .expect("reissue");
    let next = PreparedCredential::load_saved(&fixture.db, &fresh, |_| {
        Ok(Some(DatabasePassword(SYNTHETIC.into())))
    })
    .expect("reprepare");
    let grants = service.pending.lock().expect("pending");
    let grant = grants.get(&String::from(reference)).expect("live grant");
    assert!(!credential.matches(grant));
    assert!(next.matches(grant));
}

#[test]
fn saved_snapshot_checks_both_generations_before_credential_access() {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let version = fixture.version;
    for stale in [
        ConnectionVersion {
            config_generation: NonZeroU64::MAX,
            ..version
        },
        ConnectionVersion {
            credential_generation: NonZeroU64::MAX,
            ..version
        },
    ] {
        let mut stale_snapshot = fixture.snapshot.clone();
        stale_snapshot.version = stale;
        assert!(matches!(
            PreparedCredential::load_saved(&fixture.db, &stale_snapshot, |_| panic!("stale read")),
            Err(AppError::ResourceAuthRequired(_))
        ));
    }
    let read = Cell::new(false);
    let result = PreparedCredential::load_saved(&fixture.db, &fixture.snapshot, |reference| {
        assert_eq!(
            reference.account,
            fixture.snapshot.connection.credentials_ref
        );
        read.set(true);
        Ok(None)
    });
    assert!(read.get() && result.is_err());
}

#[tokio::test]
async fn saved_edit_after_collection_receipt_prevents_delivery() {
    let _serial = AUDIT_FIXTURE.lock().await;
    let dir = tempfile::tempdir().expect("temp");
    let mut journal = Journal::open(&dir.path().join("audit.sqlite")).expect("journal");
    for edit in [false, true] {
        let fixture = Fixture::saved("127.0.0.1", 8883);
        let id = Uuid::new_v4();
        let (pending, permit) = journal
            .begin(id, 1, fixture.version.id, ReadOperation::InspectObject)
            .expect("begin");
        let (terminal, rx) = oneshot::channel();
        let budget = Budget {
            cancel: None,
            deadline: Instant::now() + Duration::from_secs(30),
            live: Some(&fixture.live.host),
            epoch: Some(&fixture.live.epoch),
        };
        let mut collected = Observation::ended(End::MessageLimit);
        collected.subscribed = true;
        collected
            .messages
            .push(mqtt_protocol::Message::Binary { byte_length: 1 });
        collected.raw_bytes = 1;
        let finish =
            MqttObservationService::finish(id, budget, permit, terminal, collected, || {
                budget.check().map_err(|_| denied())
            });
        let host = async {
            let terminal = rx.await.expect("terminal");
            assert_eq!(terminal.collection, Ok(()));
            assert!(terminal.summary.contains("count=1 bytes=1"));
            let receipt = pending.finish(terminal.collection).expect("persist");
            assert!(terminal.persisted.send(receipt).is_ok());
            // 在交还执行权前改配，确保回执与撤权同时就绪。
            if edit {
                fixture.edit(false);
            }
        };
        let (outcome, ()) = tokio::join!(finish, host);
        if edit {
            assert!(outcome.is_err());
        } else {
            assert_eq!(outcome.expect("deliver").messages.len(), 1);
        }
    }
}

#[tokio::test]
async fn saved_delete_wakes_stalled_admission_without_host_reply() {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let db = Arc::clone(&fixture.db);
    let id = fixture.version.id;
    let (attempt, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let expiry = std::time::Instant::now() + Duration::from_secs(60);
        let policy = fixture.policy(expiry);
        let subject = AuthenticatedSubject {
            id: policy.subject_id,
            permissions: &[ReadOperation::TestConnection],
            valid_until: expiry,
        };
        let trust = Trust {
            audit_subject: 1,
            subject: &subject,
            policy: &policy,
            version: fixture.version,
            live: &fixture.live,
        };
        let service = MqttObservationService::default();
        let reference = service
            .issue_now(&fixture.snapshot, &trust, None, Some(MAX_MS))
            .expect("reference");
        let (tls, _) = tls_pair();
        service
            .run(
                &trust,
                reference,
                &CancellationToken::new(),
                Some(Host { tls: &tls, attempt }),
            )
            .await
    });
    let waiting = rx.await.expect("admission");
    assert!(!waiting.approved.is_closed());
    assert!(db.delete_database_connection(id).expect("delete"));
    assert!(matches!(
        timeout(Duration::from_secs(2), task)
            .await
            .expect("wake")
            .expect("task"),
        Err(AppError::ResourceAuthRequired(_))
    ));
    assert!(waiting.approved.is_closed());
    assert!(saved_snapshot(&db, id).is_err());
}

#[tokio::test]
async fn saved_rotation_wakes_waiting_protocol_and_discards_buffered_message() {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let live = fixture.live.clone();
    let (client, mut stream) = duplex(1024);
    let (seen, received) = oneshot::channel();
    // 单独任务等待下一帧，没有宿主通知或对端写入可代替 DAO 撤权唤醒它。
    let task = tokio::spawn(async move {
        let seen = Mutex::new(Some(seen));
        mqtt_protocol::run(
            async { Ok(client) },
            Session {
                topic: Some(TOPIC),
                username: "fixture-account",
                password: Some(SYNTHETIC),
                budget: Budget {
                    cancel: None,
                    deadline: Instant::now() + Duration::from_secs(30),
                    live: Some(&live.host),
                    epoch: Some(&live.epoch),
                },
            },
            |active| async move { active.check() },
            |_| {
                seen.lock()
                    .expect("seen")
                    .take()
                    .expect("one message")
                    .send(())
                    .expect("seen");
                Ok("[REDACTED]".into())
            },
        )
        .await
    });
    timeout(Duration::from_secs(2), async {
        send_fixture_frames(&mut stream, true).await;
        received.await.expect("projected");
        fixture.edit(true);
        let result = task.await.expect("protocol");
        assert_eq!(result.end, End::AuthorizationChanged);
        assert!(result.subscribed && result.disconnected_cleanly);
        assert!(result.messages.is_empty() && result.raw_bytes == 0);
        assert!(matches!(
            next_packet(&mut stream).await,
            Packet::Disconnect(_)
        ));
    })
    .await
    .expect("wake before protocol deadline");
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
        audit_subject: 1,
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
            .issue_now(&fixture.snapshot, &trust, Some(topic.into()), None)
            .is_err());
    }
    assert!(service
        .issue_now(&fixture.snapshot, &trust, Some(TOPIC.into()), Some(30_001))
        .is_err());
    assert!(service
        .issue_now(&fixture.snapshot, &trust, Some(TOPIC.into()), None)
        .is_ok());
    let mut no_read = fixture.snapshot.clone();
    no_read.connection.capabilities.execute_read = false;
    assert!(service
        .issue_now(&no_read, &trust, Some(TOPIC.into()), None)
        .is_err());
    assert!(service.issue_now(&no_read, &trust, None, None).is_ok());
    no_read.connection.capabilities.test_connection = false;
    assert!(service.issue_now(&no_read, &trust, None, None).is_err());
}

#[tokio::test]
async fn hostname_without_bounded_dns_never_requests_approval_or_credentials() {
    let fixture = Fixture::new();
    let expiry = std::time::Instant::now() + Duration::from_secs(5);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::TestConnection, ReadOperation::InspectObject],
        valid_until: expiry,
    };
    let trust = Trust {
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let service = MqttObservationService::default();
    let (tls, _) = tls_pair();
    assert!(PreparedCredential::load(&fixture.snapshot, |_| {
        panic!("no credential lookup for unresolved hostname")
    })
    .is_err());
    for topic in [None, Some(TOPIC.into())] {
        let reference = service
            .issue_now(&fixture.snapshot, &trust, topic, None)
            .expect("issue");
        let (attempt, rx) = oneshot::channel();
        let result = service
            .run(
                &trust,
                reference,
                &CancellationToken::new(),
                Some(Host { tls: &tls, attempt }),
            )
            .await;
        assert!(matches!(result, Err(AppError::ResourceUnsupported(_))));
        assert!(rx.await.is_err());
        assert!(service.pending.try_lock().expect("pending").is_empty());
    }
}

#[tokio::test]
async fn received_request_expiring_before_issue_leaves_no_grant_or_approval() {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let service = MqttObservationService::default();
    let request = MqttRequest::receive(Some(200)).expect("minimum budget");
    let expiry = std::time::Instant::now() + Duration::from_secs(15);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::TestConnection],
        valid_until: expiry,
    };
    let trust = Trust {
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    tokio::time::sleep_until(request.deadline()).await;
    assert!(matches!(
        service.issue(request, &fixture.snapshot, &trust, None),
        Err(AppError::ResourceAuthRequired(_))
    ));
    assert!(service.pending.try_lock().expect("pending").is_empty());

    // 仍在总时限内，但已到审计和断开预留。不得发审批或触碰传输。
    let request = MqttRequest::receive(Some(800)).expect("request");
    let stop = request.deadline()
        - RETURN_RESERVE
        - Duration::from_millis(200)
        - mqtt_protocol::DISCONNECT_BUDGET;
    let reference = service
        .issue(request, &fixture.snapshot, &trust, None)
        .expect("issue");
    {
        let pending = service.pending.try_lock().expect("pending");
        let grant = pending.values().next().expect("one grant");
        assert!(grant.can_start(stop - Duration::from_nanos(1)));
        assert!(!grant.can_start(stop));
    }
    let (tls, _) = tls_pair();
    let (attempt, rx) = oneshot::channel();
    tokio::time::sleep_until(stop).await;
    let result = service
        .run_with_transport::<tokio::io::DuplexStream, _>(
            &trust,
            reference,
            &CancellationToken::new(),
            Some(Host { tls: &tls, attempt }),
            |_, _, _| async { panic!("expired request opened transport") },
        )
        .await;
    assert!(matches!(result, Err(AppError::ResourceAuthRequired(_))));
    assert!(rx.await.is_err());
    assert!(service.pending.try_lock().expect("pending").is_empty());
}

#[test]
fn received_request_validates_duration_before_issuance() {
    for ms in [0, 199, MAX_MS + 1, u64::MAX] {
        assert!(matches!(
            MqttRequest::receive(Some(ms)),
            Err(AppError::ResourceInvalidConfig(_))
        ));
    }
    for ms in [None, Some(200), Some(MAX_MS)] {
        let request = MqttRequest::receive(ms).expect("valid");
        let duration = ms.unwrap_or(DEFAULT_MS);
        assert_eq!(request.duration_ms(), duration);
        assert_eq!(
            request.deadline() - request.started_at,
            Duration::from_millis(duration)
        );
        assert_ne!(request.id(), MqttRequest::receive(ms).expect("next").id());
    }
}

#[tokio::test]
async fn changed_audit_subject_or_late_redemption_cannot_request_approval() {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let expiry = std::time::Instant::now() + Duration::from_secs(5);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::TestConnection],
        valid_until: expiry,
    };
    let trust = Trust {
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let service = MqttObservationService::default();
    let invalid = Trust {
        audit_subject: 0,
        ..trust
    };
    assert!(service
        .issue_now(&fixture.snapshot, &invalid, None, None)
        .is_err());
    let reference = service
        .issue_now(&fixture.snapshot, &trust, None, None)
        .expect("issue");
    let changed = Trust {
        audit_subject: 2,
        ..trust
    };
    assert!(matches!(
        service
            .run(&changed, reference, &CancellationToken::new(), None)
            .await,
        Err(AppError::ResourceAuthRequired(_))
    ));
    let (tls, _) = tls_pair();
    let (attempt, rx) = oneshot::channel();
    let reference = service
        .issue_now(&fixture.snapshot, &trust, None, Some(200))
        .expect("issue");
    tokio::time::sleep(Duration::from_millis(210)).await;
    assert!(service
        .run(
            &trust,
            reference,
            &CancellationToken::new(),
            Some(Host { tls: &tls, attempt })
        )
        .await
        .is_err());
    assert!(rx.await.is_err());
}

#[tokio::test]
async fn saved_mqtt_cannot_enter_generic_probe_or_sql_when_host_unavailable() {
    let fixture = Fixture::new();
    let id = fixture.version.id;
    use super::super::DatabaseConnectionService;
    assert!(matches!(
        DatabaseConnectionService::test_saved(&fixture.db, id).await,
        Err(AppError::ResourceUnsupported(_))
    ));
    assert!(matches!(
        DatabaseConnectionService::execute_query(
            &fixture.db,
            crate::models::DatabaseQueryRequest {
                connection_id: id,
                sql: "SELECT 1".into(),
                database_name: None,
            }
        ),
        Err(AppError::ResourceUnsupported(_))
    ));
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
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let new_generation = NonZeroU64::MAX;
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
            .issue_now(&fixture.snapshot, &trust, Some(TOPIC.into()), None)
            .expect("reference");
        let changed = ResourcePolicy {
            connection: version,
            ..fixture.policy(expiry)
        };
        let changed = Trust {
            audit_subject: 1,
            subject: &subject,
            policy: &changed,
            version,
            live: &fixture.live,
        };
        let result = service
            .run(&changed, reference, &CancellationToken::new(), None)
            .await;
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
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let reference = service
        .issue_now(&fixture.snapshot, &trust, Some(TOPIC.into()), None)
        .expect("reference");
    let handle = String::from(reference);
    let cancel = CancellationToken::new();
    let result = service
        .run(&trust, reference, &cancel, None)
        .await
        .expect_err("unsupported observation");
    assert!(matches!(result, AppError::ResourceUnsupported(_)));
    assert!(!result.to_string().contains(TOPIC));
    assert!(!result.to_string().contains(&handle));
    let replay = ConnectionRef::try_from(handle).expect("reference");
    assert!(matches!(
        service.run(&trust, replay, &cancel, None).await,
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
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let reference = service
        .issue_now(&fixture.snapshot, &trust, None, None)
        .expect("reference");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = service.run(&trust, reference, &cancel, None).await;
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
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let service = MqttObservationService::default();
    let mut snapshot = fixture.snapshot.clone();
    snapshot.connection.username = "fixture-account".into();
    snapshot.connection.credentials_ref = "fixture-credential-ref".into();
    let reference = service
        .issue_now(&snapshot, &trust, None, Some(500))
        .expect("reference");
    assert!(matches!(
        service
            .run(&trust, reference, &CancellationToken::new(), None)
            .await,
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
                epoch: None,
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
        audit_subject: 1,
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
        .issue_now(
            &fixture.snapshot,
            &trust,
            None,
            Some(duration.as_millis() as u64),
        )
        .expect("issue from in-memory configuration while SQLite is locked");
    let result = service
        .run(&trust, reference, &CancellationToken::new(), None)
        .await;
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
    // 用桌面命令实际调用的服务对照。锁仍被占用时，取消即释放读取方的全部引用。
    let probe =
        super::super::DatabaseConnectionService::test_saved(&fixture.db, fixture.version.id);
    let waiting = Instant::now();
    assert!(timeout(duration, probe).await.is_err());
    assert!(!worker.is_finished());
    assert_eq!(Arc::strong_count(&fixture.db), 2);
    assert_eq!(Arc::weak_count(&fixture.db), 0);
    eprintln!(
        "MQTT desktop saved probe waiting_for_sqlite_ms={} budget_ms=200 owners_while_locked={}",
        waiting.elapsed().as_millis(),
        Arc::strong_count(&fixture.db)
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
        fixture.snapshot.connection.credentials_ref
    );
}

const SYNTHETIC: &str = "synthetic-mqtt-fixture";
use bytes::BytesMut;
use rumqttc::v5::mqttbytes::{
    v5::{Packet, RetainForwardRule},
    QoS,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::{
    io::{AsyncRead, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

fn tls_pair() -> (PreparedTls, tokio_rustls::TlsAcceptor) {
    let cert = CertificateDer::from(include_bytes!("../consul_fixture/loopback.der").to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        include_bytes!("../consul_fixture/key.der").to_vec(),
    ));
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(
            include_bytes!("../consul_fixture/cert.der").to_vec(),
        ))
        .expect("test root");
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("versions")
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .expect("fixture TLS");
    (
        PreparedTls::fixture(roots).expect("TLS client"),
        tokio_rustls::TlsAcceptor::from(Arc::new(config)),
    )
}

#[tokio::test]
async fn tls_preserves_original_sni_and_rejects_an_ip_only_certificate() {
    // 只给 TLS 层注入回环地址，不发 DNS 查询。证书只有 127.0.0.1 的 IP SAN。
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("local");
    let address = listener.local_addr().expect("local address");
    let (tls, acceptor) = tls_pair();
    let name = ServerName::try_from("fixture.invalid").expect("DNS name");
    let server = async {
        let (tcp, _) = listener.accept().await.expect("accepted");
        let hello = tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tcp)
            .await
            .expect("ClientHello");
        assert_eq!(hello.client_hello().server_name(), Some("fixture.invalid"));
        assert!(hello
            .into_stream(Arc::clone(acceptor.config()))
            .await
            .is_err());
    };
    let (client, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(mqtt_protocol::connect_tls(&tls, address, name), server)
    })
    .await
    .expect("bounded handshake");
    assert!(matches!(client, Err(End::TlsError)));
}

async fn next_packet(stream: &mut (impl AsyncRead + Unpin)) -> Packet {
    // 这些夹具的出站控制包均只需要一个长度字节。
    let mut header = [0; 2];
    stream.read_exact(&mut header).await.expect("packet header");
    assert!(header[1] < 128);
    let mut frame = BytesMut::from(&header[..]);
    frame.resize(2 + usize::from(header[1]), 0);
    stream.read_exact(&mut frame[2..]).await.expect("frame");
    Packet::read(&mut frame, None).expect("MQTT packet")
}

async fn serve(listener: &TcpListener, tls: tokio_rustls::TlsAcceptor, observe: bool) {
    let (tcp, _) = listener.accept().await.expect("loopback");
    let mut stream = tls.accept(tcp).await.expect("TLS");
    send_fixture_frames(&mut stream, observe).await;
    assert!(matches!(
        next_packet(&mut stream).await,
        Packet::Disconnect(_)
    ));
}

async fn send_fixture_frames(
    mut stream: impl AsyncRead + tokio::io::AsyncWrite + Unpin,
    observe: bool,
) {
    let Packet::Connect(connect, None, Some(login)) = next_packet(&mut stream).await else {
        panic!("expected authenticated CONNECT without will")
    };
    assert!(connect.clean_start);
    assert!(login.username == "fixture-account" && login.password == SYNTHETIC);
    stream
        .write_all(&[0x20, 3, 0, 0, 0])
        .await
        .expect("connack");
    if observe {
        let Packet::Subscribe(sub) = next_packet(&mut stream).await else {
            panic!("missing subscription")
        };
        assert_eq!(sub.filters.len(), 1);
        let filter = &sub.filters[0];
        assert_eq!(filter.path, TOPIC);
        assert_eq!(filter.qos, QoS::AtMostOnce);
        assert_eq!(filter.retain_forward_rule, RetainForwardRule::Never);
        let mut frames = vec![
            0x90,
            4,
            0,
            1,
            0,
            0,
            0x30,
            (3 + TOPIC.len() + SYNTHETIC.len()) as u8,
            0,
            TOPIC.len() as u8,
        ];
        frames.extend_from_slice(TOPIC.as_bytes());
        frames.push(0);
        frames.extend_from_slice(SYNTHETIC.as_bytes());
        stream.write_all(&frames).await.expect("suback and publish");
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Probe,
    Observe,
    NoApproval,
    FailedFirstWrite,
    MismatchedPermit,
    WrongSubject,
    ForeignReceipt,
    WrongCollection,
    WrongCredential,
    NoTerminal,
    Revoke,
    StalledAdmission,
    StalledTerminal,
}

// 文件库使用 FULL 同步落盘。不同测试的磁盘夹具串行，避免互相占用计时窗口。
static AUDIT_FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn received_request_keeps_id_and_deadline_through_audit_and_delivery() {
    let _serial = AUDIT_FIXTURE.lock().await;
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let service = MqttObservationService::default();
    let (tls, _) = tls_pair();
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("audit.sqlite");
    for late in [false, true] {
        let mut journal = Journal::open(&path).expect("journal");
        let credential = fixture.credential();
        let request = MqttRequest::receive(None).expect("receive");
        let id = request.id();
        let deadline = request.deadline();
        // 模拟先排队再从已预置的快照建立信任，不能从 issue 重新计时。
        tokio::time::sleep(Duration::from_millis(100)).await;
        let expiry = std::time::Instant::now() + Duration::from_secs(60);
        let policy = fixture.policy(expiry);
        let subject = AuthenticatedSubject {
            id: policy.subject_id,
            permissions: &[ReadOperation::TestConnection],
            valid_until: expiry,
        };
        let trust = Trust {
            audit_subject: 1,
            subject: &subject,
            policy: &policy,
            version: fixture.version,
            live: &fixture.live,
        };
        let confirmation =
            approval::Confirmation::fixture(reviewed(&request, &trust, None), trust.live);
        let reference = service
            .issue(request, &fixture.snapshot, &trust, None)
            .expect("issue");
        let (attempt, rx) = oneshot::channel();
        let cancel = CancellationToken::new();
        let (client, mut stream) = duplex(1024);
        let run = service.run_with_transport(
            &trust,
            reference,
            &cancel,
            Some(Host { tls: &tls, attempt }),
            |_, _, _| async move { Ok(client) },
        );
        tokio::pin!(run);
        let host = async {
            let attempt = rx.await.expect("attempt");
            assert_eq!(attempt.request.id, id);
            assert_eq!(attempt.request.deadline, deadline - RETURN_RESERVE);
            assert_eq!(attempt.request.duration_ms, DEFAULT_MS);
            assert!(attempt.audit_command.contains(&format!("request={id} ")));
            let (pending, permit) = journal
                .begin(
                    attempt.request.id,
                    attempt.request.audit_subject,
                    attempt.request.version.id,
                    ReadOperation::TestConnection,
                )
                .expect("begin");
            let (terminal, rx) = oneshot::channel();
            assert!(attempt
                .approved
                .send(Approved {
                    confirmation,
                    permit,
                    credential,
                    terminal
                })
                .is_ok());
            send_fixture_frames(&mut stream, false).await;
            assert!(matches!(
                next_packet(&mut stream).await,
                Packet::Disconnect(_)
            ));
            let terminal = rx.await.expect("terminal");
            assert_eq!(terminal.id, id);
            assert_eq!(terminal.deadline, deadline - RETURN_RESERVE);
            assert_eq!(terminal.collection, Ok(()));
            let receipt = pending.finish(terminal.collection).expect("persist");
            (terminal.persisted, receipt)
        };
        let (persisted, receipt) = tokio::select! {
            result = &mut run => panic!("returned before receipt: {result:?}"),
            ready = host => ready,
        };
        if late {
            // 暂停轮询交付方，让有效回执与原截止同时就绪，复现宿主调度延误。
            tokio::time::sleep_until(deadline).await;
        }
        assert!(persisted.send(receipt).is_ok());
        let result = run.await;
        if late {
            assert!(matches!(result, Err(AppError::ResourceUnsupported(_))));
        } else {
            assert_eq!(result.expect("deliver").end, End::Probed);
        }
        drop(journal);
        let status: String = rusqlite::Connection::open(&path)
            .expect("reopen")
            .query_row(
                "SELECT result_category FROM host_audit_attempt WHERE request_id = ?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .expect("audit row for original request");
        assert_eq!(status, "collected");
    }
}

async fn exercise(mode: Mode, ms: u64) -> Result<Observation, AppError> {
    let _serial = if mode == Mode::StalledAdmission {
        None
    } else {
        Some(AUDIT_FIXTURE.lock().await)
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("loopback");
    let fixture = Fixture::saved("127.0.0.1", listener.local_addr().expect("address").port());
    let directory = tempfile::tempdir().expect("audit directory");
    let path = directory.path().join("host.sqlite");
    if mode == Mode::FailedFirstWrite {
        drop(Journal::open(&path).expect("schema"));
        rusqlite::Connection::open(&path)
            .expect("fixture")
            .execute_batch(
                "CREATE TRIGGER fail_first BEFORE INSERT ON host_audit_attempt
             BEGIN SELECT RAISE(ABORT,'synthetic audit fault'); END;",
            )
            .expect("inject failure");
    }
    let mut journal = Journal::open(&path).expect("durable host");
    let (tls, acceptor) = tls_pair();
    let expiry = std::time::Instant::now() + Duration::from_secs(45);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::TestConnection, ReadOperation::InspectObject],
        valid_until: expiry,
    };
    let trust = Trust {
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let service = MqttObservationService::default();
    let observe = !matches!(mode, Mode::Probe | Mode::ForeignReceipt);
    let mut credential = fixture.credential();
    if mode == Mode::WrongCredential {
        credential.broker.host = "192.0.2.1".into();
    }
    let (attempt, request) = oneshot::channel::<Attempt>();
    let cancel = CancellationToken::new();
    let start = Instant::now();
    let received = MqttRequest::receive(Some(ms)).expect("receive");
    let confirmation = approval::Confirmation::fixture(
        reviewed(&received, &trust, observe.then_some(TOPIC)),
        trust.live,
    );
    let reference = service
        .issue(
            received,
            &fixture.snapshot,
            &trust,
            observe.then(|| TOPIC.into()),
        )
        .expect("authorized");
    let run = service.run(
        &trust,
        reference,
        &cancel,
        Some(Host { tls: &tls, attempt }),
    );
    let host = async {
        let attempt = request.await.expect("attempt");
        assert!(attempt.request.version == fixture.version);
        assert_eq!(attempt.request.subject, subject.id);
        assert_eq!(attempt.request.audit_subject, trust.audit_subject);
        assert_eq!(attempt.request.duration_ms, ms);
        assert_eq!(
            attempt.request.target,
            if observe {
                ReadTarget::object(TOPIC_SCOPE, TOPIC).expect("object")
            } else {
                ReadTarget::Connection
            }
        );
        assert!(!attempt.audit_command.contains(TOPIC));
        assert!(attempt.audit_command.contains(&format!("budget_ms={ms}")));
        if mode == Mode::NoApproval {
            drop(attempt);
            return;
        }
        if mode == Mode::StalledAdmission {
            let mut sender = attempt.approved;
            drop(credential);
            sender.closed().await;
            return;
        }
        // 仅在合成探测中验证现有 AuditService 的入库内容，不能据此放开同步生产调用。
        let audit = |status: &str| {
            crate::services::audit::AuditService::add_log(
                &fixture.db,
                "mqtt",
                &attempt.audit_command,
                "fixture",
                status,
            )
            .expect("in-memory audit")
        };
        if mode == Mode::Probe {
            audit("attempt");
        }
        let action = if observe {
            ReadOperation::InspectObject
        } else {
            ReadOperation::TestConnection
        };
        let write_start = Instant::now();
        let admission = journal.begin(
            attempt.request.id,
            attempt.request.audit_subject + i64::from(mode == Mode::WrongSubject),
            attempt.request.version.id + i64::from(mode == Mode::MismatchedPermit),
            action,
        );
        eprintln!(
            "MQTT attempt write_ms={}",
            write_start.elapsed().as_millis()
        );
        if mode == Mode::FailedFirstWrite {
            assert!(admission.is_err());
            drop(attempt.approved);
            return;
        }
        let (pending, permit) = admission.expect("durable attempt");
        let (terminal, rx) = oneshot::channel();
        assert!(attempt
            .approved
            .send(Approved {
                confirmation,
                permit,
                credential,
                terminal
            })
            .is_ok());
        if matches!(mode, Mode::MismatchedPermit | Mode::WrongSubject) {
            assert!(rx.await.is_err());
            return;
        }
        let terminal = rx.await.expect("terminal");
        assert_eq!(terminal.id, attempt.request.id);
        assert_eq!(terminal.deadline, attempt.request.deadline);
        assert!(!terminal.summary.contains(SYNTHETIC));
        assert!(terminal.summary.starts_with("phase=collection "));
        assert!(!terminal.summary.contains("deliver"));
        if mode == Mode::WrongCredential {
            assert!(terminal.summary.contains("credential_unavailable"));
        } else if observe {
            assert!(
                terminal.summary.contains("end=deadline count=1"),
                "{}",
                terminal.summary
            );
        } else if mode == Mode::Probe {
            assert!(terminal.summary.contains("end=probed count=0"));
            audit(&terminal.summary);
            let rows = fixture.db.get_audit_logs(3).expect("audit rows");
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().any(|row| row.result == "attempt"));
            assert!(rows.iter().any(|row| row.result == terminal.summary));
            for row in rows {
                assert!(
                    !row.command.contains(SYNTHETIC) && !row.command.contains("fixture-account")
                );
            }
        }
        match mode {
            Mode::ForeignReceipt => {
                // 即便 ID、主体、动作和采集结果完全一致，另一个库的成功回执也不能放行。
                assert_eq!(terminal.collection, Ok(()));
                let mut other =
                    Journal::open(&directory.path().join("other.sqlite")).expect("other");
                let (foreign, _) = other
                    .begin(
                        attempt.request.id,
                        attempt.request.audit_subject,
                        attempt.request.version.id,
                        action,
                    )
                    .expect("other begin");
                let receipt = foreign.finish(terminal.collection).expect("other finish");
                assert!(terminal.persisted.send(receipt).is_ok());
            }
            Mode::WrongCollection => {
                assert_eq!(terminal.collection, Ok(()));
                let receipt = pending
                    .finish(Err(FailureCategory::Denied))
                    .expect("denial");
                assert!(terminal.persisted.send(receipt).is_ok());
            }
            Mode::NoTerminal => drop(terminal.persisted),
            Mode::StalledTerminal => {
                let mut sender = terminal.persisted;
                sender.closed().await;
            }
            _ => {
                let write_start = Instant::now();
                let receipt = pending
                    .finish(terminal.collection)
                    .expect("collection persisted");
                eprintln!(
                    "MQTT collection write_ms={}",
                    write_start.elapsed().as_millis()
                );
                assert!(terminal.persisted.send(receipt).is_ok());
                if mode == Mode::Revoke {
                    // 回执已发，交付前撤权。持久采集事实不应宣称已交付。
                    fixture._authority.send(None).expect("revoke");
                }
            }
        }
    };
    let offline = matches!(
        mode,
        Mode::NoApproval
            | Mode::WrongCredential
            | Mode::StalledAdmission
            | Mode::MismatchedPermit
            | Mode::WrongSubject
            | Mode::FailedFirstWrite
    );
    let broker = async {
        if !offline {
            serve(&listener, acceptor, observe).await;
        }
    };
    let (outcome, (), ()) = timeout(Duration::from_millis(ms + 1500), async {
        tokio::join!(run, host, broker)
    })
    .await
    .expect("bounded session");
    let elapsed = start.elapsed();
    drop(journal);
    if matches!(
        mode,
        Mode::Revoke | Mode::Observe | Mode::Probe | Mode::WrongCredential
    ) {
        let conn = rusqlite::Connection::open(&path).expect("reopen");
        let result: String = conn
            .query_row(
                "SELECT result_category FROM host_audit_attempt",
                [],
                |row| row.get(0),
            )
            .expect("terminal row");
        assert_eq!(
            result,
            if mode == Mode::WrongCredential {
                "authentication_failed"
            } else {
                "collected"
            }
        );
    }
    if matches!(mode, Mode::StalledAdmission | Mode::StalledTerminal) {
        assert!(elapsed >= Duration::from_millis(ms) - RETURN_RESERVE);
        assert!(elapsed < Duration::from_millis(ms));
        eprintln!(
            "MQTT receipt timeout budget_ms={ms} elapsed_ms={}",
            elapsed.as_millis()
        );
    }
    assert!(
        timeout(Duration::from_millis(20), listener.accept())
            .await
            .is_err(),
        "unexpected connect or retry"
    );
    assert!(service.pending.try_lock().expect("released").is_empty());
    outcome
}

#[tokio::test]
async fn approved_tls_probe_and_exact_subscription_require_audit_receipts() {
    let probe = exercise(Mode::Probe, 8000).await.expect("probe");
    assert!(probe.connected && !probe.subscribed && probe.disconnected_cleanly);
    assert_eq!(probe.end, End::Probed);
    let result = exercise(Mode::Observe, 8000).await.expect("observation");
    assert!(result.connected && result.subscribed && result.disconnected_cleanly);
    assert_eq!(result.messages.len(), 1);
    assert_eq!(result.raw_bytes, SYNTHETIC.len());
    let output = serde_json::to_string(&result).expect("projection");
    for value in [SYNTHETIC, TOPIC, "fixture-account", "database-"] {
        assert!(!output.contains(value));
    }
}

#[tokio::test]
async fn no_approval_wrong_credential_or_missing_audit_proof_makes_zero_connections() {
    for mode in [
        Mode::NoApproval,
        Mode::FailedFirstWrite,
        Mode::WrongCredential,
        Mode::MismatchedPermit,
        Mode::WrongSubject,
    ] {
        assert!(exercise(mode, 5000).await.is_err());
    }
}

#[tokio::test]
async fn mismatched_collection_or_other_journal_cannot_release_data() {
    for mode in [Mode::ForeignReceipt, Mode::WrongCollection] {
        assert!(matches!(
            exercise(mode, 8000).await,
            Err(AppError::ResourceUnsupported(_))
        ));
    }
}

#[tokio::test]
async fn missing_terminal_or_revocation_before_delivery_discards_results() {
    for mode in [Mode::NoTerminal, Mode::Revoke] {
        assert!(exercise(mode, 8000).await.is_err());
    }
}

#[tokio::test]
async fn both_host_waits_share_the_original_deadline() {
    for (mode, ms) in [(Mode::StalledAdmission, 900), (Mode::StalledTerminal, 4000)] {
        assert!(exercise(mode, ms).await.is_err());
    }
}

#[tokio::test]
async fn startup_recovery_failure_keeps_journal_closed_and_preserves_cleanup() {
    let _serial = AUDIT_FIXTURE.lock().await;
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("startup.sqlite");
    let id = Uuid::new_v4();
    let action = ReadOperation::InspectObject;
    {
        let mut journal = Journal::open(&path).expect("journal");
        let (pending, _) = journal.begin(id, 1, 1, action).expect("attempt");
        drop(pending);
    }
    // 模拟启动时不能将孤立首写标成中断。修复写入故障后仍须等待真实清理确认。
    rusqlite::Connection::open(&path)
        .expect("fixture")
        .execute_batch(
            "CREATE TRIGGER fail_recovery BEFORE UPDATE ON host_audit_attempt
         BEGIN SELECT RAISE(ABORT,'synthetic recovery fault'); END;",
        )
        .expect("inject failure");
    assert!(Journal::open(&path).is_err());
    rusqlite::Connection::open(&path)
        .expect("repair")
        .execute_batch("DROP TRIGGER fail_recovery")
        .expect("repair");
    let mut journal = Journal::open(&path).expect("restart");
    assert!(journal.begin(Uuid::new_v4(), 1, 1, action).is_err());
    let ids = journal.recover().expect("pending");
    assert_eq!(ids.len(), 1);
    assert_eq!(String::from(ids[0]), id.to_string());
}

#[tokio::test]
async fn dropped_run_and_lost_terminal_recover_interrupted_before_readmission() {
    let _serial = AUDIT_FIXTURE.lock().await;
    for drop_run in [true, false] {
        timeout(Duration::from_secs(15), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("local");
            let fixture =
                Fixture::saved("127.0.0.1", listener.local_addr().expect("address").port());
            let directory = tempfile::tempdir().expect("directory");
            let path = directory.path().join("recover.sqlite");
            let mut journal = Journal::open(&path).expect("journal");
            let (tls, _) = tls_pair();
            let expiry = std::time::Instant::now() + Duration::from_secs(10);
            let policy = fixture.policy(expiry);
            let subject = AuthenticatedSubject {
                id: policy.subject_id,
                permissions: &[ReadOperation::TestConnection],
                valid_until: expiry,
            };
            let trust = Trust {
                audit_subject: 1,
                subject: &subject,
                policy: &policy,
                version: fixture.version,
                live: &fixture.live,
            };
            let service = MqttObservationService::default();
            let cancel = CancellationToken::new();
            let (attempt, request) = oneshot::channel();
            let received = MqttRequest::receive(None).expect("receive");
            let confirmation =
                approval::Confirmation::fixture(reviewed(&received, &trust, None), trust.live);
            let reference = service
                .issue(received, &fixture.snapshot, &trust, None)
                .expect("issue");
            let mut run = Box::pin(service.run(
                &trust,
                reference,
                &cancel,
                Some(Host { tls: &tls, attempt }),
            ));
            let request = tokio::select! {
                _=&mut run=>panic!("ended before attempt"),
                request=request=>request.expect("attempt"),
            };
            let action = ReadOperation::TestConnection;
            let (pending, permit) = journal
                .begin(request.request.id, 1, fixture.version.id, action)
                .expect("persist");
            let (terminal, rx) = oneshot::channel();
            assert!(request
                .approved
                .send(Approved {
                    confirmation,
                    permit,
                    credential: fixture.credential(),
                    terminal
                })
                .is_ok());
            // 握手已经开始，此时丢弃 future 或关闭终态接收端，不能靠未联网的早退通过。
            let mut tcp = tokio::select! {
                _=&mut run=>panic!("ended before TLS"),
                tcp=async {
                    let (mut tcp,_)=listener.accept().await.expect("accepted");
                    assert_eq!(tcp.read_u8().await.expect("ClientHello"),0x16);
                    tcp
                }=>tcp,
            };
            if drop_run {
                drop(run);
                assert!(rx.await.is_err());
            } else {
                drop(rx);
                assert!(matches!(run.await, Err(AppError::ResourceUnsupported(_))));
            }
            let mut buf = [0; 1024];
            loop {
                match tcp.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
                    Err(_) => panic!("transport was not released"),
                }
            }
            drop(pending);
            assert!(journal
                .begin(Uuid::new_v4(), 1, fixture.version.id, action)
                .is_err());
            drop(journal);
            let mut reopened = Journal::open(&path).expect("restart");
            let ids = reopened.recover().expect("recover");
            assert_eq!(ids.len(), 1);
            assert_eq!(String::from(ids[0]), request.request.id.to_string());
            assert!(reopened
                .begin(Uuid::new_v4(), 1, fixture.version.id, action)
                .is_err());
            reopened.confirm_cleanup(ids[0]).expect("observed EOF");
            assert!(reopened.recover().expect("idempotent").is_empty());
            drop(reopened);
            let conn = rusqlite::Connection::open(&path).expect("read after recovery");
            let row: (String, String) = conn
                .query_row(
                    "SELECT result_category,cleanup_status FROM host_audit_attempt",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("terminal");
            assert_eq!(row, ("interrupted".into(), "confirmed".into()));
        })
        .await
        .expect("bounded cleanup");
    }
}

#[tokio::test]
#[ignore = "30 秒墙钟专项"]
async fn full_budget_stalled_admission_never_opens_transport() {
    assert!(exercise(Mode::StalledAdmission, MAX_MS).await.is_err());
}

#[test]
fn reject_shared_credential_and_unsafe_route_before_reading_keyring() {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    for change in 0..5 {
        let mut saved = fixture.snapshot.clone();
        match change {
            0 => saved.connection.credentials_ref = "resource-shared".into(),
            1 => saved.connection.credentials_ref.clear(),
            2 => saved.connection.ssh_tunnel = true,
            3 => saved.connection.tls_config = r#"{"enabled":true,"verify":false}"#.into(),
            _ => saved.connection.username.clear(),
        }
        assert!(PreparedCredential::load(&saved, |_| panic!("credential access")).is_err());
    }
}
