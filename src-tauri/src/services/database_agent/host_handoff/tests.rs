use std::{
    num::NonZeroU64,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Barrier,
    },
    thread,
    time::Duration,
};

use serde_json::{json, Value};

use crate::{
    database_agent_protocol::{PageLimit, PageParams},
    services::database_agent::host_policy::{
        evaluate, AdapterReadCapabilities, AuthenticatedSubject, ConnectionSnapshot,
        ConnectionVersion, ReadRequest, ResourcePolicy,
    },
    services::database_connection_ref::AuthorizationScope,
};

use super::*;

const OPERATIONS: [ReadOperation; 5] = [
    ReadOperation::TestConnection,
    ReadOperation::ListNamespaces,
    ReadOperation::ListObjects,
    ReadOperation::InspectObject,
    ReadOperation::ReadRows,
];
const CAPABILITIES: [Capability; 5] = [
    Capability::TestConnection,
    Capability::ListNamespaces,
    Capability::ListObjects,
    Capability::InspectObject,
    Capability::ReadRows,
];

struct FakeSupervisor {
    host: HostHandoff,
    origin: Instant,
    elapsed_ms: Arc<AtomicU64>,
}

impl FakeSupervisor {
    fn new() -> Self {
        let origin = Instant::now();
        let elapsed_ms = Arc::new(AtomicU64::new(0));
        let clock = elapsed_ms.clone();
        let host =
            HostHandoff::new(move || origin + Duration::from_millis(clock.load(Ordering::SeqCst)));
        Self {
            host,
            origin,
            elapsed_ms,
        }
    }

    fn advance(&self, millis: u64) {
        self.elapsed_ms.fetch_add(millis, Ordering::SeqCst);
    }

    fn ready(&self) -> (SessionIdentity, FakeTransport) {
        let (session, transport) = self.host.begin().expect("begin");
        self.host
            .ready(session, transport, &CAPABILITIES)
            .expect("ready");
        (
            session,
            FakeTransport {
                identity: transport,
                calls: AtomicUsize::new(0),
            },
        )
    }

    fn frozen(&self, operation: ReadOperation, budget: u32, valid_for_ms: u64) -> FrozenReadScope {
        let now = self.origin + Duration::from_millis(self.elapsed_ms.load(Ordering::SeqCst));
        let valid_until = now + Duration::from_millis(valid_for_ms);
        let subject = AuthenticatedSubject {
            id: "synthetic-subject",
            permissions: &OPERATIONS,
            valid_until,
        };
        let version = ConnectionVersion {
            id: 42,
            config_generation: NonZeroU64::new(12).expect("configuration generation"),
            credential_generation: NonZeroU64::new(19).expect("credential generation"),
        };
        let scope = AuthorizationScope::new(
            OPERATIONS,
            [String::from("north.zone")],
            [(String::from("north.zone"), String::from("inventory.items"))],
        )
        .expect("scope");
        let policy = ResourcePolicy {
            subject_id: subject.id,
            connection: version,
            scope: &scope,
            valid_until,
        };
        let snapshot = ConnectionSnapshot {
            version,
            saved_capabilities: &CAPABILITIES,
            max_page_size: 10,
        };
        let adapter = AdapterReadCapabilities {
            connection: version,
            verified: &CAPABILITIES,
        };
        let target = match operation {
            ReadOperation::TestConnection | ReadOperation::ListNamespaces => ReadTarget::Connection,
            ReadOperation::ListObjects => ReadTarget::namespace("north.zone").expect("namespace"),
            ReadOperation::InspectObject | ReadOperation::ReadRows => {
                ReadTarget::object("north.zone", "inventory.items").expect("object")
            }
        };
        let request = ReadRequest {
            connection_id: version.id,
            operation,
            target,
            page: (operation != ReadOperation::TestConnection).then(|| PageParams {
                limit: PageLimit::try_from(7).expect("page limit"),
                cursor: None,
            }),
            budget: TimeoutMs::try_from(budget).expect("budget"),
            started_at: now,
        };
        evaluate(&subject, &policy, &snapshot, &adapter, request, None, now).expect("frozen scope")
    }

    fn reserve(&self, session: SessionIdentity, transport: &FakeTransport) -> ReservedRead {
        self.host
            .reserve(
                session,
                transport.identity,
                self.frozen(ReadOperation::ReadRows, 60_000, 90_000),
            )
            .expect("reserve")
    }
}

struct FakeTransport {
    identity: TransportIdentity,
    calls: AtomicUsize,
}

