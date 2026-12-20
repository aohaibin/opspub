use std::{
    num::NonZeroU64,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Barrier,
    },
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use super::super::{
    host_execution::{CredentialUnavailable, Secret, SyntheticCredentials},
    host_policy::{
        evaluate, AdapterReadCapabilities, AuthenticatedSubject, ConnectionSnapshot, ReadRequest,
        ResourcePolicy,
    },
};
use super::*;
use crate::{
    database_agent_protocol::{PageParams, TimeoutMs, MAX_CONNECTION_REF_TTL_MS, MAX_PAGE_SIZE},
    services::database_connection_ref::AuthorizationScope,
};

const ID: i64 = 71;
const OTHER_ID: i64 = 72;
const CREDENTIAL_REF: u64 = 99;
const SECRET: &str = "synthetic-password-marker";
const HOST: &str = "synthetic-host-marker";
const ACCOUNT: &str = "synthetic-account-marker";
const DSN: &str = "postgres://test:synthetic-dsn-marker@localhost/example";
const KEYRING_PATH: &str = "synthetic-keyring-marker";
const SQLITE_PATH: &str = "C:/synthetic-private/sqlite-marker.db";
const AUTH_HANDLE: &str = "synthetic-authenticated-handle";
const CAPABILITIES: &[Capability] = &[
    Capability::TestConnection,
    Capability::ListNamespaces,
    Capability::ListObjects,
    Capability::InspectObject,
    Capability::ReadRows,
];
const OPERATIONS: &[ReadOperation] = &[
    ReadOperation::TestConnection,
    ReadOperation::ListNamespaces,
    ReadOperation::ListObjects,
    ReadOperation::InspectObject,
    ReadOperation::ReadRows,
];

#[derive(Clone)]
struct TestClock {
    start: Instant,
    ms: Arc<AtomicU64>,
}

impl TestClock {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            ms: Arc::default(),
        }
    }

    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.ms.load(Ordering::SeqCst))
    }

    fn advance(&self, ms: u64) {
        self.ms.fetch_add(ms, Ordering::SeqCst);
    }
}

struct InjectedProvider {
    reads: Arc<AtomicUsize>,
    available: bool,
}

impl CredentialProvider for InjectedProvider {
    fn generation(&self, credentials_ref: u64) -> Option<NonZeroU64> {
        (credentials_ref == CREDENTIAL_REF).then_some(NonZeroU64::MIN)
    }

    fn read_expected(
        &mut self,
        credentials_ref: u64,
        expected: NonZeroU64,
    ) -> Result<Arc<Secret>, CredentialUnavailable> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        assert_eq!(self.generation(credentials_ref), Some(expected));
        if self.available {
            Secret::new(SECRET.as_bytes().to_vec()).map(Arc::new)
        } else {
            Err(CredentialUnavailable)
        }
    }
}

struct SyntheticReadAdapter<F> {
    calls: AtomicUsize,
    run: F,
}

impl<F> ConnectionAdapter for SyntheticReadAdapter<F>
where
    F: Fn(&FrozenReadScope) -> Result<AdapterOutput, AdapterFailure>,
{
    fn read(
        &self,
        scope: &FrozenReadScope,
        config: &SyntheticConfig,
        secret: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<AdapterOutput, AdapterFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(secret == SECRET.as_bytes());
        assert_eq!(config.host, HOST);
        assert_eq!(config.account, ACCOUNT);
        assert!(!cancellation.is_cancelled());
        (self.run)(scope)
    }
}

struct Fixture<P> {
    clock: TestClock,
    execution: HostExecution<P>,
    session: SessionIdentity,
    transport: TransportIdentity,
}

