use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, Once},
};

use crate::database_agent_protocol::{ConnectionParams, ListObjectsParams, ListParams, PageParams};

use super::*;

struct Fixture {
    marker: PathBuf,
    agent: DatabaseAgent,
    _files: TempDir,
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let files = tempfile::tempdir().expect("fixture directory");
        let marker = files.path().join("workspace-path");
        let exe = files
            .path()
            .join(format!("synthetic_agent{}", std::env::consts::EXE_SUFFIX));
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
        let source = Path::new(file!()).with_file_name("synthetic_agent.rs");
        assert!(Command::new(rustc)
            .args(["--edition", "2021"])
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .status()
            .expect("compile synthetic peer")
            .success());
        let agent =
            DatabaseAgent::for_trusted_executable(exe, vec![mode.into(), marker.clone().into()]);
        Self {
            marker,
            agent,
            _files: files,
        }
    }

    fn workspace(&self) -> PathBuf {
        PathBuf::from(fs::read_to_string(&self.marker).expect("synthetic workspace marker"))
    }
}

fn params(timeout_ms: u32) -> ConnectionParams {
    ConnectionParams {
        connection_ref: "cr_090898a5-c6f7-400a-af1c-da951c28ae00"
            .to_owned()
            .try_into()
            .expect("synthetic reference"),
        timeout_ms: timeout_ms.try_into().expect("valid timeout"),
    }
}

fn namespaces(budget: u32) -> Call {
    Call::ListNamespaces(ListParams {
        connection: params(budget),
        page: PageParams {
            limit: 1.try_into().expect("valid limit"),
            cursor: None,
        },
    })
}

fn code(result: Result<Reply, RpcError>) -> RpcError {
    match result {
        Err(reason) => reason,
        Ok(_) => panic!("expected a fixed error"),
    }
}

