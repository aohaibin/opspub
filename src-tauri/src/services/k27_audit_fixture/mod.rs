use super::*;
use crate::database::mcp_asset_scope::{McpAssetSelection, McpTokenMetadata};
use crate::models::{McpTaskStatus, NewMcpOperationTask, NewMcpTaskStep, WorkbenchCommandResult};
use rusqlite::{Connection, OpenFlags};
use std::any::TypeId;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const ACTION: &str = "df -h";
const VERIFY: &str = "uptime";
const ALIAS: &str = "fixture-server";
const TASK: &str = "fixture-task";

type BackgroundJob = Box<dyn FnOnce()>;

thread_local! {
    static JOB: RefCell<Option<BackgroundJob>> = RefCell::new(None);
    static FIXTURE_DB: RefCell<Option<PathBuf>> = RefCell::new(None);
}

mod tauri {
    pub(super) mod async_runtime {
        pub(in super::super) fn spawn_blocking(job: impl FnOnce() + 'static) {
            // Let the test inspect the approval response before the queued job runs.
            super::super::JOB.with(|slot| assert!(slot.replace(Some(Box::new(job))).is_none()));
        }
    }
}

struct FixtureState {
    db: Database,
    path: PathBuf,
    notifications: RefCell<Vec<(String, i64, Value)>>,
    worker_results: RefCell<Vec<Result<(), String>>>,
}

#[derive(Clone)]
struct AppHandle(Rc<FixtureState>);

impl AppHandle {
    fn state<T: 'static>(&self) -> &FixtureState {
        assert_eq!(TypeId::of::<T>(), TypeId::of::<crate::state::AppState>());
        &self.0
    }
}

fn emit(_: &AppHandle, _: &str, _: &str, _: Option<&str>, _: bool) {}

fn emit_approval_changed(app: &AppHandle) {
    // An independent connection observes exactly what was durable when notified.
    let snapshot = snapshot(&app.0.path);
    app.0.notifications.borrow_mut().push((
        snapshot["task"]["status"]
            .as_str()
            .expect("task status")
            .into(),
        snapshot["execution_audits"].as_i64().expect("audit count"),
        snapshot["audit_status"].clone(),
    ));
}

struct WorkbenchService;

impl WorkbenchService {
    fn execute_with_timeout(
        _: &Database,
        request: WorkbenchCommandRequest,
        _: u32,
    ) -> Result<WorkbenchCommandResult, AppError> {
        assert!(request.password.is_none());
        assert!(request.private_key_path.is_none());
        assert!(request.passphrase.is_none());
        assert_eq!(request.server_id, 1);
        let path = FIXTURE_DB.with(|slot| slot.borrow().clone().expect("synthetic database path"));
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let stdout = match request.command.as_str() {
            ACTION => {
                conn.execute("INSERT INTO k27_marker VALUES ('done')", [])?;
                "fixture-action-done"
            }
            VERIFY => {
                assert_eq!(scalar(&conn, "SELECT count(*) FROM k27_marker"), 1);
                conn.execute("INSERT INTO k27_verification VALUES ('checked')", [])?;
                "fixture-verified"
            }
            other => panic!("fixture received unexpected request: {other}"),
        };
        Ok(WorkbenchCommandResult {
            stdout: stdout.into(),
            stderr: String::new(),
            exit_code: 0,
        })
    }
}

// Concrete desktop, deployment and SSH handlers stay outside the fixture.
fn run_service_preflight(db: &Database, server_id: i64, command: &str) -> Result<(), AppError> {
    assert_eq!(command, ACTION);
    assert!(service_preflight_command(command).is_none());
    super::run_service_preflight(db, server_id, command)
}

fn execute_approved_chat_plan(
    _: &AppHandle,
    _: i64,
    _: &AiApproval,
    _: &ActionPlan,
) -> Result<(), AppError> {
    panic!("fixture encountered a non-MCP approval");
}

struct DeploymentService;

impl DeploymentService {
    fn is_mcp_deployment_command(command: &str) -> bool {
        assert_eq!(command, ACTION);
        super::DeploymentService::is_mcp_deployment_command(command)
    }

    fn execute_mcp_command(
        _: AppHandle,
        _: &str,
        _: &str,
        _: u32,
        _: uuid::Uuid,
    ) -> Result<WorkbenchCommandResult, AppError> {
        panic!("fixture cannot deploy");
    }

    fn mcp_deployment_marker(_: &str) -> Option<(String, String, String, String)> {
        panic!("fixture cannot resolve deployment markers");
    }