impl FakeTransport {
    fn execute(&self, admitted: &mut AdmittedRead<'_>) -> Value {
        let request = admitted
            .take_request(self.identity)
            .expect("bound transport");
        self.calls.fetch_add(1, Ordering::SeqCst);
        let frame = serde_json::to_string(&request).expect("serialize request");
        let request = Request::decode(&frame).unwrap_or_else(|_| panic!("decode request"));
        assert_eq!(request.id(), admitted.correlation().request_id);
        serde_json::from_str(&frame).expect("JSON")
    }
}

#[test]
fn binding_uses_one_id_and_preserves_all_five_wire_shapes() {
    let fixture = FakeSupervisor::new();
    let (session, transport) = fixture.ready();
    let host = &fixture.host;
    let methods = [
        "db.testConnection",
        "db.listNamespaces",
        "db.listObjects",
        "db.inspectObject",
        "db.readRows",
    ];
    for (index, (operation, method)) in OPERATIONS.into_iter().zip(methods).enumerate() {
        let frozen = fixture.frozen(operation, 1_200, 1_000);
        let reserved = host
            .reserve(session, transport.identity, frozen)
            .expect("reserve");
        let correlation = reserved.correlation();
        let issued = host.issue(&reserved).expect("issue");
        assert_eq!(
            host.issue(&reserved).err(),
            Some(ConnectionRefError::DuplicateRequestId.into())
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), index);

        // 用另一条规范请求 ID 向 36A 核对绑定，失败后仍可交接原请求。
        let different = allocate_request_id().expect("alternate ID");
        let binding = issued.frozen.binding();
        {
            let mut state = host.lock().expect("state");
            let current = state.session(session, transport.identity).expect("session");
            assert_eq!(
                current.refs.consume(
                    issued.reference,
                    &session.id.to_string(),
                    &String::from(different),
                    binding.connection.id,
                    operation,
                    &binding.target,
                ),
                Err(ConnectionRefError::RequestMismatch),
            );
        }

        fixture.advance(100);
        let mut admitted = host
            .handoff(session, transport.identity, &issued)
            .expect("handoff");
        assert_eq!(admitted.correlation(), correlation);
        assert!(admitted.frozen().binding() == binding);
        assert_eq!(admitted.frozen().binding().subject_id, "synthetic-subject");
        fixture.advance(150);
        let connection =
            json!({"connection_ref": String::from(issued.reference), "timeoutMs": 750});
        let params = match operation {
            ReadOperation::TestConnection => connection,
            ReadOperation::ListNamespaces => {
                json!({"connection": connection, "page": {"limit": 7}})
            }
            ReadOperation::ListObjects => {
                json!({"connection": connection, "namespace": "north.zone", "page": {"limit": 7}})
            }
            ReadOperation::InspectObject | ReadOperation::ReadRows => json!({
                "connection": connection, "object": {"namespace": "north.zone", "name": "inventory.items"}, "page": {"limit": 7}
            }),
        };
        assert_eq!(
            transport.execute(&mut admitted),
            json!({
                "jsonrpc": "2.0", "id": String::from(correlation.request_id), "method": method, "params": params
            })
        );
        assert_eq!(
            admitted.take_request(transport.identity).err(),
            Some(HandoffError::RequestTaken),
        );
        drop(admitted);
        assert_eq!(
            host.handoff(session, transport.identity, &issued).err(),
            Some(ConnectionRefError::Replay.into())
        );
        assert_eq!(
            host.issue(&reserved).err(),
            Some(ConnectionRefError::DuplicateRequestId.into())
        );
    }
    assert_eq!(transport.calls.load(Ordering::SeqCst), 5);
}

