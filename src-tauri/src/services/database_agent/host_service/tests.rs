use super::*;
use crate::services::database_agent::{
    desktop::{DesktopError, DesktopHost, DesktopRead, RestrictedSession},
    host_handoff::{HandoffError, HostHandoff, IssuedRead},
};
use crate::{
    database_agent_protocol::{PageLimit, PageParams, TimeoutMs},
    services::{
        database_agent::host_execution::SyntheticCredentialFault,
        database_connection_ref::{ReadOperation, ReadTarget},
    },
};
use serde_json::json;

const CONNECTION: i64 = 42;
const SECRET: &[u8] = b"DB36B_HOST_F_ORIGINAL_SECRET";
const CONFIG: SyntheticConfig = SyntheticConfig {
    host: "synthetic-endpoint",
    port: 1234,
    account: "synthetic-account",
    namespace: "fixture",
    tls_required: true,
    credentials_ref: 17,
};
const READ: ReadOperation = ReadOperation::ReadRows;

struct Fixture {
    host: HostService,
    scope: AuthorizationScope,
    expires: Instant,
}

impl Fixture {
    fn new(audit: HostAudit) -> Self {
        let host = HostService::new(audit, CONNECTION, CONFIG).expect("host service");
        host.runtime
            .execution
            .replace_credential(CONFIG.credentials_ref, Ok(SECRET.to_vec()))
            .expect("synthetic credential");
        let expires = (host.runtime.clock)() + Duration::from_secs(120);
        let scope = AuthorizationScope::new(
            [READ],
            [String::from(CONFIG.namespace)],
            [(String::from(CONFIG.namespace), String::from("allowed"))],
        )
        .expect("synthetic scope");
        Self {
            host,
            scope,
            expires,
        }
    }

    fn memory() -> Self {
        Self::new(HostAudit::open_in_memory().expect("isolated memory audit"))
    }

    fn request(
        &mut self,
        target: &str,
        cursor: Option<Cursor>,
        scenario: Scenario,
    ) -> Result<ReadPage, AuditError> {
        self.request_with_limit(target, cursor, 1, scenario)
    }

    fn request_with_limit(
        &mut self,
        target: &str,
        cursor: Option<Cursor>,
        limit: u16,
        scenario: Scenario,
    ) -> Result<ReadPage, AuditError> {
        let trust = Trust {
            subject_id: 7,
            subject: AuthenticatedSubject {
                id: "fixture-subject",
                permissions: &[READ],
                valid_until: self.expires,
            },
            scope: &self.scope,
        };
        let request = ReadRequest {
            connection_id: CONNECTION,
            operation: READ,
            target: ReadTarget::object(CONFIG.namespace, target).expect("target"),
            page: Some(PageParams {
                limit: PageLimit::try_from(limit).expect("limit"),
                cursor,
            }),
            budget: TimeoutMs::try_from(1_000).expect("budget"),
            started_at: (self.host.runtime.clock)(),
        };
        self.host.execute(&trust, request, scenario)
    }

    fn run(&mut self, scenario: Scenario) -> Result<ReadPage, AuditError> {
        self.request("allowed", None, scenario)
    }

    fn counts(&self) -> (usize, usize) {
        (
            self.host.runtime.execution.credential_reads(),
            self.host.runtime.driver_calls.get(),
        )
    }
}

#[derive(Debug)]
struct AuditRow {
    id: String,
    subject: i64,
    connection: i64,
    resource: String,
    action: String,
    generation: Option<u64>,
    elapsed: Option<i64>,
    result: Option<String>,
    cleanup: Option<String>,
}

fn audit_rows(audit: &HostAudit) -> Vec<AuditRow> {
    audit
        .connection_for_test()
        .prepare(
            "SELECT request_id, subject_id, connection_id, resource_type, action,
                session_generation, elapsed_ms, result_category, cleanup_status
         FROM host_audit_attempt ORDER BY rowid",
        )
        .expect("audit query")
        .query_map([], |row| {
            Ok(AuditRow {
                id: row.get(0)?,
                subject: row.get(1)?,
                connection: row.get(2)?,
                resource: row.get(3)?,
                action: row.get(4)?,
                generation: row.get(5)?,
                elapsed: row.get(6)?,
                result: row.get(7)?,
                cleanup: row.get(8)?,
            })
        })
        .expect("audit projection")
        .collect::<rusqlite::Result<_>>()
        .expect("audit rows")
}