    fn record_mcp_verification(
        _: &Database,
        _: uuid::Uuid,
        _: &str,
        _: bool,
        _: &str,
    ) -> Result<(), AppError> {
        panic!("fixture cannot record deployment verification");
    }
}

mod worker {
    use super::*;

    include!("worker_source.rs");

    pub(super) fn call(app: AppHandle, approval_id: i64, task_id: String) -> Result<(), AppError> {
        execute_queued_mcp_approval(app, approval_id, task_id)
    }
}

fn execute_queued_mcp_approval(app: AppHandle, id: i64, task_id: String) -> Result<(), AppError> {
    let result = worker::call(app.clone(), id, task_id);
    app.0
        .worker_results
        .borrow_mut()
        .push(result.as_ref().map(|_| ()).map_err(ToString::to_string));
    result
}

struct CopilotService;
include!("approval_source.rs");

const INJECT_FAILURE: &str = "
    CREATE TRIGGER fixture_fail_execution_audit
    BEFORE INSERT ON audit_logs WHEN NEW.user = 'copilot'
    BEGIN
        SELECT RAISE(ABORT, 'fixture execution audit storage failure');
    END;
";

fn scalar(conn: &Connection, statement: &str) -> i64 {
    conn.query_row(statement, [], |row| row.get(0))
        .expect("fixture scalar")
}

fn snapshot(path: &Path) -> Value {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("read synthetic snapshot");
    let statement = "
        SELECT json_object(
            'task', (SELECT json_object('id',id,'status',status,'updated_at',updated_at,
                       'error_code',error_code,'result',result) FROM mcp_operation_tasks),
            'approval', (SELECT json_object('id',id,'status',status,'finished_at',finished_at,
                           'result',result) FROM ai_approvals),
            'plan', (SELECT json_object('id',id,'status',status,'updated_at',updated_at)
                     FROM action_plans),
            'batch', (SELECT json_object('id',id,'status',status,'finished_at',finished_at)
                      FROM approval_batches),
            'steps', (SELECT json_group_array(json_object('id',id,'kind',kind,'status',status,
                       'result',result,'exit_code',exit_code,'finished_at',finished_at))
                      FROM (SELECT * FROM mcp_operation_task_steps ORDER BY sequence)),
            'approval_events', (SELECT json_group_array(json_object('type',event_type,
                                'actor',actor,'detail',details,'time',created_at))
                                FROM (SELECT * FROM approval_events ORDER BY id)),
            'audit_logs', (SELECT json_group_array(json_object('id',id,'server_alias',server_alias,
                           'command',command,'actor',user,'result',result,'time',created_at,
                           'approval_id',approval_id,'task_id',task_id,'event_type',event_type))
                           FROM (SELECT * FROM audit_logs ORDER BY id)),
            'action_calls', (SELECT count(*) FROM k27_marker),
            'verification_calls', (SELECT count(*) FROM k27_verification),
            'execution_audits', (SELECT count(*) FROM audit_logs WHERE user='copilot'),
            'audit_status', (SELECT audit_status FROM mcp_operation_tasks),
            'outbox', (SELECT json_object('approval_id',approval_id,'task_id',task_id,
                       'event_type',event_type,'executed_at',executed_at,'result',result)
                       FROM mcp_execution_audits)
        )";
    let payload: String = conn
        .query_row(statement, [], |row| row.get(0))
        .expect("snapshot SQL");
    serde_json::from_str(&payload).expect("snapshot JSON")
}

fn record(path: &Path, phase: &str) -> Value {
    let value = snapshot(path);
    println!("{} {} {}", chrono::Utc::now().to_rfc3339(), phase, value);
    value
}

struct FixtureLogger;

