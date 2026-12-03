use std::{
    sync::{atomic::AtomicUsize, Barrier, Weak},
    thread,
    time::Duration,
};

use super::*;
use crate::{
    database_agent_protocol::{Capability, PageLimit, PageParams, TimeoutMs},
    services::{
        database_agent::{
            host_audit::{AuditError, CleanupStatus, Completion},
            host_policy::{
                evaluate, AdapterReadCapabilities, AuthenticatedSubject, ConnectionSnapshot,
                ReadRequest, ResourcePolicy,
            },
        },
        database_connection_ref::{AuthorizationScope, ReadOperation, ReadTarget},
    },
};

const CONNECTION: i64 = 42;
const REFERENCE: u64 = 17;
const ORIGINAL: &[u8] = b"DB36B_HOST_C_SYNTHETIC_ORIGINAL";
const ROTATED: &[u8] = b"DB36B_HOST_C_SYNTHETIC_ROTATED";
const CONFIG: SyntheticConfig = SyntheticConfig {
    host: "synthetic-host",
    port: 1234,
    account: "synthetic-account",
    namespace: "synthetic-namespace",
    tls_required: true,
    credentials_ref: REFERENCE,
};
const CAPABILITIES: &[Capability] = &[Capability::ReadRows];
const OPERATIONS: &[ReadOperation] = &[ReadOperation::ReadRows];

struct Fixture {
    host: HostExecution,
    session: SessionIdentity,
    transport: TransportIdentity,
    origin: Instant,
    elapsed: Arc<AtomicU64>,
    calls: AtomicUsize,
}

impl Fixture {
    fn new() -> Self {
        let origin = Instant::now();
        let elapsed = Arc::new(AtomicU64::new(0));
        let clock = elapsed.clone();
        let host = HostExecution::new(move || {
            origin + Duration::from_millis(clock.load(Ordering::SeqCst))
        });
        host.replace_config(CONNECTION, CONFIG)
            .expect("synthetic config");
        host.replace_credential(REFERENCE, Ok(ORIGINAL.to_vec()))
            .expect("synthetic credential");
        let (session, transport) = host.handoff().begin().expect("begin");
        host.handoff()
            .ready(session, transport, CAPABILITIES)
            .expect("ready");
        Self {
            host,
            session,
            transport,
            origin,
            elapsed,
            calls: AtomicUsize::new(0),
        }
    }

    fn version(&self) -> ConnectionVersion {
        self.host.version(CONNECTION).expect("version")
    }

    fn issue(&self, version: ConnectionVersion) -> (IssuedRead, RequestCorrelation) {
        let now = self.origin + Duration::from_millis(self.elapsed.load(Ordering::SeqCst));
        let valid_until = now + Duration::from_secs(5);
        let scope = AuthorizationScope::new(
            OPERATIONS.iter().copied(),
            [CONFIG.namespace.to_owned()],
            [(
                CONFIG.namespace.to_owned(),
                String::from("synthetic-object"),
            )],
        )
        .expect("scope");
        let frozen = evaluate(
            &AuthenticatedSubject {
                id: "synthetic-subject",
                permissions: OPERATIONS,
                valid_until,
            },
            &ResourcePolicy {
                subject_id: "synthetic-subject",
                connection: version,
                scope: &scope,
                valid_until,
            },
            &ConnectionSnapshot {
                version,
                saved_capabilities: CAPABILITIES,
                max_page_size: 10,
            },
            &AdapterReadCapabilities {
                connection: version,
                verified: CAPABILITIES,
            },
            ReadRequest {
                connection_id: CONNECTION,
                operation: ReadOperation::ReadRows,
                target: ReadTarget::object(CONFIG.namespace, "synthetic-object").expect("object"),
                page: Some(PageParams {
                    limit: PageLimit::try_from(3).expect("limit"),
                    cursor: None,
                }),
                budget: TimeoutMs::try_from(1_000).expect("budget"),
                started_at: now,
            },
            None,
            now,
        )
        .expect("frozen scope");
        let reserved = self
            .host
            .handoff()
            .reserve(self.session, self.transport, frozen)
            .expect("reserve");
        (
            self.host.handoff().issue(&reserved).expect("issue"),
            reserved.correlation(),
        )
    }

