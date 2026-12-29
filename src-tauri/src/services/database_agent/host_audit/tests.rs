use std::{cell::Cell, env, fs, process::Command};

use rusqlite::{types::Value, Connection};

use super::*;
use crate::services::database_agent::{host_handoff::HostHandoff, transport::allocate_request_id};

fn correlation() -> RequestCorrelation {
    let host = HostHandoff::new(Instant::now);
    let (session, _) = host.begin().expect("合成会话");
    RequestCorrelation {
        request_id: allocate_request_id().expect("宿主请求 ID"),
        session,
    }
}

fn attempt(correlation: RequestCorrelation) -> AuditAttempt {
    AuditAttempt::bound(
        correlation,
        AuditFields {
            subject_id: Some(7),
            connection_id: Some(42),
            resource_type: Some(ResourceCategory::Sql),
            action: Some(ReadOperation::ReadRows),
        },
    )
}

fn in_memory() -> HostAudit {
    HostAudit::open_in_memory().expect("隔离 SQLite 审计入口")
}

fn successful(calls: &Cell<usize>) -> Completion<&'static str> {
    calls.set(calls.get() + 1);
    Completion {
        result: Ok("synthetic_result"),
        cleanup: CleanupStatus::NotRequired,
    }
}

fn raw_rows(audit: &HostAudit) -> Vec<Vec<Value>> {
    let mut query = audit
        .dao
        .connection()
        .prepare("SELECT * FROM host_audit_attempt ORDER BY rowid")
        .expect("读取隔离库原始行");
    let count = query.column_count();
    query
        .query_map([], |row| (0..count).map(|idx| row.get(idx)).collect())
        .expect("查询结果")
        .collect::<Result<_, _>>()
        .expect("审计字段")
}

fn fault(audit: &HostAudit, event: &str) {
    // event 仅由本文件中的测试常量提供。TEMP 触发器随连接关闭消失。
    audit
        .dao
        .connection()
        .execute_batch(&format!(
            "CREATE TEMP TRIGGER inject_fault BEFORE {event} ON host_audit_attempt
             BEGIN SELECT RAISE(ABORT, 'synthetic_sqlite_error'); END;"
        ))
        .expect("注入 SQLite 故障");
}

fn clear_fault(audit: &HostAudit) {
    audit
        .dao
        .connection()
        .execute_batch("DROP TRIGGER inject_fault;")
        .expect("解除 SQLite 故障");
}

#[test]
fn execution_attempt_commits_before_callback_and_success_is_not_replayed() {
    let mut audit = in_memory();
    let request = correlation();
    let calls = Cell::new(0);
    assert_eq!(
        audit.execute(attempt(request), || successful(&calls)),
        Ok("synthetic_result")
    );
    assert_eq!(
        audit.execute(attempt(request), || successful(&calls)),
        Err(AuditError::DuplicateRequest)
    );
    assert_eq!(calls.get(), 1);
    let rows = raw_rows(&audit);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], Value::Text(request.request_id.into()));
    assert_eq!(
        rows[0][5],
        Value::Integer(request.session.generation as i64)
    );
    assert!(matches!(rows[0][6], Value::Integer(ms) if ms >= 0));
    assert_eq!(rows[0][7], Value::Text("success".into()));
    assert_eq!(rows[0][8], Value::Text("not_required".into()));
}

#[test]
fn execution_first_write_fault_keeps_callback_count_at_zero_and_closes_entry() {
    let mut audit = in_memory();
    let calls = Cell::new(0);
    let request = correlation();
    fault(&audit, "INSERT");
    let error = audit
        .execute(attempt(request), || successful(&calls))
        .expect_err("首写必须失败");
    assert_eq!(error, AuditError::Unavailable);
    assert!(!format!("{error:?} {error}").contains("synthetic_sqlite_error"));
    assert!(raw_rows(&audit).is_empty());
    clear_fault(&audit);
    assert_eq!(
        audit.execute(attempt(correlation()), || successful(&calls)),
        Err(AuditError::Closed)
    );
    assert_eq!(calls.get(), 0);
    audit.recover().expect("显式恢复");
    assert_eq!(calls.get(), 0);
    assert_eq!(
        audit.execute(attempt(correlation()), || successful(&calls)),
        Ok("synthetic_result")
    );
}