fn assert_terminal(row: &AuditRow, result: &str, cleanup: &str) {
    assert_eq!(row.result.as_deref(), Some(result));
    assert_eq!(row.cleanup.as_deref(), Some(cleanup));
}

// 只在测试中把已审计的合成 HostService 交给桌面所有者。生产没有该构造入口。
struct DesktopFixture {
    fixture: Fixture,
    pending: IssuedRead,
    stops: Arc<std::sync::atomic::AtomicUsize>,
}

impl RestrictedSession for DesktopFixture {
    fn binding(&self) -> (&HostHandoff, SessionIdentity, TransportIdentity) {
        let runtime = &self.fixture.host.runtime;
        (
            runtime.execution.handoff(),
            runtime.session.identity,
            runtime.session.transport,
        )
    }

    fn read(
        &mut self,
        request: ReadRequest,
        stop: &CancellationToken,
    ) -> Result<BrokerReply, DesktopError> {
        assert!(!stop.is_cancelled());
        let trust = Trust {
            subject_id: 7,
            subject: AuthenticatedSubject {
                id: "fixture-subject",
                permissions: &[READ],
                valid_until: self.fixture.expires,
            },
            scope: &self.fixture.scope,
        };
        self.fixture
            .host
            .execute_stoppable(&trust, request, Scenario::Normal, stop)
            .map(|page| page.reply)
            .map_err(|_| DesktopError::Denied)
    }

    fn stop(&mut self) -> Result<(), DesktopError> {
        let (handoff, session, transport) = self.binding();
        assert!(matches!(
            handoff.handoff(session, transport, &self.pending),
            Err(HandoffError::Closed)
        ));
        self.fixture.host.cursor = None;
        self.fixture.host.runtime.isolate();
        if self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return Err(DesktopError::Unavailable);
        }
        Ok(())
    }
}

#[test]
fn desktop_host_binds_reads_revokes_unused_ref_and_retries_unconfirmed_stop() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let fixture = Fixture::memory();
    let runtime = &fixture.host.runtime;
    let now = (runtime.clock)();
    let trust = Trust {
        subject_id: 7,
        subject: AuthenticatedSubject {
            id: "fixture-subject",
            permissions: &[READ],
            valid_until: fixture.expires,
        },
        scope: &fixture.scope,
    };
    let reserved = runtime
        .reserve(
            &trust,
            ReadRequest {
                connection_id: CONNECTION,
                operation: READ,
                target: ReadTarget::object(CONFIG.namespace, "allowed").expect("目标"),
                page: Some(PageParams {
                    limit: PageLimit::try_from(1).expect("页大小"),
                    cursor: None,
                }),
                budget: TimeoutMs::try_from(1000).expect("预算"),
                started_at: now,
            },
            None,
        )
        .expect("预留")
        .0;
    let pending = runtime
        .execution
        .handoff()
        .issue(&reserved)
        .expect("保留待撤销引用");
    let stops = Arc::new(AtomicUsize::new(0));
    let dir = tempfile::tempdir().expect("合成目录");
    let marker = dir.path().join("cleanup.pending");
    let db = crate::database::Database::init(":memory:").expect("审计");
    let host = DesktopHost::with_fixture(
        &marker,
        DesktopFixture {
            fixture,
            pending,
            stops: stops.clone(),
        },
    );
    let read = |name: &str| {
        let input: DesktopRead = serde_json::from_value(json!({
            "connectionId": CONNECTION, "timeoutMs": 1000,
            "action": { "kind": "readRows", "namespace": CONFIG.namespace, "name": name, "limit": 1 }
        })).expect("桌面请求");
        host.read(&db, Uuid::new_v4(), true, Some(input), now)
    };
    assert_eq!(read("other").expect_err("拒绝越权"), DesktopError::Denied);
    let reply = serde_json::to_value(read("allowed").expect("合成读取")).expect("结果");
    assert_eq!(
        reply["result"],
        json!({"kind":"rows", "columns":2, "rows":[["redacted", null]]})
    );
    assert_eq!(reply.as_object().expect("对象").len(), 2);
    assert!(reply["request_id"].is_string());
    assert_eq!(host.shutdown(), Err(DesktopError::CleanupPending));
    assert!(marker.exists());
    assert_eq!(
        read("allowed").expect_err("清理前禁止复用"),
        DesktopError::Closed
    );
    host.shutdown().expect("重试清理");
    host.shutdown().expect("重复退出");
    assert!(!marker.exists());
    assert_eq!(stops.load(Ordering::SeqCst), 2);
}