impl<P: CredentialProvider> Fixture<P> {
    fn new(clock: TestClock, execution: HostExecution<P>) -> Self {
        for id in [ID, OTHER_ID] {
            execution
                .replace_config(
                    id,
                    SyntheticConfig {
                        host: HOST,
                        port: 5432,
                        account: ACCOUNT,
                        namespace: "reporting",
                        tls_required: true,
                        credentials_ref: CREDENTIAL_REF,
                    },
                )
                .expect("合成配置");
        }
        let (session, transport) = execution.handoff().begin().expect("合成会话");
        execution
            .handoff()
            .ready(session, transport, CAPABILITIES)
            .expect("会话就绪");
        Self {
            clock,
            execution,
            session,
            transport,
        }
    }

    fn broker<F>(&self, run: F) -> HostBroker<'_, P, SyntheticReadAdapter<F>>
    where
        F: Fn(&FrozenReadScope) -> Result<AdapterOutput, AdapterFailure>,
    {
        HostBroker::new(
            &self.execution,
            SyntheticReadAdapter {
                calls: AtomicUsize::new(0),
                run,
            },
            self.session,
            self.transport,
        )
    }

    fn freeze(&self, operation: ReadOperation, limit: u16, timeout: u32) -> FrozenReadScope {
        let version = self.execution.version(ID).expect("冻结代次");
        let now = self.clock.now();
        let valid_until = now + Duration::from_secs(90);
        let scope = AuthorizationScope::new(
            OPERATIONS.iter().copied(),
            ["reporting".to_owned()],
            [("reporting".to_owned(), "ledger".to_owned())],
        )
        .expect("合成策略");
        let target = match operation {
            ReadOperation::TestConnection | ReadOperation::ListNamespaces => ReadTarget::Connection,
            ReadOperation::ListObjects => ReadTarget::namespace("reporting").expect("命名空间"),
            ReadOperation::InspectObject | ReadOperation::ReadRows => {
                ReadTarget::object("reporting", "ledger").expect("对象")
            }
        };
        evaluate(
            &AuthenticatedSubject {
                id: "synthetic",
                permissions: OPERATIONS,
                valid_until,
            },
            &ResourcePolicy {
                subject_id: "synthetic",
                connection: version,
                scope: &scope,
                valid_until,
            },
            &ConnectionSnapshot {
                version,
                saved_capabilities: CAPABILITIES,
                max_page_size: MAX_PAGE_SIZE,
            },
            &AdapterReadCapabilities {
                connection: version,
                verified: CAPABILITIES,
            },
            ReadRequest {
                connection_id: ID,
                operation,
                target,
                page: (operation != ReadOperation::TestConnection).then(|| PageParams {
                    limit: PageLimit::try_from(limit).expect("有效页大小"),
                    cursor: None,
                }),
                budget: TimeoutMs::try_from(timeout).expect("有效预算"),
                started_at: now,
            },
            None,
            now,
        )
        .expect("批准合成请求")
    }
}

fn injected(available: bool) -> (Fixture<InjectedProvider>, Arc<AtomicUsize>) {
    let clock = TestClock::new();
    let reads = Arc::new(AtomicUsize::new(0));
    let execution = HostExecution::with_provider(
        {
            let clock = clock.clone();
            move || clock.now()
        },
        InjectedProvider {
            reads: Arc::clone(&reads),
            available,
        },
    );
    (Fixture::new(clock, execution), reads)
}

fn synthetic() -> Fixture<SyntheticCredentials> {
    let clock = TestClock::new();
    let execution = HostExecution::new({
        let clock = clock.clone();
        move || clock.now()
    });
    execution
        .replace_credential(CREDENTIAL_REF, Ok(SECRET.as_bytes().to_vec()))
        .expect("初始合成凭据");
    Fixture::new(clock, execution)
}

fn connect(scope: &FrozenReadScope) -> Result<AdapterOutput, AdapterFailure> {
    Ok(output(scope, AdapterData::Connected))
}

fn output(scope: &FrozenReadScope, data: AdapterData) -> AdapterOutput {
    AdapterOutput {
        target: scope.binding().target.clone(),
        data,
    }
}