#[test]
fn binding_checks_ready_capability_and_both_identities() {
    let fixture = FakeSupervisor::new();
    let host = &fixture.host;
    let other = FakeSupervisor::new();
    let (wrong_session, wrong_transport) = other.ready();
    let (session, transport) = host.begin().expect("begin");
    let reserve = |identity, transport| {
        host.reserve(
            identity,
            transport,
            fixture.frozen(ReadOperation::ReadRows, 900, 900),
        )
        .err()
    };

    assert_eq!(reserve(session, transport), Some(HandoffError::NotReady));
    assert_eq!(
        host.ready(session, wrong_transport.identity, &CAPABILITIES),
        Err(HandoffError::TransportMismatch)
    );
    assert_eq!(
        host.ready(wrong_session, transport, &CAPABILITIES),
        Err(HandoffError::SessionMismatch)
    );
    host.ready(session, transport, &[Capability::TestConnection])
        .expect("ready");
    assert_eq!(
        reserve(session, transport),
        Some(HandoffError::CapabilityUnavailable)
    );
    assert_eq!(
        host.ready(session, transport, &CAPABILITIES),
        Err(HandoffError::AlreadyReady)
    );
    let reserved = host
        .reserve(
            session,
            transport,
            fixture.frozen(ReadOperation::TestConnection, 900, 900),
        )
        .expect("reserve");
    assert_eq!(
        other.host.issue(&reserved).err(),
        Some(HandoffError::SessionMismatch)
    );
    let issued = host.issue(&reserved).expect("issue");
    assert_eq!(
        host.handoff(wrong_session, transport, &issued).err(),
        Some(HandoffError::SessionMismatch)
    );
    assert_eq!(
        host.handoff(session, wrong_transport.identity, &issued)
            .err(),
        Some(HandoffError::TransportMismatch)
    );
    let mut admitted = host.handoff(session, transport, &issued).expect("handoff");
    assert_eq!(
        admitted.take_request(wrong_transport.identity).err(),
        Some(HandoffError::TransportMismatch)
    );
    assert!(admitted.take_request(transport).is_ok());
}

#[test]
fn timeout_rejects_late_issue_and_handoff_and_caps_reference_at_30_seconds() {
    let fixture = FakeSupervisor::new();
    let host = &fixture.host;
    let (session, transport) = fixture.ready();
    let prepare = |budget, valid_for_ms| {
        host.reserve(
            session,
            transport.identity,
            fixture.frozen(ReadOperation::ReadRows, budget, valid_for_ms),
        )
        .expect("reserve")
    };
    let delayed = prepare(500, 1_000);
    let expired_budget = host
        .issue(&prepare(500, 1_000))
        .expect("issue short budget");
    let expired_authorization = host
        .issue(&prepare(1_000, 500))
        .expect("issue short authorization");
    let queued = host
        .issue(&prepare(500, 1_000))
        .expect("issue before queue");
    let mut queued = host
        .handoff(session, transport.identity, &queued)
        .expect("handoff before queue");
    let long = host
        .issue(&prepare(60_000, 90_000))
        .expect("issue long budget");
    fixture.advance(500);
    assert_eq!(
        host.issue(&delayed).err(),
        Some(HandoffError::DeadlineExpired)
    );
    for issued in [&expired_budget, &expired_authorization] {
        assert_eq!(
            host.handoff(session, transport.identity, issued).err(),
            Some(HandoffError::DeadlineExpired)
        );
    }
    assert_eq!(
        queued.take_request(transport.identity).err(),
        Some(HandoffError::DeadlineExpired),
    );
    assert_eq!(host.reap_expired().expect("reap"), 2);
    fixture.advance(29_500);
    assert_eq!(
        host.handoff(session, transport.identity, &long).err(),
        Some(ConnectionRefError::Expired.into()),
    );
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn race_two_handoffs_admit_one_callback() {
    let fixture = FakeSupervisor::new();
    let host = &fixture.host;
    let (session, transport) = fixture.ready();
    let issued = host
        .issue(&fixture.reserve(session, &transport))
        .expect("issue");
    let start = Barrier::new(2);
    let admit = || {
        start.wait();
        host.handoff(session, transport.identity, &issued)
            .map(|mut admitted| {
                transport.execute(&mut admitted);
            })
    };
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(admit);
        let second = admit();
        (first.join().expect("handoff thread"), second)
    });
    let results = [first, second];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results.into_iter().find_map(Result::err),
        Some(ConnectionRefError::Replay.into()),
    );
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn race_close_and_handoff_agree_on_admission_and_in_flight_registration() {
    let fixture = FakeSupervisor::new();
    let host = &fixture.host;
    let (session, transport) = fixture.ready();
    let reserved = fixture.reserve(session, &transport);
    let waiting = fixture.reserve(session, &transport);
    let issued = host.issue(&reserved).expect("issue");
    let second = host
        .issue(&fixture.reserve(session, &transport))
        .expect("second issue");
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let attempt = scope.spawn(|| {
            start.wait();
            host.handoff(session, transport.identity, &issued)
        });
        start.wait();
        let registered = host.close(session, transport.identity).expect("close");
        match attempt.join().expect("handoff thread") {
            Ok(mut admitted) => {
                assert_eq!(registered, 1);
                assert_eq!(
                    host.retire(session, transport.identity),
                    Err(HandoffError::NotDrained)
                );
                assert_eq!(
                    admitted.take_request(transport.identity).err(),
                    Some(HandoffError::Closed),
                );
                drop(admitted);
            }
            Err(error) => {
                assert_eq!(error, HandoffError::Closed);
                assert_eq!(registered, 0);
            }
        }
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
    });
    assert_eq!(host.issue(&waiting).err(), Some(HandoffError::Closed));
    assert_eq!(
        host.handoff(session, transport.identity, &second).err(),
        Some(HandoffError::Closed)
    );
    let denied = host.reserve(
        session,
        transport.identity,
        fixture.frozen(ReadOperation::ReadRows, 900, 900),
    );
    assert_eq!(denied.err(), Some(HandoffError::Closed));
    assert_eq!(host.close(session, transport.identity).expect("drained"), 0);
    assert_eq!(
        host.lock()
            .expect("state")
            .session(session, transport.identity)
            .expect("session")
            .refs
            .pending_count(),
        Ok(0),
    );
    assert_eq!(host.reap_expired().expect("reap"), 0);
    host.retire(session, transport.identity).expect("retire");
}