#[test]
fn core_success_committed_page_and_fresh_continuation() {
    let mut fixture = Fixture::memory();
    let first = fixture.run(Scenario::Normal).expect("first page");
    let raw_cursor = first.next.expect("next cursor");
    let cursor = Cursor::try_from(raw_cursor.clone()).expect("host cursor");
    let second = fixture
        .request("allowed", Some(cursor), Scenario::Normal)
        .expect("second page");
    let second_cursor = Cursor::try_from(second.next.expect("second cursor")).expect("cursor");
    let third = fixture
        .request("allowed", Some(second_cursor), Scenario::Normal)
        .expect("third page");
    assert!(third.next.is_none());
    let replies = [first.reply, second.reply, third.reply];
    assert_eq!(fixture.counts(), (3, 3));
    assert!(fixture.host.runtime.can_reuse());

    let rows = audit_rows(&fixture.host.audit);
    assert_eq!(rows.len(), 3);
    let frames = fixture.host.runtime.frames.borrow();
    assert_eq!(frames.len(), 3);
    let projected_rows = [
        json!([["redacted", null]]),
        json!([[null, "redacted"]]),
        json!([["redacted", "redacted"]]),
    ];
    let mut references = std::collections::HashSet::new();
    let mut request_ids = std::collections::HashSet::new();
    for (((row, frame), reply), projected_row) in rows
        .iter()
        .zip(frames.iter())
        .zip(&replies)
        .zip(projected_rows)
    {
        let frame_json: serde_json::Value = serde_json::from_str(frame).expect("frame json");
        let decoded = Request::decode(frame).ok().expect("protocol frame");
        assert_eq!(row.id, String::from(decoded.id()));
        assert_eq!(row.id, String::from(reply.request_id));
        assert!(request_ids.insert(row.id.as_str()));
        let reply_json = serde_json::to_value(reply).expect("projected reply");
        assert_eq!(reply_json["request_id"], row.id);
        assert_eq!(
            reply_json["result"],
            json!({
                "kind": "rows",
                "columns": 2,
                "rows": projected_row,
            })
        );
        assert_eq!(row.subject, 7);
        assert_eq!(row.connection, CONNECTION);
        assert_eq!(row.resource, "sql");
        assert_eq!(row.action, "read_rows");
        assert_eq!(
            row.generation,
            Some(fixture.host.runtime.session.identity.generation)
        );
        assert!(row.elapsed.is_some_and(|elapsed| elapsed >= 0));
        assert_terminal(row, "success", "confirmed");
        let reference = frame_json["params"]["connection"]["connection_ref"]
            .as_str()
            .expect("opaque reference");
        assert!(references.insert(reference.to_owned()));
        for marker in [
            str::from_utf8(SECRET).expect("marker"),
            CONFIG.host,
            CONFIG.account,
            "credential_generation",
            "config_generation",
        ] {
            assert!(!frame.contains(marker));
        }
        let encoded_reply = reply_json.to_string();
        assert!(!encoded_reply.contains(reference));
        assert!(!encoded_reply.contains(&raw_cursor));
        assert!(!encoded_reply.contains("synthetic-"));
    }
    let projection = format!("{rows:?}");
    for marker in [
        raw_cursor.as_str(),
        "synthetic-row",
        "synthetic-cell",
        str::from_utf8(SECRET).expect("marker"),
        CONFIG.host,
        CONFIG.account,
    ] {
        assert!(!projection.contains(marker));
    }
    assert!(references
        .iter()
        .all(|reference| !projection.contains(reference)));
}