fn identifier(value: &str) -> Identifier {
    Identifier::try_from(value.to_owned()).expect("合成标识符")
}

fn encode(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("合成 JSON")
}

#[test]
fn injects_provider_and_projects_all_five_read_actions() {
    let (fixture, reads) = injected(true);
    let broker = fixture.broker(|scope| {
        let data = match scope.binding().operation {
            ReadOperation::TestConnection => AdapterData::Connected,
            ReadOperation::ListNamespaces => {
                AdapterData::Namespaces(vec![identifier("reporting"), identifier(KEYRING_PATH)])
            }
            ReadOperation::ListObjects => {
                AdapterData::Objects(vec![identifier("ledger"), identifier(SQLITE_PATH)])
            }
            ReadOperation::InspectObject => AdapterData::Columns(vec![AdapterColumn::Ordinary]),
            ReadOperation::ReadRows => AdapterData::Rows {
                columns: vec![AdapterColumn::Ordinary, AdapterColumn::Ordinary],
                rows: vec![vec![
                    AdapterCell::Text(
                        [SECRET, DSN, KEYRING_PATH, SQLITE_PATH, AUTH_HANDLE].join(" "),
                    ),
                    AdapterCell::Null,
                ]],
            },
        };
        Ok(output(scope, data))
    });
    let grants: Vec<_> = OPERATIONS
        .iter()
        .map(|operation| {
            broker
                .issue(fixture.freeze(*operation, 2, 1000))
                .expect("签发引用")
        })
        .collect();
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    let expected = [
        json!({"kind":"connected"}),
        json!({"kind":"namespaces","count":1}),
        json!({"kind":"objects","count":1}),
        json!({"kind":"columns","count":1}),
        json!({"kind":"rows","columns":2,"rows":[["redacted",null]]}),
    ];
    for (request, expected) in grants.iter().zip(expected) {
        let reply = broker.execute(&encode(request)).expect("合成执行");
        let grant_key = String::from(request.connection_ref);
        assert!(!broker
            .grants
            .lock()
            .expect("grants")
            .contains_key(&grant_key));
        for payload in [encode(request), encode(&reply)] {
            let text = String::from_utf8(payload).expect("JSON UTF-8");
            for marker in [
                SECRET,
                HOST,
                ACCOUNT,
                DSN,
                KEYRING_PATH,
                SQLITE_PATH,
                AUTH_HANDLE,
            ] {
                assert!(!text.contains(marker));
            }
        }
        let projected = serde_json::to_value(&reply).expect("安全投影");
        assert_eq!(projected["result"], expected);
        assert_eq!(projected["request_id"], String::from(reply.request_id));
        assert!(!String::from_utf8(encode(&reply))
            .expect("响应")
            .contains(&grant_key));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 5);
    assert_eq!(broker.adapter.calls.load(Ordering::SeqCst), 5);
}