    fn consume<'a>(&'a self, issued: &'a IssuedRead) -> Result<PendingRead<'a>, ExecutionError> {
        self.host.consume(self.session, self.transport, issued)
    }

    fn rotate(&self) {
        self.host
            .replace_credential(REFERENCE, Ok(ROTATED.to_vec()))
            .expect("same-reference rotation");
    }

    fn adapter(&self, expected: &'static [u8]) -> impl SyntheticAdapter + '_ {
        self.adapter_with(expected, |_, _, _| Ok(()))
    }

    fn adapter_with<'a>(
        &'a self,
        expected: &'static [u8],
        during: impl FnOnce(&FrozenReadScope, &SyntheticConfig, &CancellationToken) -> Result<(), ()>
            + 'a,
    ) -> impl SyntheticAdapter + 'a {
        FakeAdapter {
            calls: &self.calls,
            expected,
            during,
        }
    }

    fn counts(&self) -> (usize, usize) {
        (
            self.host.lock().expect("state").reads,
            self.calls.load(Ordering::SeqCst),
        )
    }

    fn weak_secret(&self) -> Weak<Secret> {
        let state = self.host.lock().expect("state");
        let entry = &state.credentials.entries[&REFERENCE];
        Arc::downgrade(entry.value.as_ref().ok().expect("secret"))
    }
}

struct FakeAdapter<'a, F> {
    calls: &'a AtomicUsize,
    expected: &'static [u8],
    during: F,
}

impl<F> SyntheticAdapter for FakeAdapter<'_, F>
where
    F: FnOnce(&FrozenReadScope, &SyntheticConfig, &CancellationToken) -> Result<(), ()>,
{
    fn execute(
        self,
        scope: &FrozenReadScope,
        config: &SyntheticConfig,
        secret: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<(), ()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(secret == self.expected, "假适配器收到非预期凭据");
        (self.during)(scope, config, cancellation)
    }
}

#[test]
fn generations_stable_snapshot_reaches_single_adapter() {
    let fixture = Fixture::new();
    let version = fixture.version();
    let (issued, correlation) = fixture.issue(version);
    let weak = fixture.weak_secret();
    assert_eq!(fixture.counts(), (0, 0));
    let frame = fixture
        .consume(&issued)
        .expect("consume")
        .execute(
            fixture.adapter_with(ORIGINAL, |scope, config, cancellation| {
                assert!(scope.binding().connection == version);
                assert_eq!(u16::from(scope.page().expect("page").limit), 3);
                assert_eq!(config.host, CONFIG.host);
                assert_eq!(config.port, CONFIG.port);
                assert_eq!(config.account, CONFIG.account);
                assert_eq!(config.namespace, CONFIG.namespace);
                assert!(config.tls_required);
                assert_eq!(config.credentials_ref, REFERENCE);
                assert!(!cancellation.is_cancelled());
                assert!(fixture
                    .host
                    .cancellation_handle(correlation)
                    .expect("lookup")
                    .is_some());
                assert_eq!(weak.strong_count(), 2);
                Ok(())
            }),
        )
        .expect("execute");
    assert_eq!(frame.id(), correlation.request_id);
    assert!(fixture
        .host
        .cancellation_handle(correlation)
        .expect("lookup")
        .is_none());
    assert_eq!(weak.strong_count(), 1);
    assert_eq!(fixture.consume(&issued).err(), Some(ExecutionError::Denied));
    assert_eq!(fixture.counts(), (1, 1));
}