#[test]
fn pagination_preserves_scope_and_consumes_the_cursor_on_admission() {
    let mut fixture = Fixture::memory();
    let first = fixture.run(Scenario::Normal).expect("first page");
    let cursor = Cursor::try_from(first.next.expect("cursor")).expect("valid cursor");
    for (target, limit) in [("unauthorized-object", 1), ("allowed", 2)] {
        assert_eq!(
            fixture
                .request_with_limit(target, Some(cursor), limit, Scenario::Normal)
                .expect_err("scope or page size mismatch"),
            AuditError::Operation(FailureCategory::Denied)
        );
    }
    assert_eq!(fixture.counts(), (1, 1));
    let second = fixture
        .request("allowed", Some(cursor), Scenario::Normal)
        .expect("second page");
    assert!(second.next.is_some());
    assert_eq!(
        fixture
            .request("allowed", Some(cursor), Scenario::Normal)
            .expect_err("consumed cursor"),
        AuditError::Operation(FailureCategory::Denied)
    );
    assert_eq!(fixture.counts(), (2, 2));
}

#[test]
fn pagination_denies_expired_cross_session_and_old_generation_cursors() {
    let mut other = Fixture::memory();
    let mut fixture = Fixture::memory();
    let first = fixture.run(Scenario::Normal).expect("first page");
    let cursor = Cursor::try_from(first.next.expect("cursor")).expect("valid cursor");
    assert_eq!(
        other
            .request("allowed", Some(cursor), Scenario::Normal)
            .expect_err("different session"),
        AuditError::Operation(FailureCategory::Denied)
    );
    assert_eq!(other.counts(), (0, 0));

    for condition in ["expired", "config", "credential"] {
        let mut fixture = Fixture::memory();
        let first = fixture.run(Scenario::Normal).expect("first page");
        let cursor = Cursor::try_from(first.next.expect("cursor")).expect("valid cursor");
        match condition {
            "expired" => fixture.host.runtime.simulated_now.advance(30_000),
            "config" => fixture
                .host
                .runtime
                .execution
                .replace_config(CONNECTION, CONFIG)
                .expect("new config generation"),
            _ => fixture
                .host
                .runtime
                .execution
                .replace_credential(CONFIG.credentials_ref, Ok(SECRET.to_vec()))
                .expect("new credential generation"),
        }
        assert_eq!(
            fixture
                .request("allowed", Some(cursor), Scenario::Normal)
                .expect_err(condition),
            AuditError::Operation(FailureCategory::Denied)
        );
        assert_eq!(fixture.counts(), (1, 1));
    }
}

#[test]
fn pagination_drops_failed_and_late_continuations() {
    for (scenario, cause, reusable) in [
        (
            Scenario::SensitiveResult,
            FailureCategory::DriverFailure,
            true,
        ),
        (Scenario::Cancel, FailureCategory::Cancelled, true),
        (Scenario::Timeout, FailureCategory::OperationTimeout, true),
        (Scenario::Revoke, FailureCategory::Revoked, false),
    ] {
        let mut fixture = Fixture::memory();
        let first = fixture.run(Scenario::Normal).expect("first page");
        let cursor = Cursor::try_from(first.next.expect("cursor")).expect("valid cursor");
        assert_eq!(
            fixture
                .request("allowed", Some(cursor), scenario)
                .expect_err("no continuation"),
            AuditError::Operation(cause)
        );
        assert!(fixture.host.cursor.is_none());
        assert_eq!(fixture.host.runtime.can_reuse(), reusable);
        assert_eq!(
            fixture
                .request("allowed", Some(cursor), Scenario::Normal)
                .expect_err("no retry with old cursor"),
            if reusable {
                AuditError::Operation(FailureCategory::Denied)
            } else {
                AuditError::Closed
            }
        );
        assert_eq!(fixture.counts(), (2, 2));
    }
}