#[test]
fn rejects_cross_resource_target_operation_and_page_without_reading_credentials() {
    let (fixture, reads) = injected(true);
    let broker = fixture.broker(|scope| {
        Ok(output(
            scope,
            AdapterData::Rows {
                columns: vec![],
                rows: vec![],
            },
        ))
    });
    let request = broker
        .issue(fixture.freeze(ReadOperation::ReadRows, 2, 1000))
        .expect("签发");
    let original = serde_json::to_value(&request).expect("请求值");
    let mut request_id = None;
    for (field, value) in [
        ("/target/connection_id", json!(OTHER_ID)),
        ("/target/object", json!("other_object")),
        ("/operation", json!("inspectObject")),
        ("/page_limit", json!(1)),
    ] {
        let mut tampered = original.clone();
        *tampered.pointer_mut(field).expect("请求字段") = value;
        let error = broker.execute(&encode(&tampered)).expect_err("拒绝错配");
        assert_eq!(error.code, BrokerCode::ScopeDenied);
        assert!(error.request_id.is_some());
        request_id = error.request_id;
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(broker.adapter.calls.load(Ordering::SeqCst), 0);
    let reply = broker.execute(&encode(&request)).expect("保留正确请求");
    assert_eq!(Some(reply.request_id), request_id);
}

#[test]
fn rejects_unclassified_writes_ddl_raw_fields_and_unbounded_input() {
    let (fixture, reads) = injected(true);
    let broker = fixture.broker(connect);
    let request = broker
        .issue(fixture.freeze(ReadOperation::TestConnection, 1, 1000))
        .expect("签发");
    let original = serde_json::to_value(&request).expect("请求值");
    let mut bad = Vec::<Value>::new();
    for operation in ["writeRows", "dropTable", "unknown"] {
        let mut payload = original.clone();
        payload["operation"] = json!(operation);
        bad.push(payload);
    }
    for field in [
        "sql",
        "dsn",
        "password",
        "credentials_ref",
        "keyring_path",
        "sqlite_path",
        "auth_handle",
    ] {
        let mut payload = original.clone();
        payload[field] = json!(SECRET);
        bad.push(payload);
    }
    let mut bad_limit = original.clone();
    bad_limit["page_limit"] = json!(MAX_PAGE_SIZE + 1);
    bad.push(bad_limit);
    let mut bad_target = original;
    bad_target["target"]["namespace"] = json!("字".repeat(86));
    bad.push(bad_target);
    let mut inputs: Vec<_> = bad.iter().map(encode).collect();
    inputs.push(vec![b' '; MAX_REQUEST_BYTES + 1]);
    for bytes in inputs {
        let failure = broker.execute(&bytes).expect_err("拒绝无效输入");
        assert_eq!(
            serde_json::to_value(failure).expect("安全错误"),
            json!({"code":"invalid_parameters"})
        );
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(broker.adapter.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn desktop_reference_cannot_move_between_hosts_or_be_replayed_after_close() {
    let (first, reads) = injected(true);
    let (second, other_reads) = injected(true);
    let owner = first.broker(connect);
    let other = second.broker(connect);
    let request = owner
        .issue(first.freeze(ReadOperation::TestConnection, 1, 1000))
        .expect("签发");
    let frame = encode(&request);
    assert_eq!(
        other.execute(&frame).expect_err("跨宿主").code,
        BrokerCode::ReferenceUnavailable
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    owner.execute(&frame).expect("原会话仅可消费一次");
    assert_eq!(
        owner.execute(&frame).expect_err("重放").code,
        BrokerCode::ReferenceUnavailable
    );
    let handoff = first.execution.handoff();
    assert_eq!(
        handoff.close(first.session, first.transport).expect("关闭"),
        0
    );
    handoff
        .retire(first.session, first.transport)
        .expect("释放会话账本");
    assert_eq!(
        other.execute(&frame).expect_err("退役后重放").code,
        BrokerCode::ReferenceUnavailable
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(other_reads.load(Ordering::SeqCst), 0);
}

#[test]
fn concurrent_claim_executes_once_and_replay_fails() {
    let (fixture, reads) = injected(true);
    let broker = fixture.broker(connect);
    let request = broker
        .issue(fixture.freeze(ReadOperation::TestConnection, 1, 1000))
        .expect("签发");
    let input = encode(&request);
    let gate = Barrier::new(2);
    std::thread::scope(|threads| {
        let run = || {
            gate.wait();
            broker.execute(&input)
        };
        let first = threads.spawn(run);
        let second = threads.spawn(run);
        let outcomes = [
            first.join().expect("线程结束"),
            second.join().expect("线程结束"),
        ];
        assert_eq!(outcomes.iter().filter(|value| value.is_ok()).count(), 1);
        let failure = outcomes
            .into_iter()
            .find_map(Result::err)
            .expect("重放失败");
        assert_eq!(failure.code, BrokerCode::ReferenceUnavailable);
    });
    assert_eq!(
        broker.execute(&input).expect_err("再次重放").code,
        BrokerCode::ReferenceUnavailable
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(broker.adapter.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn rejects_budget_and_reference_ttl_expiry_before_provider_call() {
    for (budget, elapsed) in [(1000, 1000), (60_000, u64::from(MAX_CONNECTION_REF_TTL_MS))] {
        let (fixture, reads) = injected(true);
        let broker = fixture.broker(connect);
        let request = broker
            .issue(fixture.freeze(ReadOperation::TestConnection, 1, budget))
            .expect("签发");
        fixture.clock.advance(elapsed);
        let failure = broker.execute(&encode(&request)).expect_err("拒绝过期引用");
        assert_eq!(failure.code, BrokerCode::ReferenceExpired);
        assert!(failure.request_id.is_some());
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(broker.adapter.calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn rejects_same_reference_credential_rotation_before_read() {
    let fixture = synthetic();
    let broker = fixture.broker(connect);
    let request = broker
        .issue(fixture.freeze(ReadOperation::TestConnection, 1, 1000))
        .expect("签发");
    fixture
        .execution
        .replace_credential(CREDENTIAL_REF, Ok(b"rotated-synthetic".to_vec()))
        .expect("轮换");
    let failure = broker.execute(&encode(&request)).expect_err("旧代次失效");
    assert_eq!(failure.code, BrokerCode::CredentialInvalidated);
    assert_eq!(fixture.execution.credential_reads(), 0);
    assert_eq!(broker.adapter.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        broker
            .execute(&encode(&request))
            .expect_err("重放失败")
            .code,
        BrokerCode::ReferenceUnavailable
    );
}

#[test]
fn rejects_reaped_references_and_closed_sessions_without_reading_credentials() {
    let (fixture, reads) = injected(true);
    let broker = fixture.broker(connect);
    let stale = broker
        .issue(fixture.freeze(ReadOperation::TestConnection, 1, 60_000))
        .expect("签发");
    fixture.clock.advance(u64::from(MAX_CONNECTION_REF_TTL_MS));
    let current = broker
        .issue(fixture.freeze(ReadOperation::TestConnection, 1, 1000))
        .expect("签发并回收过期引用");
    assert_eq!(
        broker.execute(&encode(&stale)).expect_err("已回收").code,
        BrokerCode::ReferenceUnavailable
    );
    fixture
        .execution
        .handoff()
        .close(fixture.session, fixture.transport)
        .expect("关闭会话");
    assert_eq!(
        broker.execute(&encode(&current)).expect_err("已撤销").code,
        BrokerCode::SessionRevoked
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(broker.adapter.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn discards_late_result_after_rotation_or_deadline() {
    for rotate in [false, true] {
        let fixture = synthetic();
        let broker = fixture.broker(|scope| {
            if rotate {
                fixture
                    .execution
                    .replace_credential(CREDENTIAL_REF, Ok(b"rotated-synthetic".to_vec()))
                    .expect("轮换");
            } else {
                fixture.clock.advance(1000);
            }
            connect(scope)
        });
        let request = broker
            .issue(fixture.freeze(ReadOperation::TestConnection, 1, 1000))
            .expect("签发");
        let failure = broker.execute(&encode(&request)).expect_err("拒绝迟到结果");
        assert_eq!(
            failure.code,
            if rotate {
                BrokerCode::CredentialInvalidated
            } else {
                BrokerCode::DeadlineExpired
            }
        );
        assert_eq!(broker.adapter.calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn provider_and_adapter_faults_use_fixed_codes_and_consume_references() {
    for (available, expected) in [(false, "authentication_failed"), (true, "adapter_failed")] {
        let (fixture, reads) = injected(available);
        let broker = fixture.broker(|_| Err(AdapterFailure));
        let request = broker
            .issue(fixture.freeze(ReadOperation::TestConnection, 1, 1000))
            .expect("签发");
        let input = encode(&request);
        let failure = broker.execute(&input).expect_err("固定故障");
        let request_id = failure.request_id.expect("关联标识");
        assert_eq!(
            serde_json::to_value(failure).expect("安全错误"),
            json!({"request_id": request_id, "code":expected})
        );
        assert_eq!(
            broker.execute(&input).expect_err("失败后不能重放").code,
            BrokerCode::ReferenceUnavailable
        );
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(
            broker.adapter.calls.load(Ordering::SeqCst),
            usize::from(available)
        );
    }
}

#[test]
fn rejects_sensitive_results_without_partial_output() {
    let (fixture, _) = injected(true);
    let outputs = [
        AdapterData::Sensitive,
        AdapterData::Rows {
            columns: vec![AdapterColumn::Sensitive],
            rows: vec![vec![AdapterCell::Text(AUTH_HANDLE.to_owned())]],
        },
        AdapterData::Rows {
            columns: vec![AdapterColumn::Ordinary],
            rows: vec![
                vec![AdapterCell::Text(SECRET.to_owned())],
                vec![AdapterCell::Sensitive],
            ],
        },
    ];
    for data in outputs {
        let data = Mutex::new(Some(data));
        let broker = fixture.broker(|scope| {
            Ok(output(
                scope,
                data.lock().expect("数据锁").take().expect("合成结果"),
            ))
        });
        let request = broker
            .issue(fixture.freeze(ReadOperation::ReadRows, 2, 1000))
            .expect("签发");
        let failure = broker.execute(&encode(&request)).expect_err("拒绝敏感结果");
        let request_id = failure.request_id.expect("关联标识");
        assert_eq!(
            serde_json::to_value(failure).expect("安全错误"),
            json!({"request_id":request_id,"code":"sensitive_result"})
        );
    }
}

#[test]
fn rejects_result_over_page_width_raw_and_wire_budgets() {
    let (fixture, _) = injected(true);
    for (rows, columns, cell_bytes, limit) in [
        (3, 1, 1, 2),
        (1, MAX_COLUMNS + 1, 1, 2),
        (1, 1, MAX_CELL_BYTES + 1, 2),
        (3, MAX_COLUMNS, MAX_CELL_BYTES, 3),
        (usize::from(MAX_PAGE_SIZE), MAX_COLUMNS, 1, MAX_PAGE_SIZE),
    ] {
        let broker = fixture.broker(|scope| {
            Ok(output(
                scope,
                AdapterData::Rows {
                    columns: (0..columns).map(|_| AdapterColumn::Ordinary).collect(),
                    rows: (0..rows)
                        .map(|_| {
                            (0..columns)
                                .map(|_| AdapterCell::Text("A".repeat(cell_bytes)))
                                .collect()
                        })
                        .collect(),
                },
            ))
        });
        let request = broker
            .issue(fixture.freeze(ReadOperation::ReadRows, limit, 1000))
            .expect("签发");
        let failure = broker.execute(&encode(&request)).expect_err("拒绝结果超限");
        assert_eq!(failure.code, BrokerCode::ResultLimitExceeded);
        assert!(failure.request_id.is_some());
    }
}

#[test]
fn rejects_wrong_adapter_target_and_invalid_result_shape() {
    let (fixture, _) = injected(true);
    for mode in 0..3 {
        let broker = fixture.broker(|scope| {
            Ok(match mode {
                0 => AdapterOutput {
                    target: ReadTarget::Connection,
                    data: AdapterData::Connected,
                },
                1 => output(scope, AdapterData::Connected),
                _ => output(
                    scope,
                    AdapterData::Rows {
                        columns: vec![],
                        rows: vec![vec![AdapterCell::Null]],
                    },
                ),
            })
        });
        let request = broker
            .issue(fixture.freeze(ReadOperation::ReadRows, 1, 1000))
            .expect("签发");
        assert_eq!(
            broker
                .execute(&encode(&request))
                .expect_err("拒绝结果错配")
                .code,
            BrokerCode::InvalidResult
        );
    }
}