#[test]
fn execution_denial_records_no_session_and_prevents_later_execution_of_same_id() {
    let mut audit = in_memory();
    let request = correlation();
    let early = || {
        AuditAttempt::before_session(
            request.request_id,
            AuditFields {
                subject_id: Some(7),
                connection_id: None,
                resource_type: None,
                action: None,
            },
        )
    };
    let calls = Cell::new(0);
    assert_eq!(
        audit.execute(early(), || successful(&calls)),
        Err(AuditError::IncompleteAttempt)
    );
    audit.record_denial(early()).expect("拒绝审计");
    assert_eq!(
        audit.execute(attempt(request), || successful(&calls)),
        Err(AuditError::DuplicateRequest)
    );
    assert_eq!(calls.get(), 0);
    let rows = raw_rows(&audit);
    assert_eq!(rows.len(), 1);
    assert_eq!(&rows[0][2..=5], &[const { Value::Null }; 4]);
    assert_eq!(rows[0][7], Value::Text("denied".into()));
    assert_eq!(rows[0][8], Value::Text("not_required".into()));
    assert_eq!(
        audit.confirm_cleanup(request.request_id),
        Err(AuditError::CleanupNotPending)
    );
}

#[test]
fn execution_duplicate_terminal_keeps_original_result_and_duration() {
    let mut audit = in_memory();
    let request = correlation();
    audit
        .execute(attempt(request), || Completion::<()> {
            result: Err(FailureCategory::Cancelled),
            cleanup: CleanupStatus::Pending,
        })
        .expect_err("已取消");
    let original = raw_rows(&audit);
    let duplicate = Terminal {
        result: Ok(super::Success::Executed),
        elapsed_ms: 1000,
        cleanup: CleanupStatus::Confirmed,
    };
    for _ in 0..2 {
        assert!(!audit
            .dao
            .finish(request.request_id, duplicate)
            .expect("幂等"));
    }
    assert_eq!(raw_rows(&audit), original);
}