#[test]
fn core_denial_has_fixed_audit_and_zero_sensitive_calls() {
    let mut fixture = Fixture::memory();
    assert_eq!(
        fixture
            .request("unauthorized-object", None, Scenario::Normal)
            .expect_err("scope denial"),
        AuditError::Operation(FailureCategory::Denied)
    );
    let rows = audit_rows(&fixture.host.audit);
    assert_eq!(rows.len(), 1);
    assert_terminal(&rows[0], "denied", "not_required");
    assert!(rows[0].generation.is_none());
    assert_eq!(fixture.counts(), (0, 0));
    assert!(fixture.host.runtime.frames.borrow().is_empty());
    assert!(fixture.host.runtime.can_reuse());
}

#[test]
fn core_audit_first_write_failure_blocks_adapter_and_session() {
    let mut fixture = Fixture::memory();
    fixture
        .host
        .audit
        .connection_for_test()
        .execute_batch(
            "CREATE TRIGGER fail_attempt BEFORE INSERT ON host_audit_attempt
         BEGIN SELECT RAISE(ABORT, 'synthetic insert error'); END;",
        )
        .expect("fault trigger");
    assert_eq!(
        fixture.run(Scenario::Normal).expect_err("attempt write"),
        AuditError::Unavailable
    );
    assert_eq!(
        fixture.run(Scenario::Normal).expect_err("closed"),
        AuditError::Closed
    );
    assert!(audit_rows(&fixture.host.audit).is_empty());
    assert_eq!(fixture.counts(), (0, 0));
    assert!(!fixture.host.runtime.can_reuse());
}

#[test]
fn core_audit_terminal_failure_drops_result_and_recovery_never_calls_adapter() {
    let mut fixture = Fixture::memory();
    fixture
        .host
        .audit
        .connection_for_test()
        .execute_batch(
            "CREATE TRIGGER fail_terminal BEFORE UPDATE OF result_category ON host_audit_attempt
         BEGIN SELECT RAISE(ABORT, 'synthetic terminal error'); END;",
        )
        .expect("fault trigger");
    assert_eq!(
        fixture.run(Scenario::Normal).expect_err("terminal write"),
        AuditError::Unavailable
    );
    assert_eq!(
        fixture.run(Scenario::Normal).expect_err("closed"),
        AuditError::Closed
    );
    assert!(fixture.host.cursor.is_none());
    assert!(!fixture.host.runtime.can_reuse());
    let rows = audit_rows(&fixture.host.audit);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].result.is_none());
    assert_eq!(fixture.counts(), (1, 1));

    fixture
        .host
        .audit
        .connection_for_test()
        .execute_batch("DROP TRIGGER fail_terminal")
        .expect("remove fault");
    fixture
        .host
        .audit
        .recover()
        .expect("recover terminal by id");
    fixture.host.audit.recover().expect("repeat recovery");
    let recovered = audit_rows(&fixture.host.audit);
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].id, rows[0].id);
    assert_terminal(&recovered[0], "success", "confirmed");
    assert_eq!(fixture.counts(), (1, 1));
    assert!(!fixture.host.runtime.can_reuse());
}