#[test]
fn generations_config_changes_and_rebuild_invalidate_the_old_snapshot() {
    let fixture = Fixture::new();
    let initial = fixture.version();
    let (issued, _) = fixture.issue(initial);
    for config in [
        SyntheticConfig {
            host: "changed-host",
            ..CONFIG
        },
        SyntheticConfig {
            port: 4321,
            ..CONFIG
        },
        SyntheticConfig {
            account: "changed-account",
            ..CONFIG
        },
        SyntheticConfig {
            namespace: "changed-namespace",
            ..CONFIG
        },
        SyntheticConfig {
            tls_required: false,
            ..CONFIG
        },
        CONFIG,
    ] {
        let previous = fixture.version();
        fixture
            .host
            .replace_config(CONNECTION, config)
            .expect("replace config");
        let current = fixture.version();
        assert_ne!(current.config_generation, previous.config_generation);
        assert_eq!(current.credential_generation, initial.credential_generation);
    }
    fixture.host.remove_config(CONNECTION).expect("remove");
    assert_eq!(
        fixture.host.version(CONNECTION).err(),
        Some(ExecutionError::ConfigurationInvalidated)
    );
    fixture
        .host
        .replace_config(CONNECTION, CONFIG)
        .expect("rebuild");
    assert_ne!(
        fixture.version().config_generation,
        initial.config_generation
    );
    assert_eq!(
        fixture.consume(&issued).err(),
        Some(ExecutionError::ConfigurationInvalidated)
    );
    // 复核失败撤掉待用引用，直接尝试 B 的原交接也拿不到执行凭证。
    assert!(fixture
        .host
        .handoff()
        .handoff(fixture.session, fixture.transport, &issued)
        .is_err());
    assert_eq!(fixture.counts(), (0, 0));
}

#[test]
fn generations_credential_rebuild_and_source_recreation_do_not_reuse_versions() {
    let fixture = Fixture::new();
    let initial = fixture.version();
    let (issued, _) = fixture.issue(initial);
    fixture.host.remove_credential(REFERENCE).expect("remove");
    assert_eq!(
        fixture.host.version(CONNECTION).err(),
        Some(ExecutionError::AuthenticationFailed)
    );
    fixture
        .host
        .replace_credential(REFERENCE, Ok(ORIGINAL.to_vec()))
        .expect("rebuild");
    let rebuilt = fixture.version();
    assert_ne!(rebuilt.credential_generation, initial.credential_generation);
    assert_eq!(rebuilt.config_generation, initial.config_generation);
    assert_eq!(
        fixture.consume(&issued).err(),
        Some(ExecutionError::CredentialInvalidated)
    );
    assert_eq!(fixture.counts(), (0, 0));
    let other = Fixture::new();
    let (old_for_new_source, _) = other.issue(rebuilt);
    assert_eq!(
        other.consume(&old_for_new_source).err(),
        Some(ExecutionError::ConfigurationInvalidated)
    );
    assert_eq!(other.counts(), (0, 0));
}

#[test]
fn generations_credential_faults_never_fall_back() {
    for invalid in [
        Err(SyntheticCredentialFault::Missing),
        Err(SyntheticCredentialFault::Corrupt),
        Err(SyntheticCredentialFault::Locked),
        Err(SyntheticCredentialFault::Unavailable),
        Ok(Vec::new()),
    ] {
        let fixture = Fixture::new();
        fixture
            .host
            .replace_credential(REFERENCE, invalid)
            .expect("inject credential fault");
        let (issued, correlation) = fixture.issue(fixture.version());
        let error = fixture
            .consume(&issued)
            .expect("consume")
            .execute(fixture.adapter(ORIGINAL))
            .err();
        assert_eq!(error, Some(ExecutionError::AuthenticationFailed));
        assert!(fixture
            .host
            .cancellation_handle(correlation)
            .expect("lookup")
            .is_none());
        assert_eq!(fixture.counts(), (1, 0));
    }
}