async fn until(mut check: impl FnMut() -> bool) {
    timeout(Duration::from_secs(5), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("fixture event before deadline");
}

#[tokio::test]
async fn transport_negotiates_and_checks_capabilities_and_error_codes() {
    let mut fixture = Fixture::new("normal");
    fixture.agent.start().await.expect("handshake");
    assert_eq!(
        fixture.agent.status(),
        AgentStatus::Ready(vec![Capability::TestConnection, Capability::ListNamespaces])
    );
    let reply = fixture
        .agent
        .execute(
            Call::TestConnection(params(2_000)),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(reply, Ok(Reply::TestConnection(result)) if result.latency_ms == 7));
    let unsupported = Call::ListObjects(ListObjectsParams {
        connection: params(2_000),
        namespace: "synthetic".to_string().try_into().expect("identifier"),
        page: PageParams {
            limit: 1.try_into().expect("valid limit"),
            cursor: None,
        },
    });
    assert_eq!(
        code(
            fixture
                .agent
                .execute(unsupported, CancellationToken::new())
                .await
        ),
        RpcError::Unsupported
    );
    fixture.agent.stop().await.expect("stop");

    let mut fixture = Fixture::new("error");
    fixture.agent.start().await.expect("handshake");
    let reason = code(
        fixture
            .agent
            .execute(namespaces(2_000), CancellationToken::new())
            .await,
    );
    assert_eq!(reason, RpcError::RemoteFailure);
    assert_eq!(reason.resource_code(), "RESOURCE_REMOTE_FAILURE");
    assert!(matches!(fixture.agent.status(), AgentStatus::Ready(_)));
    let wire = serde_json::to_string(&reason).expect("error serialization");
    assert!(wire.contains("-32010"));
    assert!(!wire.contains("DB35_SECRET"));
    fixture.agent.stop().await.expect("stop");
}

#[tokio::test]
async fn transport_rejects_bad_handshake_and_reaps() {
    for (mode, reason) in [
        ("version", RpcError::VersionMismatch),
        ("wrong-id", RpcError::InvalidRequest),
        ("oversize", RpcError::InvalidRequest),
        ("undecodable", RpcError::InvalidRequest),
        ("handshake-timeout", RpcError::ConnectTimeout),
    ] {
        let mut fixture = Fixture::new(mode);
        assert_eq!(fixture.agent.start().await, Err(reason), "{mode}");
        assert_eq!(fixture.agent.status(), AgentStatus::Crashed(reason));
        assert!(!fixture.workspace().exists(), "{mode}");
        fixture
            .agent
            .stop()
            .await
            .expect("failed handshake cleaned");
    }
    assert_eq!(
        RpcError::VersionMismatch.resource_code(),
        "RESOURCE_AGENT_UNAVAILABLE"
    );
    assert_eq!(
        RpcError::ConnectTimeout.resource_code(),
        "RESOURCE_CONNECT_TIMEOUT"
    );
}

#[tokio::test]
async fn transport_timeout_discards_partial_late_response_and_ack() {
    let mut fixture = Fixture::new("late-first");
    fixture.agent.start().await.expect("handshake");
    let timed_out = fixture
        .agent
        .execute(namespaces(500), CancellationToken::new())
        .await;
    assert_eq!(code(timed_out), RpcError::OperationTimeout);
    let next = fixture
        .agent
        .execute(
            Call::TestConnection(params(2_000)),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(next, Ok(Reply::TestConnection(result)) if result.latency_ms == 7));
    assert!(fixture.workspace().join("sent-cancel").is_file());
    fixture.agent.stop().await.expect("stop");
}

#[tokio::test]
async fn transport_cancels_with_ack_first_and_reuses_same_session() {
    for mode in ["ack-first", "cancelled"] {
        let mut fixture = Fixture::new(mode);
        fixture.agent.start().await.expect("handshake");
        let cancel = CancellationToken::new();
        let pending = tokio::spawn(fixture.agent.execute(namespaces(7_000), cancel.clone()));
        let workspace = fixture.workspace();
        until(|| workspace.join("request-active").is_file()).await;
        let queued_cancel = CancellationToken::new();
        queued_cancel.cancel();
        assert_eq!(
            code(
                fixture
                    .agent
                    .execute(namespaces(2_000), queued_cancel)
                    .await
            ),
            RpcError::Cancelled
        );
        assert_eq!(
            code(
                fixture
                    .agent
                    .execute(namespaces(20), CancellationToken::new())
                    .await
            ),
            RpcError::OperationTimeout
        );
        cancel.cancel();
        let cancelled = code(pending.await.expect("request join"));
        assert_eq!(cancelled, RpcError::Cancelled);
        assert_eq!(cancelled.resource_code(), "RESOURCE_CANCELLED");
        let next = fixture
            .agent
            .execute(
                Call::TestConnection(params(2_000)),
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(next, Ok(Reply::TestConnection(_))));
        assert!(workspace.join("sent-cancel").is_file());
        fixture.agent.stop().await.expect("stop");
    }
}

#[tokio::test]
async fn lifecycle_unanswered_cancel_retires_process_until_explicit_restart() {
    let mut fixture = Fixture::new("ignore");
    fixture.agent.start().await.expect("handshake");
    let workspace = fixture.workspace();
    let timed_out = fixture
        .agent
        .execute(Call::TestConnection(params(400)), CancellationToken::new())
        .await;
    assert_eq!(code(timed_out), RpcError::ConnectTimeout);
    until(|| fixture.agent.status() == AgentStatus::Crashed(RpcError::AgentUnavailable)).await;
    assert!(!workspace.exists());
    fixture.agent.restart().await.expect("explicit restart");
    assert_ne!(workspace, fixture.workspace());
    assert!(!fixture.workspace().join("request-active").exists());
    fixture.agent.stop().await.expect("stop restarted process");
}

#[tokio::test]
async fn lifecycle_detects_idle_and_request_crashes_and_restarts() {
    let mut active = Fixture::new("crash");
    active.agent.start().await.expect("handshake");
    let workspace = active.workspace();
    let reason = code(
        active
            .agent
            .execute(namespaces(2_000), CancellationToken::new())
            .await,
    );
    assert_eq!(reason, RpcError::AgentUnavailable);
    assert_eq!(reason.resource_code(), "RESOURCE_AGENT_UNAVAILABLE");
    until(|| active.agent.status() == AgentStatus::Crashed(reason)).await;
    assert!(!workspace.exists());
    active
        .agent
        .restart()
        .await
        .expect("restart after in-flight crash");
    assert_ne!(workspace, active.workspace());
    active.agent.stop().await.expect("stop");

    let mut idle = Fixture::new("idle-crash");
    idle.agent.start().await.expect("handshake");
    let workspace = idle.workspace();
    fs::write(workspace.join("exit-now"), b"").expect("trigger synthetic idle exit");
    until(|| idle.agent.status() == AgentStatus::Crashed(RpcError::AgentUnavailable)).await;
    assert!(!workspace.exists());
    idle.agent
        .restart()
        .await
        .expect("restart after idle crash");
    idle.agent.stop().await.expect("stop");
}

#[tokio::test]
async fn lifecycle_stop_cleans_isolated_workspace() {
    let mut fixture = Fixture::new("ignore");
    fixture.agent.start().await.expect("handshake");
    assert_eq!(fixture.agent.start().await, Err(RpcError::AgentUnavailable));
    let workspace = fixture.workspace();
    let pending = tokio::spawn(
        fixture
            .agent
            .execute(namespaces(7_000), CancellationToken::new()),
    );
    until(|| workspace.join("request-active").is_file()).await;
    fixture.agent.stop().await.expect("stop active process");
    assert_eq!(
        code(pending.await.expect("pending join")),
        RpcError::AgentUnavailable
    );
    assert_eq!(fixture.agent.status(), AgentStatus::Stopped);
    assert!(!workspace.exists());
    fixture.agent.stop().await.expect("stop is idempotent");
}

#[cfg(windows)]
#[tokio::test]
async fn cleanup_retries_locked_directory_and_blocks_start_and_restart() {
    use std::os::windows::fs::OpenOptionsExt;

    for restart_first in [false, true] {
        let mut fixture = Fixture::new("normal");
        fixture.agent.start().await.expect("handshake");
        let workspace = fixture.workspace();
        let lock = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(workspace.join("held-by-host"))
            .expect("lock synthetic workspace file");

        let first = if restart_first {
            fixture.agent.restart().await
        } else {
            fixture.agent.stop().await
        };
        let status = fixture.agent.status();
        let start_while_locked = fixture.agent.start().await;
        let restart_while_locked = fixture.agent.restart().await;
        let same_workspace = workspace == fixture.workspace();
        let directory_retained = workspace.is_dir();
        drop(lock);

        // 先执行清理重试，即使断言失败也回收隔离目录。
        let retry = if restart_first {
            fixture.agent.restart().await
        } else {
            fixture.agent.stop().await
        };
        let removed = !workspace.exists();
        let after_retry = fixture.agent.status();
        let final_stop = fixture.agent.stop().await;
        if !removed {
            fs::remove_dir_all(&workspace).expect("clean test workspace after failed retry");
        }
        println!(
            "restart_first={restart_first}, first={first:?}, state={status:?}, \
             start_while_locked={start_while_locked:?}, restart_while_locked={restart_while_locked:?}, \
             same_workspace={same_workspace}, retained={directory_retained}, \
             retry={retry:?}, removed={removed}, final_stop={final_stop:?}"
        );
        assert_eq!(first, Err(RpcError::AgentUnavailable));
        assert_eq!(status, AgentStatus::CleanupPending);
        assert_eq!(start_while_locked, Err(RpcError::AgentUnavailable));
        assert_eq!(restart_while_locked, Err(RpcError::AgentUnavailable));
        assert!(same_workspace && directory_retained);
        assert_eq!(retry, Ok(()));
        assert!(removed);
        if restart_first {
            assert!(matches!(after_retry, AgentStatus::Ready(_)));
            assert_ne!(workspace, fixture.workspace());
            assert!(!fixture.workspace().exists());
        } else {
            assert_eq!(after_retry, AgentStatus::Stopped);
        }
        assert_eq!(final_stop, Ok(()));
    }
}

#[test]
fn cleanup_explicit_stop_completes_before_runtime_shutdown() {
    let mut fixture = Fixture::new("hold-workspace-file");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("host runtime");
    runtime.block_on(fixture.agent.start()).expect("handshake");
    let workspace = fixture.workspace();
    #[cfg(windows)]
    assert_eq!(
        fs::remove_file(workspace.join("synthetic-work"))
            .expect_err("live child owns a non-deletable file handle")
            .raw_os_error(),
        Some(32) // ERROR_SHARING_VIOLATION
    );

    let stopped = runtime.block_on(fixture.agent.stop());
    let state = fixture.agent.status();
    let removed_before_shutdown = !workspace.exists();
    drop(fixture.agent);
    drop(runtime);
    println!(
        "stop={stopped:?}, state={state:?}, workspace_removed_before_runtime_shutdown={removed_before_shutdown}"
    );
    assert_eq!(stopped, Ok(()));
    assert_eq!(state, AgentStatus::Stopped);
    assert!(removed_before_shutdown);
    assert!(!workspace.exists());
}

#[tokio::test]
async fn lifecycle_abandoned_start_cleans_process_and_clears_session_on_stop() {
    let mut fixture = Fixture::new("handshake-timeout");
    let marker = fixture.marker.clone();
    let mut start = Box::pin(fixture.agent.start());
    tokio::select! {
        result = &mut start => panic!("handshake unexpectedly ended: {result:?}"),
        _ = until(|| marker.is_file()) => {}
    }
    let workspace = fixture_path(&marker);
    drop(start);
    until(|| !workspace.exists()).await;
    fixture.agent.stop().await.expect("reap abandoned start");
    assert_eq!(fixture.agent.status(), AgentStatus::Stopped);
}

fn fixture_path(marker: &Path) -> PathBuf {
    PathBuf::from(fs::read_to_string(marker).expect("synthetic workspace marker"))
}

#[tokio::test]
async fn lifecycle_rejects_invalid_executable_and_corrupt_reply() {
    let files = tempfile::tempdir().expect("fixture directory");
    let mut missing = DatabaseAgent::for_trusted_executable(files.path().join("missing"), vec![]);
    assert_eq!(missing.start().await, Err(RpcError::AgentUnavailable));
    missing.stop().await.expect("stop missing executable");
    let mut relative = DatabaseAgent::for_trusted_executable(PathBuf::from("relative"), vec![]);
    assert_eq!(relative.start().await, Err(RpcError::InvalidParams));
    relative.stop().await.expect("stop invalid executable");

    let mut fixture = Fixture::new("wrong-request");
    fixture.agent.start().await.expect("handshake");
    let reason = code(
        fixture
            .agent
            .execute(namespaces(2_000), CancellationToken::new())
            .await,
    );
    assert_eq!(reason, RpcError::InvalidRequest);
    until(|| fixture.agent.status() == AgentStatus::Crashed(reason)).await;
    assert!(!fixture.workspace().exists());
    fixture.agent.stop().await.expect("stop");
}

struct Capture;
static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "database_agent"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            LINES
                .lock()
                .expect("log capture")
                .push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

#[tokio::test]
async fn transport_logs_only_fixed_events() {
    // 日志全局只能注册一次。将捕获逻辑放到独立测试进程，避免与同 crate
    // 其他会设置 logger 的测试互相污染，保证全量回归时结果稳定。
    const CAPTURE_PROCESS: &str = "OPSPUB_DATABASE_AGENT_LOG_CAPTURE";
    if std::env::var_os(CAPTURE_PROCESS).is_none() {
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "services::database_agent::tests::transport_logs_only_fixed_events",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CAPTURE_PROCESS, "1")
            .output()
            .expect("isolated log capture");
        assert!(
            output.status.success(),
            "isolated log capture failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&Capture).expect("test logger");
        log::set_max_level(log::LevelFilter::Trace);
    });
    let mut fixture = Fixture::new("undecodable");
    assert_eq!(fixture.agent.start().await, Err(RpcError::InvalidRequest));
    fixture.agent.stop().await.expect("stop");
    let mut fixture = Fixture::new("error");
    fixture.agent.start().await.expect("handshake");
    assert_eq!(
        code(
            fixture
                .agent
                .execute(namespaces(2_000), CancellationToken::new())
                .await
        ),
        RpcError::RemoteFailure
    );
    fixture.agent.stop().await.expect("stop");
    let logs = LINES.lock().expect("log capture").join("\n");
    assert!(logs.contains("InvalidRequest"));
    assert!(logs.contains("v1"));
    for value in [
        "DB35_SECRET",
        "cr_090898a5",
        "synthetic_namespace",
        "workspace-path",
    ] {
        assert!(!logs.contains(value));
    }
}