#[test]
fn core_cancellation_keeps_first_terminal_and_drops_late_success() {
    for (scenario, category, result, cleanup, calls, reusable) in [
        (
            Scenario::CancelQueued,
            FailureCategory::Cancelled,
            "cancelled",
            "not_required",
            0,
            true,
        ),
        (
            Scenario::Cancel,
            FailureCategory::Cancelled,
            "cancelled",
            "confirmed",
            1,
            true,
        ),
        (
            Scenario::Timeout,
            FailureCategory::OperationTimeout,
            "operation_timeout",
            "confirmed",
            1,
            true,
        ),
        (
            Scenario::Revoke,
            FailureCategory::Revoked,
            "revoked",
            "confirmed",
            1,
            false,
        ),
        (
            Scenario::MissingAck,
            FailureCategory::Cancelled,
            "cancelled",
            "pending",
            1,
            false,
        ),
        (
            Scenario::MissingOriginalTerminal,
            FailureCategory::Cancelled,
            "cancelled",
            "pending",
            1,
            false,
        ),
        (
            Scenario::MissingStop,
            FailureCategory::Cancelled,
            "cancelled",
            "pending",
            1,
            false,
        ),
    ] {
        let mut fixture = Fixture::memory();
        assert_eq!(
            fixture.run(scenario).expect_err("no data delivery"),
            AuditError::Operation(category)
        );
        let rows = audit_rows(&fixture.host.audit);
        assert_eq!(rows.len(), 1);
        assert_terminal(&rows[0], result, cleanup);
        assert_eq!(fixture.counts(), (calls, calls));
        assert!(fixture.host.cursor.is_none());
        assert_eq!(fixture.host.runtime.can_reuse(), reusable);
        if reusable {
            fixture.run(Scenario::Normal).expect("reuse after cleanup");
        } else {
            assert_eq!(
                fixture.run(Scenario::Normal).expect_err("quarantined"),
                AuditError::Closed
            );
        }
    }
}

#[test]
fn faults_missing_credentials_and_driver_error_have_distinct_terminals() {
    let mut fixture = Fixture::memory();
    fixture
        .host
        .runtime
        .execution
        .replace_credential(
            CONFIG.credentials_ref,
            Err(SyntheticCredentialFault::Missing),
        )
        .expect("credential unavailable");
    assert_eq!(
        fixture.run(Scenario::Normal).expect_err("missing"),
        AuditError::Operation(FailureCategory::AuthenticationFailed)
    );
    assert_eq!(fixture.counts(), (1, 0));
    fixture
        .host
        .runtime
        .execution
        .replace_credential(CONFIG.credentials_ref, Ok(SECRET.to_vec()))
        .expect("fresh credential");
    assert_eq!(
        fixture
            .run(Scenario::DriverError)
            .expect_err("driver fault"),
        AuditError::Operation(FailureCategory::DriverFailure)
    );
    assert_eq!(fixture.counts(), (2, 1));
    let rows = audit_rows(&fixture.host.audit);
    assert_terminal(&rows[0], "authentication_failed", "not_required");
    assert_terminal(&rows[1], "driver_failure", "confirmed");
}

#[test]
fn faults_generation_change_before_admission_has_zero_driver_calls() {
    for (scenario, reads) in [
        (Scenario::RotateBeforeConsume, 0),
        (Scenario::RotateBeforeRead, 0),
        (Scenario::RotateAfterRead, 1),
        (Scenario::ReplaceConfigAfterRead, 1),
    ] {
        let mut fixture = Fixture::memory();
        assert_eq!(
            fixture.run(scenario).expect_err("generation mismatch"),
            AuditError::Operation(FailureCategory::ConfigurationInvalidated)
        );
        assert_eq!(fixture.counts(), (reads, 0));
        assert!(!fixture.host.runtime.can_reuse());
        let rows = audit_rows(&fixture.host.audit);
        assert_terminal(&rows[0], "configuration_invalidated", "not_required");
    }
    let mut fixture = Fixture::memory();
    assert_eq!(
        fixture
            .run(Scenario::RotateRunning)
            .expect_err("rotate running"),
        AuditError::Operation(FailureCategory::AuthenticationFailed)
    );
    assert_eq!(fixture.counts(), (1, 1));
    assert!(!fixture.host.runtime.can_reuse());
    assert_terminal(
        &audit_rows(&fixture.host.audit)[0],
        "authentication_failed",
        "confirmed",
    );
}