#[test]
fn race_same_reference_rotation_before_consume() {
    let fixture = Fixture::new();
    let old = fixture.version();
    let (issued, _) = fixture.issue(old);
    let gate = Barrier::new(2);
    thread::scope(|threads| {
        let worker = threads.spawn(|| {
            gate.wait();
            gate.wait();
            fixture.consume(&issued).err()
        });
        gate.wait();
        fixture.rotate();
        gate.wait();
        assert_eq!(
            worker.join().expect("worker"),
            Some(ExecutionError::CredentialInvalidated)
        );
    });

    let new = fixture.version();
    assert_eq!(new.config_generation, old.config_generation);
    assert_ne!(new.credential_generation, old.credential_generation);
    assert!(fixture
        .host
        .handoff()
        .handoff(fixture.session, fixture.transport, &issued)
        .is_err());
    assert_eq!(fixture.counts(), (0, 0));
    let (fresh, _) = fixture.issue(new);
    fixture
        .consume(&fresh)
        .expect("fresh handoff")
        .execute(fixture.adapter(ROTATED))
        .expect("fresh execution");
    assert_eq!(fixture.counts(), (1, 1));
}

#[test]
fn race_same_reference_rotation_after_consume_before_read() {
    let fixture = Fixture::new();
    let (issued, correlation) = fixture.issue(fixture.version());
    let pending = fixture.consume(&issued).expect("consume");
    let gate = Barrier::new(2);
    thread::scope(|threads| {
        let fixture = &fixture;
        let gate = &gate;
        let worker = threads.spawn(move || {
            gate.wait();
            gate.wait();
            pending.execute(fixture.adapter(ORIGINAL)).err()
        });
        gate.wait();
        fixture.rotate();
        gate.wait();
        assert_eq!(
            worker.join().expect("worker"),
            Some(ExecutionError::CredentialInvalidated)
        );
    });
    assert_eq!(fixture.counts(), (0, 0));
    assert!(fixture
        .host
        .cancellation_handle(correlation)
        .expect("lookup")
        .is_none());
}

#[test]
fn race_credential_or_config_change_after_read_discards_material_before_admission() {
    for rotate_credential in [true, false] {
        let fixture = Fixture::new();
        let (issued, correlation) = fixture.issue(fixture.version());
        let pending = fixture.consume(&issued).expect("consume");
        let secret = fixture.weak_secret();
        let gate = Barrier::new(2);
        thread::scope(|threads| {
            let fixture = &fixture;
            let gate = &gate;
            let worker = threads.spawn(move || {
                let read = pending.read_credential();
                gate.wait();
                gate.wait();
                read.and_then(|credentialed| credentialed.execute(fixture.adapter(ORIGINAL)))
                    .err()
            });
            gate.wait();
            if rotate_credential {
                fixture.rotate();
            } else {
                fixture
                    .host
                    .replace_config(
                        CONNECTION,
                        SyntheticConfig {
                            port: 4321,
                            ..CONFIG
                        },
                    )
                    .expect("replace config");
            }
            let owners_before_admission = secret.strong_count();
            gate.wait();
            let expected = if rotate_credential {
                ExecutionError::CredentialInvalidated
            } else {
                ExecutionError::ConfigurationInvalidated
            };
            assert_eq!(worker.join().expect("worker"), Some(expected));
            assert_eq!(
                owners_before_admission,
                if rotate_credential { 1 } else { 2 }
            );
        });
        assert_eq!(secret.strong_count(), if rotate_credential { 0 } else { 1 });
        assert_eq!(fixture.counts(), (1, 0));
        assert!(fixture
            .host
            .cancellation_handle(correlation)
            .expect("lookup")
            .is_none());
    }
}

#[test]
fn race_competing_consumers_register_and_invoke_only_once() {
    let fixture = Fixture::new();
    let (issued, correlation) = fixture.issue(fixture.version());
    let gate = Barrier::new(2);
    let compete = || {
        gate.wait();
        fixture.consume(&issued)?.execute(fixture.adapter(ORIGINAL))
    };
    thread::scope(|threads| {
        let first = threads.spawn(compete);
        let second = threads.spawn(compete);
        let results = [
            first.join().expect("first worker"),
            second.join().expect("second worker"),
        ];
        assert_eq!(
            results
                .iter()
                .filter_map(|result| result.as_ref().ok())
                .map(Request::id)
                .collect::<Vec<_>>(),
            [correlation.request_id]
        );
        assert_eq!(
            results
                .iter()
                .filter_map(|result| result.as_ref().err())
                .collect::<Vec<_>>(),
            [&ExecutionError::Denied]
        );
    });
    assert_eq!(fixture.counts(), (1, 1));
    assert!(fixture
        .host
        .cancellation_handle(correlation)
        .expect("lookup")
        .is_none());
}