impl log::Log for FixtureLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Error
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            println!(
                "{} {} {}",
                chrono::Utc::now().to_rfc3339(),
                record.level(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

fn run_scenario(inject_failure: bool, worker_repair: bool, outbox_failure: bool) {
    static LOGGER: FixtureLogger = FixtureLogger;
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Error);
    let dir = tempfile::Builder::new()
        .prefix(if inject_failure {
            "k27-fault-"
        } else {
            "k27-control-"
        })
        .tempdir()
        .expect("fresh scenario directory")
        .keep();
    let path = dir.join("synthetic.sqlite");
    println!("synthetic_db={}", path.display());
    let db = Database::init(path.to_str().expect("UTF-8 path")).expect("migrated fixture database");
    let conn = Connection::open(&path).expect("synthetic fixture setup");
    conn.execute_batch(
        "CREATE TABLE k27_marker (value TEXT NOT NULL);
         CREATE TABLE k27_verification (value TEXT NOT NULL);",
    )
    .expect("marker tables");
    FIXTURE_DB.with(|slot| slot.replace(Some(path.clone())));

    db.set_ai_lock_until(Some(-1))
        .expect("normal AI unlock on fixture");
    let server_id = db
        .add_server(
            ALIAS,
            "192.0.2.1",
            22,
            "fixture",
            "password",
            "[]",
            "fixture",
            "approval",
            "linux",
            "x86_64",
            false,
            false,
            None,
            "",
        )
        .expect("synthetic server metadata");
    let ids = [server_id];
    let scope = db
        .preview_mcp_token_scope(McpAssetSelection::ServerIds(&ids))
        .expect("preview normal asset scope");
    let hint = "fixture-metadata-only";
    let (token_id, asset_count) = db
        .add_pending_mcp_token(
            McpTokenMetadata {
                name: "fixture",
                client: "custom",
                server_scope: ALIAS,
                tool_scope: "request_approval",
                expires_at: None,
                token_hint: hint,
            },
            McpAssetSelection::ServerIds(&ids),
            &scope.scope_confirmation,
        )
        .expect("synthetic scoped metadata");
    db.activate_pending_mcp_token(token_id, hint, asset_count)
        .expect("activate synthetic token metadata");

    let now = chrono::Utc::now().timestamp();
    let request = NewMcpOperationTask {
        id: TASK.into(),
        token_id,
        source_client: "custom".into(),
        idempotency_key: "fixture-request".into(),
        request_sha256: format!("{:x}", Sha256::digest(b"k27 synthetic request")),
        plan_id: None,
        summary: "fixture operation".into(),
        status: McpTaskStatus::Draft,
        created_at: now,
        expires_at: now + 900,
        result: Some(json!({
            "taskId": TASK, "executionState": "not_executed", "approvalCreated": false,
            "target": {"serverId": server_id},
            "steps": [{"id": "fixture-command", "command": ACTION, "verificationCommand": VERIFY}],
        }).to_string()),
        skill_ids: vec![],
        steps: vec![
            NewMcpTaskStep {
                id: "fixture-command".into(),
                sequence: 0,
                kind: "command".into(),
                target_server_id: Some(server_id),
                input_sha256: mcp_policy_input_sha256(ACTION),
            },
            NewMcpTaskStep {
                id: "fixture-verification".into(),
                sequence: 1,
                kind: "verification".into(),
                target_server_id: Some(server_id),
                input_sha256: mcp_policy_input_sha256(VERIFY),
            },
        ],
    };
    assert!(
        db.create_mcp_operation_task(&request)
            .expect("create draft")
            .1
    );
    let app = AppHandle(Rc::new(FixtureState {
        db,
        path: path.clone(),
        notifications: RefCell::new(Vec::new()),
        worker_results: RefCell::new(Vec::new()),
    }));
    let approval = CopilotService::request_mcp_approval(&app, token_id, "custom", TASK)
        .expect("ordinary approval request");
    assert_eq!(approval.status, "pending");
    let response = CopilotService::approve_and_execute(app.clone(), approval.id)
        .expect("ordinary approval accepted and worker queued");
    println!(
        "approval_call=Ok approval_id={} status={}",
        response.id, response.status
    );
    assert_eq!(response.status, "executing");
    let queued = record(&path, "queued");
    assert_eq!(queued["task"]["status"], "queued");
    assert_eq!(queued["action_calls"], 0);
    assert_eq!(queued["execution_audits"], 0);

    if inject_failure {
        conn.execute_batch(if outbox_failure {
            "CREATE TRIGGER fixture_fail_execution_audit BEFORE INSERT ON mcp_execution_audits
             BEGIN SELECT RAISE(ABORT,'fixture outbox insert failure'); END;"
        } else { INJECT_FAILURE })
            .expect("inject synthetic insert failure");
        println!("failure_injection={}", INJECT_FAILURE.trim());
    }
    let job = JOB.with(|slot| slot.take()).expect("queued work closure");
    job();

    let after = record(&path, "after_worker");
    let results = app.0.worker_results.borrow().clone();
    let notifications = app.0.notifications.borrow().clone();
    println!(
        "after_worker results={} notifications={}",
        json!(results),
        json!(notifications)
    );
    assert_eq!(
        notifications,
        vec![("pending_approval".into(), 0, Value::Null),
             ("succeeded".into(), if inject_failure { 0 } else { 1 },
              json!(if inject_failure { "failed" } else { "persisted" }))]
    );
    assert_eq!(after["task"]["status"], "succeeded");
    assert!(after["task"]["error_code"].is_null());
    assert_eq!(after["task"]["result"], after["approval"]["result"]);
    assert_eq!(after["approval"]["status"], "completed");
    assert_eq!(after["plan"]["status"], "completed");
    assert_eq!(after["batch"]["status"], "completed");
    assert_eq!(
        after["task"]["updated_at"],
        after["approval"]["finished_at"]
    );
    assert_eq!(
        after["plan"]["updated_at"],
        after["approval"]["finished_at"]
    );
    assert_eq!(
        after["batch"]["finished_at"],
        after["approval"]["finished_at"]
    );
    assert_eq!(after["steps"][0]["status"], "succeeded");
    assert_eq!(after["steps"][1]["status"], "succeeded");
    assert_eq!(after["action_calls"], 1);
    assert_eq!(after["verification_calls"], 1);
    assert_eq!(
        after["approval_events"]
            .as_array()
            .expect("approval events")
            .len(),
        1
    );
    assert_eq!(after["approval_events"][0]["type"], "created");
    if inject_failure {
        assert_eq!(results.len(), 1);
        assert!(results[0].is_err());
        assert_eq!(after["execution_audits"], 0);
        assert_eq!(after["audit_status"], "failed");
        let failed = app.0.db.get_mcp_operation_task(token_id, TASK).expect("task").expect("exists");
        assert_eq!(failed.audit_status.as_deref(), Some("failed"));
        let response = crate::services::mcp::read_mcp_task_status_response(
            &app.0.db, token_id, "custom", json!(1), &json!({"taskId": TASK}),
        );
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(response["result"]["structuredContent"]["auditStatus"], "failed");
        // Failure is stable across retries and never re-enters either inert adapter.
        assert!(matches!(
            CopilotService::approve_and_execute(app.clone(), approval.id),
            Err(AppError::Custom(_))
        ));
        assert!(execute_queued_mcp_approval(app.clone(), approval.id, TASK.into()).is_err());
        assert_eq!(snapshot(&path)["action_calls"], 1);
        assert_eq!(snapshot(&path)["verification_calls"], 1);
        conn.execute_batch("DROP TRIGGER fixture_fail_execution_audit;")
            .expect("restore audit storage");
    } else {
        assert_eq!(results, vec![Ok(())]);
        assert_eq!(after["execution_audits"], 1);
        let audit = &after["audit_logs"][2];
        assert_eq!(audit["actor"], "copilot");
        assert_eq!(audit["server_alias"], "server_id=1");
        assert_eq!(audit["command"], format!("sha256:{:x}", Sha256::digest(ACTION.as_bytes())));
        assert_eq!(audit["result"], "success");
        assert!(!audit["time"].as_str().expect("audit time").is_empty());
        assert_eq!(audit["approval_id"], approval.id);
        assert_eq!(audit["task_id"], TASK);
        assert_eq!(audit["event_type"], "execution_finished");
    }

    // Reopen the durable store before repair. No runtime job survives this boundary.
    drop(app);
    let db = Database::init(path.to_str().expect("path")).expect("reopen before repair");
    let app = AppHandle(Rc::new(FixtureState {
        db, path: path.clone(), notifications: RefCell::new(Vec::new()),
        worker_results: RefCell::new(Vec::new()),
    }));
    assert!(app.0.db.recover_mcp_operation_tasks(chrono::Utc::now().timestamp())
        .expect("normal restart recovery").is_empty());
    if outbox_failure {
        assert_eq!(snapshot(&path)["task"]["status"], "succeeded");
        assert_eq!(snapshot(&path)["audit_status"], "failed");
    }
    if worker_repair {
        execute_queued_mcp_approval(app.clone(), approval.id, TASK.into())
            .expect("same worker repairs only its audit");
    } else {
        // Same service called by the authenticated MCP get_task_status entry point.
        assert!(super::read_mcp_task_status(&app.0.db, token_id + 1, "custom", TASK).is_err());
        assert!(super::read_mcp_task_status(&app.0.db, token_id, "wrong-client", TASK).is_err());
        for (owner, source) in [(token_id + 1, "custom"), (token_id, "wrong-client")] {
            let denied = crate::services::mcp::read_mcp_task_status_response(
                &app.0.db, owner, source, json!(1), &json!({"taskId": TASK}),
            );
            assert_eq!(denied["result"]["isError"], true);
        }
        assert_eq!(snapshot(&path)["audit_status"], if inject_failure { "failed" } else { "persisted" });
        let response = crate::services::mcp::read_mcp_task_status_response(
            &app.0.db, token_id, "custom", json!(1), &json!({"taskId": TASK}),
        );
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(response["result"]["structuredContent"]["taskStatus"], "succeeded");
        assert_eq!(response["result"]["structuredContent"]["auditStatus"], "persisted");
    }
    assert!(JOB.with(|slot| slot.borrow().is_none()));
    assert_eq!(snapshot(&path)["audit_status"], "persisted");
    let (same_task, is_new) = app
        .0
        .db
        .create_mcp_operation_task(&request)
        .expect("same request replay");
    require_current_mcp_policy_inputs(&app.0.db, &same_task)
        .expect("terminal result remains readable");
    assert_eq!(same_task.id, TASK);
    assert_eq!(same_task.status, McpTaskStatus::Succeeded);
    assert!(!is_new);
    println!(
        "same_request_db_replay is_new={is_new} task_id={} status={}",
        same_task.id,
        same_task.status.as_str()
    );
    let worker_retry = execute_queued_mcp_approval(app.clone(), approval.id, TASK.into());
    assert!(worker_retry.is_ok());
    println!("same_worker_retry={worker_retry:?}");
    let repaired_task = app.0.db.get_mcp_operation_task(token_id, TASK).expect("task").expect("exists");
    assert_eq!(repaired_task.audit_status.as_deref(), Some("persisted"));
    for _ in 0..3 {
        CopilotService::approve_and_execute(app.clone(), approval.id).expect("repeat repair");
        execute_queued_mcp_approval(app.clone(), approval.id, TASK.into()).expect("repeat worker");
    }
    assert!(JOB.with(|slot| slot.borrow().is_none()));

    drop(app);
    drop(conn);
    let replayed = record(&path, "reopened_after_retries");
    assert_eq!(replayed["task"], after["task"]);
    assert_eq!(replayed["approval"], after["approval"]);
    assert_eq!(replayed["plan"], after["plan"]);
    assert_eq!(replayed["batch"], after["batch"]);
    assert_eq!(replayed["steps"], after["steps"]);
    assert_eq!(replayed["approval_events"], after["approval_events"]);
    assert_eq!(replayed["action_calls"], 1);
    assert_eq!(replayed["verification_calls"], 1);
    assert_eq!(replayed["execution_audits"], 1);
    assert_eq!(replayed["audit_status"], "persisted");
    if outbox_failure {
        assert!(after["outbox"].is_null());
        assert_eq!(replayed["outbox"]["executed_at"], after["approval"]["finished_at"]);
    } else if !inject_failure {
        assert_eq!(replayed["outbox"], after["outbox"]);
    }
    let audit = &replayed["audit_logs"][2];
    assert_eq!(audit["approval_id"], approval.id);
    assert_eq!(audit["task_id"], TASK);
    assert_eq!(audit["event_type"], "execution_finished");
    assert_eq!(audit["result"], "success");
    assert!(audit["command"].as_str().expect("command hash").starts_with("sha256:"));
}

#[test]
fn ordinary_audit_write_control() {
    run_scenario(false, false, false);
}

#[test]
fn execution_audit_failure_is_visible_and_repairs_without_replay() {
    run_scenario(true, false, false);
}

#[test]
fn worker_retry_repairs_audit_after_reopen_without_replay() {
    run_scenario(true, true, false);
}

// The inert harness substitutes only runtime and action adapters. Keep copied control flow
// byte-equivalent to the production functions so future changes cannot bypass this regression.
#[test]
fn inert_fixture_matches_production_control_flow() {
    let source = include_str!("../copilot.rs").replace("\r\n", "\n");
    let methods = include_str!("approval_source.rs").replace("\r\n", "\n");
    for signature in ["    pub fn request_mcp_approval(", "    pub fn approve_and_execute(", "    fn approve_bound_mcp("] {
        let start = methods.find(signature).expect("fixture signature");
        let end = start + methods[start..].find("\n    }\n").expect("method end") + "\n    }".len();
        assert!(source.contains(&methods[start..end]), "{signature}");
    }
    assert!(source.contains(include_str!("worker_source.rs").replace("\r\n", "\n").trim_end()));
}

#[test]
fn outbox_insert_failure_preserves_terminal_results_and_status_read_repairs_after_reopen() {
    run_scenario(true, false, true);
}