#[test]
fn faults_reopen_recovers_interruption_without_replay() {
    let temp = tempfile::tempdir().expect("isolated audit directory");
    let path = temp.path().join("host-audit.sqlite");
    let mut fixture = Fixture::new(HostAudit::open(&path).expect("file audit"));
    let old_session = fixture.host.runtime.session.identity;
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fixture.run(Scenario::Interrupt)
    }));
    assert!(interrupted.is_err());
    assert_eq!(fixture.counts(), (1, 1));
    let original = audit_rows(&fixture.host.audit);
    assert_eq!(original.len(), 1);
    assert!(original[0].result.is_none());
    assert_eq!(
        fixture.run(Scenario::Normal).expect_err("in progress"),
        AuditError::Closed
    );
    drop(fixture);

    let recovered = HostAudit::open(&path).expect("reopened audit");
    assert_terminal(&audit_rows(&recovered)[0], "interrupted", "pending");
    assert!(matches!(
        HostService::new(recovered, CONNECTION, CONFIG),
        Err(AuditError::Closed)
    ));
    let mut recovered = HostAudit::open(&path).expect("reopened audit to confirm cleanup");
    let id = RequestId::try_from(original[0].id.clone()).expect("original id");
    // 旧夹具已销毁，合成任务也随之释放。确认仅按旧 ID 更新清理状态。
    recovered
        .confirm_cleanup(id)
        .expect("confirm synthetic cleanup");
    let mut new = Fixture::new(recovered);
    assert_ne!(new.host.runtime.session.identity, old_session);
    assert_eq!(new.counts(), (0, 0));
    let rows = audit_rows(&new.host.audit);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, original[0].id);
    assert_terminal(&rows[0], "interrupted", "confirmed");
    assert!(rows[0].elapsed.is_none());
    let next = new.run(Scenario::Normal).expect("explicit new request");
    assert_ne!(next.reply.request_id, id);
    assert_eq!(new.counts(), (1, 1));
}

#[test]
fn reference_exchange_failures_are_audited_without_sensitive_calls() {
    for (scenario, category, code) in [
        (
            Scenario::CancelExchange,
            FailureCategory::Cancelled,
            "cancelled",
        ),
        (
            Scenario::ExpireExchange,
            FailureCategory::OperationTimeout,
            "operation_timeout",
        ),
        (
            Scenario::MalformedExchange,
            FailureCategory::ProtocolFailure,
            "protocol_failure",
        ),
        (
            Scenario::RevokeCapability,
            FailureCategory::Denied,
            "denied",
        ),
    ] {
        let mut fixture = Fixture::memory();
        assert_eq!(
            fixture.run(scenario).expect_err("回交失败"),
            AuditError::Operation(category)
        );
        assert_eq!(fixture.counts(), (0, 0));
        assert!(fixture.host.cursor.is_none());
        let rows = audit_rows(&fixture.host.audit);
        assert_eq!(rows.len(), 1);
        assert_terminal(&rows[0], code, "not_required");
    }
}

#[test]
fn reference_frames_only_allow_one_canonical_field() {
    let valid = json!({"connection_ref": format!("cr_{}", Uuid::new_v4())});
    let wire = serde_json::to_vec(&valid).expect("编码");
    assert_eq!(wire.len(), ReferenceFrame::SIZE);
    let decoded = ReferenceFrame::decode(&wire).expect("助手解码");
    assert_eq!(decoded.encode().expect("助手回交"), wire);
    for key in [
        "connection_id",
        "operation",
        "target",
        "page_limit",
        "password",
        "dsn",
        "token",
    ] {
        let mut bad = valid.clone();
        bad[key] = json!("untrusted");
        assert!(ReferenceFrame::decode(&serde_json::to_vec(&bad).expect("编码")).is_err());
    }
    for bad in [
        json!({}),
        json!({"connection_ref": "cr_00000000-0000-0000-0000-000000000000"}),
        json!({"connection_ref": "cr_00000000-0000-4000-8000-00000000000X"}),
        json!({"connection_id_": valid["connection_ref"]}),
        json!([valid["connection_ref"]]),
    ] {
        assert!(ReferenceFrame::decode(&serde_json::to_vec(&bad).expect("编码")).is_err());
    }
    assert!(ReferenceFrame::decode(&vec![0; 4097]).is_err());
}