#[test]
fn race_admission_registers_before_callback_and_releases_on_return() {
    use std::sync::mpsc;

    let fixture = Fixture::new();
    let (issued, correlation) = fixture.issue(fixture.version());
    let secret = fixture.weak_secret();
    let pending = fixture.consume(&issued).expect("consume");
    let (entered, adapter_entered) = mpsc::channel();
    let (resume, adapter_resume) = mpsc::channel();
    let timeout = Duration::from_secs(5);
    thread::scope(|threads| {
        let fixture = &fixture;
        let worker = threads.spawn(move || {
            pending.execute(fixture.adapter_with(ORIGINAL, |_, _, cancellation| {
                entered.send(()).expect("callback entered");
                adapter_resume
                    .recv_timeout(timeout)
                    .expect("resume callback");
                assert!(cancellation.is_cancelled());
                Ok(())
            }))
        });
        adapter_entered.recv_timeout(timeout).expect("admitted");
        let cancellation = fixture
            .host
            .cancellation_handle(correlation)
            .expect("lookup")
            .expect("registered");
        assert!(!cancellation.is_cancelled());
        fixture.rotate();
        assert_eq!(secret.strong_count(), 1);
        assert_eq!(
            fixture
                .host
                .handoff()
                .close(fixture.session, fixture.transport)
                .expect("close"),
            1
        );
        assert_eq!(
            fixture
                .host
                .handoff()
                .retire(fixture.session, fixture.transport),
            Err(HandoffError::NotDrained)
        );
        // 模拟后续编排持有句柄。C 只验证句柄关联和生命周期。
        cancellation.cancel();
        resume.send(()).expect("resume callback");
        assert_eq!(
            worker
                .join()
                .expect("worker")
                .expect("admitted request")
                .id(),
            correlation.request_id
        );
    });
    assert_eq!(fixture.counts(), (1, 1));
    assert_eq!(secret.strong_count(), 0);
    assert!(fixture
        .host
        .cancellation_handle(correlation)
        .expect("lookup")
        .is_none());
    fixture
        .host
        .handoff()
        .retire(fixture.session, fixture.transport)
        .expect("retire");
}

#[test]
fn race_deadline_or_close_before_read_or_admission_stops_callback() {
    for close in [true, false] {
        for after_read in [false, true] {
            let fixture = Fixture::new();
            let (issued, correlation) = fixture.issue(fixture.version());
            let pending = fixture.consume(&issued).expect("consume");
            let stop = || {
                if close {
                    assert_eq!(
                        fixture
                            .host
                            .handoff()
                            .close(fixture.session, fixture.transport)
                            .expect("close"),
                        1
                    );
                } else {
                    fixture.elapsed.store(1_000, Ordering::SeqCst);
                }
            };
            let error = if after_read {
                let credentialed = pending.read_credential().expect("read");
                stop();
                credentialed.execute(fixture.adapter(ORIGINAL)).err()
            } else {
                stop();
                pending.execute(fixture.adapter(ORIGINAL)).err()
            };
            let expected = if close {
                ExecutionError::Revoked
            } else {
                ExecutionError::DeadlineExpired
            };
            assert_eq!(error, Some(expected));
            assert_eq!(fixture.counts(), (usize::from(after_read), 0));
            assert_eq!(fixture.weak_secret().strong_count(), 1);
            assert!(fixture
                .host
                .cancellation_handle(correlation)
                .expect("lookup")
                .is_none());
        }
    }
}

