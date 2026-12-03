use super::*;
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