#[test]
fn reference_requires_original_channel_and_fresh_reply_before_reading() {
    struct Channel {
        session: Session,
        switch_to: Option<Session>,
        prior: Option<[u8; ReferenceFrame::SIZE]>,
        exchanges: usize,
        clock: SimulatedClock,
        delay: u64,
    }
    impl ReferenceChannel for Channel {
        fn binding(&self) -> (SessionIdentity, TransportIdentity) {
            (self.session.identity, self.session.transport)
        }

        fn exchange(
            &mut self,
            offer: &[u8],
            deadline: Instant,
            _: &CancellationToken,
        ) -> Result<[u8; ReferenceFrame::SIZE], FailureCategory> {
            assert_eq!(deadline, self.clock.now() + Duration::from_secs(30));
            self.exchanges += 1;
            self.clock.advance(self.delay);
            if let Some(other) = self.switch_to {
                self.session = other;
            }
            let frame = ReferenceFrame::decode(offer)?.encode()?;
            let reply = frame.try_into().expect("固定回交长度");
            Ok(self.prior.replace(reply).unwrap_or(reply))
        }
    }

    let fixture = Fixture::memory();
    let runtime = &fixture.host.runtime;
    let other = Fixture::memory().host.runtime.session;
    let trust = Trust {
        subject_id: 7,
        subject: AuthenticatedSubject {
            id: "fixture-subject",
            permissions: &[READ],
            valid_until: fixture.expires,
        },
        scope: &fixture.scope,
    };
    let reserve = || {
        runtime
            .reserve(
                &trust,
                ReadRequest {
                    connection_id: CONNECTION,
                    operation: READ,
                    target: ReadTarget::object(CONFIG.namespace, "allowed").expect("目标"),
                    page: Some(PageParams {
                        limit: PageLimit::try_from(1).expect("页大小"),
                        cursor: None,
                    }),
                    budget: TimeoutMs::try_from(60_000).expect("预算"),
                    started_at: (runtime.clock)(),
                },
                None,
            )
            .expect("预留")
            .0
    };
    let stop = CancellationToken::new();
    let redeem = |reserved: &ReservedRead, channel: &mut Channel| {
        with_reference(
            &runtime.execution,
            reserved,
            channel,
            &stop,
            || runtime.current_access(&trust),
            || Ok(()),
            |_, _| Ok(()),
        )
    };
    let mut channel = Channel {
        session: runtime.session,
        switch_to: None,
        prior: None,
        exchanges: 0,
        clock: runtime.simulated_now.clone(),
        delay: 0,
    };
    let mut next = runtime.session;
    next.identity.generation += 1;
    for different in [
        other,
        next,
        Session {
            transport: other.transport,
            ..runtime.session
        },
    ] {
        channel.session = different;
        assert_eq!(
            redeem(&reserve(), &mut channel),
            Err(FailureCategory::Revoked)
        );
    }
    assert_eq!(channel.exchanges, 0);
    channel.session = runtime.session;
    channel.switch_to = Some(other);
    assert_eq!(
        redeem(&reserve(), &mut channel),
        Err(FailureCategory::Revoked)
    );
    channel.session = runtime.session;
    channel.switch_to = None;
    channel.prior = None;
    channel.delay = 30_000;
    assert_eq!(
        redeem(&reserve(), &mut channel),
        Err(FailureCategory::OperationTimeout)
    );
    assert_eq!(fixture.counts(), (0, 0));

    channel.delay = 0;
    channel.prior = None;
    let admitted = reserve();
    assert_eq!(redeem(&admitted, &mut channel), Ok(()));
    assert_eq!(
        redeem(&admitted, &mut channel),
        Err(FailureCategory::Denied)
    );
    assert_eq!(
        redeem(&reserve(), &mut channel),
        Err(FailureCategory::Denied)
    );
    assert_eq!(fixture.counts(), (1, 0));
    assert_eq!(channel.exchanges, 4);
}