#[test]
fn projections_frames_errors_logs_and_host_e_results_exclude_material() {
    use std::{env, fs, process::Command};

    const CAPTURE_PROCESS: &str = "OPSPUB_HOST_C_CAPTURE_PROCESS";
    // log 的全局捕获器放在只执行本用例的进程内，避免占用其他测试的 logger。
    if env::var_os(CAPTURE_PROCESS).is_none() {
        let directory = tempfile::tempdir().expect("empty working directory");
        let (_, module) = module_path!().split_once("::").expect("test module");
        let test =
            format!("{module}::projections_frames_errors_logs_and_host_e_results_exclude_material");
        let output = Command::new(env::current_exe().expect("test binary"))
            .args(["--exact", &test, "--test-threads=1"])
            .env(CAPTURE_PROCESS, "1")
            .current_dir(directory.path())
            .output()
            .expect("isolated log capture");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_without_material(&stdout);
        assert_without_material(&String::from_utf8_lossy(&output.stderr));
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "投影测试子进程结果：{stdout}"
        );
        assert_eq!(
            fs::read_dir(directory.path())
                .expect("working directory")
                .count(),
            0
        );
        return;
    }

    struct Capture;
    static RECORDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }

        fn log(&self, record: &log::Record<'_>) {
            RECORDS
                .lock()
                .expect("log records")
                .push(record.args().to_string());
        }

        fn flush(&self) {}
    }
    log::set_logger(&Capture).expect("isolated logger");
    log::set_max_level(log::LevelFilter::Trace);
    log::trace!("合成日志捕获已启用");

    let fixture = Fixture::new();
    let old = fixture.version();
    let (issued, correlation) = fixture.issue(old);
    let frame = fixture
        .consume(&issued)
        .expect("consume")
        .execute(fixture.adapter(ORIGINAL))
        .expect("success");
    let wire = serde_json::to_string(&frame).expect("serialize actual v1 frame");
    assert_without_material(&wire);
    assert!(!wire.contains("credential_generation"));
    assert!(!wire.contains("config_generation"));
    assert!(!wire.contains("credentials_ref"));
    assert_eq!(
        Request::decode(&wire).ok().expect("decode").id(),
        correlation.request_id
    );

    let (stale, _) = fixture.issue(old);
    let read = fixture
        .consume(&stale)
        .expect("consume")
        .read_credential()
        .expect("old secret");
    fixture.rotate();
    let invalidated = read
        .execute(fixture.adapter(ORIGINAL))
        .err()
        .expect("stale authorization");
    let (fresh, _) = fixture.issue(fixture.version());
    let driver = fixture
        .consume(&fresh)
        .expect("consume")
        .execute(fixture.adapter_with(ROTATED, |_, _, _| Err(())))
        .err()
        .expect("adapter failure");
    fixture
        .host
        .replace_credential(REFERENCE, Err(SyntheticCredentialFault::Locked))
        .expect("lock credential");
    let (locked, _) = fixture.issue(fixture.version());
    let authentication = fixture
        .consume(&locked)
        .expect("consume")
        .execute(fixture.adapter(ROTATED))
        .err()
        .expect("authentication failure");

    for (error, category) in [
        (invalidated, FailureCategory::ConfigurationInvalidated),
        (driver, FailureCategory::DriverFailure),
        (authentication, FailureCategory::AuthenticationFailed),
    ] {
        assert_without_material(&format!("{error:?} {error}"));
        // 调用真实 Host-E 的固定类型投影。首写和终态持久化属于后续组合。
        let completion = Completion::<()> {
            result: Err(error.audit_category()),
            cleanup: CleanupStatus::NotRequired,
        };
        assert_eq!(completion.result, Err(category));
        let rendered =
            AuditError::Operation(completion.result.expect_err("fixed failure category"));
        assert_without_material(&format!("{rendered:?} {rendered} {:?}", completion.cleanup));
    }
    assert_eq!(fixture.counts(), (4, 2));
    let records = RECORDS.lock().expect("log records");
    assert!(records.iter().any(|line| line == "合成日志捕获已启用"));
    assert_without_material(&records.join("\n"));
}

fn assert_without_material(text: &str) {
    for marker in [ORIGINAL, ROTATED] {
        assert!(
            !text.contains(std::str::from_utf8(marker).expect("test marker")),
            "合成秘密进入了对外投影"
        );
    }
}