#[test]
fn recovery_terminal_write_fault_discards_result_and_repairs_without_replay() {
    let mut audit = in_memory();
    let request = correlation();
    let calls = Cell::new(0);
    fault(&audit, "UPDATE OF result_category");
    assert_eq!(
        audit.execute(attempt(request), || successful(&calls)),
        Err(AuditError::Unavailable)
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(&raw_rows(&audit)[0][6..], &[const { Value::Null }; 3]);
    assert_eq!(audit.recover(), Err(AuditError::Unavailable));
    assert_eq!(
        audit.execute(attempt(correlation()), || successful(&calls)),
        Err(AuditError::Closed)
    );
    clear_fault(&audit);
    audit.recover().expect("补写终态");
    let original = raw_rows(&audit);
    assert_eq!(original[0][7], Value::Text("success".into()));
    audit.recover().expect("再次恢复");
    assert_eq!(raw_rows(&audit), original);
    assert_eq!(
        audit.execute(attempt(request), || successful(&calls)),
        Err(AuditError::DuplicateRequest)
    );
    assert_eq!(calls.get(), 1);
}

#[test]
fn recovery_reopen_marks_only_unfinished_requests_and_confirms_cleanup() {
    let temp = tempfile::tempdir().expect("隔离目录");
    let path = temp.path().join("host-audit.sqlite");
    let open = || HostAudit::open(&path);
    let mut audit = open().expect("首次打开");
    let calls = Cell::new(0);
    let settled = correlation();
    let orphan = correlation();
    assert_eq!(
        audit.execute(attempt(settled), || successful(&calls)),
        Ok("synthetic_result")
    );
    fault(&audit, "UPDATE OF result_category");
    assert_eq!(
        audit.execute(attempt(orphan), || successful(&calls)),
        Err(AuditError::Unavailable)
    );
    drop(audit);

    let mut audit = open().expect("模拟重启");
    let restarted = raw_rows(&audit);
    assert_eq!(restarted.len(), 2);
    assert_eq!(restarted[0][7], Value::Text("success".into()));
    assert_eq!(
        &restarted[1][6..],
        &[
            Value::Null,
            Value::Text("interrupted".into()),
            Value::Text("pending".into()),
        ]
    );
    assert_eq!(audit.pending_cleanup(), Ok(vec![orphan.request_id]));
    assert_eq!(
        audit.execute(attempt(orphan), || successful(&calls)),
        Err(AuditError::DuplicateRequest)
    );
    assert_eq!(calls.get(), 2);

    fault(&audit, "UPDATE OF cleanup_status");
    assert_eq!(
        audit.confirm_cleanup(orphan.request_id),
        Err(AuditError::Unavailable)
    );
    assert_eq!(audit.pending_cleanup(), Ok(vec![orphan.request_id]));
    assert_eq!(
        audit.execute(attempt(correlation()), || successful(&calls)),
        Err(AuditError::Closed)
    );
    clear_fault(&audit);
    audit.confirm_cleanup(orphan.request_id).expect("重新确认");
    audit.confirm_cleanup(orphan.request_id).expect("重复确认");
    drop(audit);

    let mut audit = open().expect("再次重启");
    assert_eq!(audit.pending_cleanup(), Ok(vec![]));
    let mut expected = restarted;
    expected[1][8] = Value::Text("confirmed".into());
    assert_eq!(raw_rows(&audit), expected);
    assert_eq!(calls.get(), 2);
}

#[test]
fn recovery_shared_cache_cannot_interrupt_an_active_owner() {
    const CHILD: &str = "TAURI_HOST_E_SHARED_CACHE_TEST_CHILD";
    if env::var_os(CHILD).is_none() {
        let (_, module) = module_path!().split_once("::").expect("测试模块路径");
        let test_name = format!("{module}::recovery_shared_cache_cannot_interrupt_an_active_owner");
        let output = Command::new(env::current_exe().expect("当前测试程序"))
            .args(["--exact", &test_name, "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .expect("运行独立的共享缓存测试进程");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    // SAFETY: 子进程只运行本用例，并在打开任何 SQLite 连接前设置进程默认缓存模式。
    assert_eq!(
        unsafe { rusqlite::ffi::sqlite3_enable_shared_cache(1) },
        rusqlite::ffi::SQLITE_OK
    );

    for journal_mode in ["delete", "wal"] {
        let temp = tempfile::tempdir().expect("隔离目录");
        let path = temp.path().join("host-audit.sqlite");
        let setup = Connection::open(&path).expect("设置日志模式");
        let actual: String = setup
            .pragma_update_and_check(None, "journal_mode", journal_mode, |row| row.get(0))
            .expect("读取生效的日志模式");
        assert_eq!(actual, journal_mode);
        drop(setup);

        let mut owner = HostAudit::open(&path).expect("首个审计入口");
        let in_flight = correlation();
        let challenger = correlation();
        let challenger_calls = Cell::new(0);
        let owner_calls = Cell::new(0);
        let mut second_open_blocked = false;
        let mut second_result = None;
        let owner_result = owner.execute(attempt(in_flight), || {
            let second = HostAudit::open(&path);
            second_open_blocked = matches!(second, Err(AuditError::Unavailable));
            second_result = Some(second.and_then(|mut audit| {
                audit.execute(attempt(challenger), || successful(&challenger_calls))
            }));
            successful(&owner_calls)
        });
        assert!(
            second_open_blocked,
            "{journal_mode}: 第二入口未被拒绝，A={owner_result:?}，B={second_result:?}"
        );
        assert_eq!(second_result, Some(Err(AuditError::Unavailable)));
        assert_eq!(challenger_calls.get(), 0);
        assert_eq!(owner_calls.get(), 1);
        assert_eq!(owner_result, Ok("synthetic_result"), "{journal_mode}");
        let rows = raw_rows(&owner);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0], Value::Text(in_flight.request_id.into()));
        assert!(matches!(rows[0][6], Value::Integer(ms) if ms >= 0));
        assert_eq!(rows[0][7], Value::Text("success".into()));
        assert_eq!(rows[0][8], Value::Text("not_required".into()));

        drop(owner);
        let recovered = HostAudit::open(&path).expect("首个所有者退出后可重新打开");
        assert_eq!(raw_rows(&recovered), rows);
    }
}

#[test]
fn projection_stores_only_whitelisted_columns_and_fixed_error_category() {
    let temp = tempfile::tempdir().expect("隔离目录");
    let path = temp.path().join("host-audit.sqlite");
    let mut audit = HostAudit::open(&path).expect("隔离 SQLite 审计入口");
    let request = correlation();
    let reference = "SYNTHETIC_CONNECTION_REF";
    let cursor = "SYNTHETIC_CURSOR";
    let credential = "SYNTHETIC_CREDENTIAL";
    let dsn = "SYNTHETIC_DSN";
    let sql = "SELECT 'SYNTHETIC_SQL'";
    let row = "SYNTHETIC_ROW";
    let raw_driver_error = "SYNTHETIC_RAW_DRIVER_ERROR";

    // 合成执行局部使用这些输入，接线侧把原始驱动错误映射为固定类别。
    let error = audit
        .execute(attempt(request), || {
            let driver_input = [reference, credential, dsn, sql];
            assert!(driver_input.iter().all(|field| field.contains("SYNTHETIC")));
            let driver_result: Result<(), &str> = Err(raw_driver_error);
            Completion {
                result: driver_result.map_err(|_| FailureCategory::DriverFailure),
                cleanup: CleanupStatus::Confirmed,
            }
        })
        .expect_err("固定执行故障");
    assert_eq!(error, AuditError::Operation(FailureCategory::DriverFailure));
    let success = correlation();
    assert_eq!(
        audit.execute(attempt(success), || Completion {
            result: Ok([row, cursor]),
            cleanup: CleanupStatus::NotRequired,
        }),
        Ok([row, cursor])
    );
    let rows = raw_rows(&audit);
    assert_eq!(rows.len(), 2);
    for (record, correlation, category, cleanup) in [
        (&rows[0], request, "driver_failure", "confirmed"),
        (&rows[1], success, "success", "not_required"),
    ] {
        assert_eq!(record.len(), 9);
        assert_eq!(record[0], Value::Text(correlation.request_id.into()));
        assert_eq!(record[1], Value::Integer(7));
        assert_eq!(record[2], Value::Integer(42));
        assert_eq!(record[3], Value::Text("sql".into()));
        assert_eq!(record[4], Value::Text("read_rows".into()));
        assert_eq!(
            record[5],
            Value::Integer(correlation.session.generation as i64)
        );
        assert!(matches!(record[6], Value::Integer(ms) if ms >= 0));
        assert_eq!(record[7], Value::Text(category.into()));
        assert_eq!(record[8], Value::Text(cleanup.into()));
    }
    let diagnostic = format!("{error:?} {error} {rows:?}");
    drop(audit);
    let bytes = fs::read(path).expect("隔离 SQLite 原始文件");
    for marker in [
        reference,
        cursor,
        credential,
        dsn,
        "SYNTHETIC_SQL",
        row,
        raw_driver_error,
    ] {
        assert!(!diagnostic.contains(marker));
        assert!(!bytes
            .windows(marker.len())
            .any(|window| window == marker.as_bytes()));
    }
}