#[test]
fn race_handoff_first_keeps_session_registered_until_completion() {
    let fixture = FakeSupervisor::new();
    let host = &fixture.host;
    let (session, transport) = fixture.ready();
    let issued = host
        .issue(&fixture.reserve(session, &transport))
        .expect("issue");
    let mut admitted = host
        .handoff(session, transport.identity, &issued)
        .expect("handoff");
    transport.execute(&mut admitted);
    assert_eq!(host.close(session, transport.identity), Ok(1));
    assert_eq!(host.begin().err(), Some(HandoffError::SessionActive));
    assert_eq!(
        host.retire(session, transport.identity),
        Err(HandoffError::NotDrained)
    );
    drop(admitted);
    host.retire(session, transport.identity).expect("retire");
}

#[test]
fn reclaim_bounds_pending_and_duplicate_ids_and_retires_old_generations() {
    let fixture = FakeSupervisor::new();
    let host = &fixture.host;
    let (old, transport) = fixture.ready();
    let reserved = fixture.reserve(old, &transport);
    let abandoned = host.issue(&reserved).expect("issue");
    let delayed = fixture.reserve(old, &transport);
    fixture.advance(30_000);
    assert_eq!(host.reap_expired(), Ok(1));
    assert_eq!(host.reap_expired(), Ok(0));
    assert_eq!(
        host.issue(&reserved).err(),
        Some(ConnectionRefError::DuplicateRequestId.into())
    );
    assert_eq!(
        host.handoff(old, transport.identity, &abandoned).err(),
        Some(ConnectionRefError::Replay.into())
    );
    for _ in 1..MAX_REQUESTS_PER_SESSION {
        host.issue(&fixture.reserve(old, &transport))
            .expect("fill request ledger");
    }
    assert_eq!(
        host.issue(&fixture.reserve(old, &transport)).err(),
        Some(HandoffError::RequestLimit)
    );
    fixture.advance(30_000);
    assert_eq!(host.reap_expired(), Ok(MAX_REQUESTS_PER_SESSION - 1));
    assert_eq!(
        host.issue(&fixture.reserve(old, &transport)).err(),
        Some(HandoffError::RequestLimit)
    );
    assert_eq!(host.close(old, transport.identity), Ok(0));
    host.retire(old, transport.identity).expect("retire");
    assert!(host.lock().expect("state").session.is_none());

    for generation in (old.generation + 1)..=(old.generation + 16) {
        let (new, new_transport) = fixture.ready();
        assert_eq!(new.generation, generation);
        assert_ne!(new.id, old.id);
        assert_ne!(new_transport.identity, transport.identity);
        assert_eq!(
            host.issue(&delayed).err(),
            Some(HandoffError::SessionMismatch)
        );
        assert_eq!(
            host.handoff(old, transport.identity, &abandoned).err(),
            Some(HandoffError::SessionMismatch)
        );
        assert_eq!(
            host.handoff(new, new_transport.identity, &abandoned).err(),
            Some(HandoffError::SessionMismatch)
        );
        let next = fixture.reserve(new, &new_transport);
        assert_ne!(
            next.correlation().request_id,
            reserved.correlation().request_id
        );
        let issued = host.issue(&next).expect("new session issue");
        {
            let mut admitted = host
                .handoff(new, new_transport.identity, &issued)
                .expect("new session handoff");
            new_transport.execute(&mut admitted);
        }
        assert_eq!(host.close(new, new_transport.identity), Ok(0));
        host.retire(new, new_transport.identity)
            .expect("retire new");
        assert!(host.lock().expect("state").session.is_none());
    }
}
