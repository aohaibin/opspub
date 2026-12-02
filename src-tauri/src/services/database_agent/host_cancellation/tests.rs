use std::{
    num::NonZeroU64,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use super::*;
use crate::services::database_agent::{
    host_handoff::{HostHandoff, RequestCorrelation},
    transport::allocate_request_id,
};

struct Fixture {
    clock: Arc<AtomicU64>,
    origin: Instant,
    session: SessionIdentity,
    coordinator: CancellationCoordinator,
    events: Arc<Mutex<Vec<AuditEvent>>>,
}

impl Fixture {
    fn new() -> Self {
        let origin = Instant::now();
        let clock = Arc::new(AtomicU64::new(0));
        let events = Arc::new(Mutex::new(Vec::new()));
        let now_clock = Arc::clone(&clock);
        let event_sink = Arc::clone(&events);
        let handoff = HostHandoff::new(Instant::now);
        let (session, _) = handoff.begin().expect("synthetic session");
        let coordinator = CancellationCoordinator::new(
            move || origin + Duration::from_millis(now_clock.load(Ordering::SeqCst)),
            move |event| event_sink.lock().expect("event sink").push(event),
        );
        coordinator
            .begin_session(session)
            .expect("begin coordinator session");
        Self {
            clock,
            origin,
            session,
            coordinator,
            events,
        }
    }

    fn correlation(&self) -> RequestCorrelation {
        RequestCorrelation {
            request_id: allocate_request_id().expect("request id"),
            session: self.session,
        }
    }

    fn version(&self, value: u64) -> ConnectionVersion {
        ConnectionVersion {
            id: 7,
            config_generation: NonZeroU64::new(value).expect("config generation"),
            credential_generation: NonZeroU64::new(value).expect("credential generation"),
        }
    }

    fn advance(&self, millis: u64) {
        self.clock.store(millis, Ordering::SeqCst);
    }

    fn deadline(&self, millis: u64) -> Instant {
        self.origin + Duration::from_millis(millis)
    }

    fn event_count(&self) -> usize {
        self.events.lock().expect("event sink").len()
    }
}

fn prepare_running(fixture: &Fixture) -> (RequestCorrelation, DriverHandle) {
    let correlation = fixture.correlation();
    fixture
        .coordinator
        .register(correlation, fixture.version(1), fixture.deadline(10_000))
        .expect("register");
    fixture.coordinator.admit(correlation).expect("admit");
    fixture
        .coordinator
        .register_in_flight(correlation)
        .expect("in-flight registration");
    let handle = fixture
        .coordinator
        .start_driver(correlation)
        .expect("driver");
    (correlation, handle)
}

fn prepare_admitted(fixture: &Fixture) -> RequestCorrelation {
    let correlation = fixture.correlation();
    fixture
        .coordinator
        .register(correlation, fixture.version(1), fixture.deadline(10_000))
        .expect("register");
    fixture.coordinator.admit(correlation).expect("admit");
    correlation
}

fn attempt_count(fixture: &Fixture) -> usize {
    fixture
        .events
        .lock()
        .expect("event sink")
        .iter()
        .filter(|event| matches!(event, AuditEvent::Attempt(_)))
        .count()
}

#[test]
fn queued_cancel_has_one_terminal_and_zero_driver_entry() {
    let fixture = Fixture::new();
    let correlation = fixture.correlation();
    fixture
        .coordinator
        .register(correlation, fixture.version(1), fixture.deadline(100))
        .expect("register");
    fixture
        .coordinator
        .cancel(correlation)
        .expect("cancel queued");
    assert_eq!(
        fixture.coordinator.terminal(correlation),
        Some((
            TerminalOutcome::Failure(FailureCategory::Cancelled),
            CleanupStatus::NotRequired
        ))
    );
    assert_eq!(
        fixture.coordinator.admit(correlation),
        Err(CancellationError::Terminal)
    );
    assert_eq!(fixture.event_count(), 1);
}

#[test]
fn completion_callbacks_reject_queued_requests_without_terminal_or_cleanup() {
    let fixture = Fixture::new();
    let correlation = fixture.correlation();
    fixture
        .coordinator
        .register(correlation, fixture.version(1), fixture.deadline(100))
        .expect("register");

    assert_eq!(
        fixture
            .coordinator
            .protocol_terminal(correlation, ProtocolTerminal::Success),
        Err(CancellationError::InvalidState)
    );
    assert_eq!(
        fixture
            .coordinator
            .driver_finished(correlation, DriverResult::Success),
        Err(CancellationError::InvalidState)
    );
    assert_eq!(fixture.coordinator.terminal(correlation), None);
    assert_eq!(attempt_count(&fixture), 0);
    assert_eq!(fixture.event_count(), 0);
    assert!(!fixture.coordinator.can_reuse_session(fixture.session));
}

#[test]
fn completion_callbacks_reject_admitted_request_without_handoff_registration() {
    let fixture = Fixture::new();
    let correlation = prepare_admitted(&fixture);

    assert_eq!(
        fixture
            .coordinator
            .protocol_terminal(correlation, ProtocolTerminal::Success),
        Err(CancellationError::InvalidState)
    );
    assert_eq!(
        fixture
            .coordinator
            .driver_finished(correlation, DriverResult::Success),
        Err(CancellationError::InvalidState)
    );
    assert_eq!(fixture.coordinator.terminal(correlation), None);
    assert_eq!(attempt_count(&fixture), 0);
    assert_eq!(fixture.event_count(), 0);
    assert!(!fixture.coordinator.can_reuse_session(fixture.session));
}

#[test]
fn running_completion_requires_registered_started_driver_and_keeps_one_terminal() {
    let fixture = Fixture::new();
    let (correlation, _) = prepare_running(&fixture);

    assert_eq!(
        fixture
            .coordinator
            .protocol_terminal(correlation, ProtocolTerminal::Success),
        Ok(Delivery::Delivered)
    );
    assert_eq!(
        fixture
            .coordinator
            .driver_finished(correlation, DriverResult::Success),
        Ok(Delivery::DroppedLate)
    );
    fixture
        .coordinator
        .clear_in_flight(correlation)
        .expect("clear Host-B in-flight registration");
    assert_eq!(
        fixture.coordinator.terminal(correlation),
        Some((TerminalOutcome::Success, CleanupStatus::Confirmed))
    );
    assert_eq!(attempt_count(&fixture), 1);
    assert_eq!(fixture.event_count(), 2);
}

#[test]
fn timeout_and_generation_change_revoke_before_admission() {
    let fixture = Fixture::new();
    let timeout = fixture.correlation();
    fixture
        .coordinator
        .register(timeout, fixture.version(1), fixture.deadline(5))
        .expect("register timeout");
    fixture.advance(5);
    assert_eq!(fixture.coordinator.timeout_now(), Ok(1));
    assert_eq!(
        fixture.coordinator.terminal(timeout),
        Some((
            TerminalOutcome::Failure(FailureCategory::OperationTimeout),
            CleanupStatus::NotRequired
        ))
    );

    let rotated = fixture.correlation();
    fixture
        .coordinator
        .register(rotated, fixture.version(1), fixture.deadline(100))
        .expect("register generation");
    let current = fixture.version(2);
    assert_eq!(fixture.coordinator.invalidate_generation(7, current), Ok(1));
    assert_eq!(
        fixture.coordinator.terminal(rotated),
        Some((
            TerminalOutcome::Failure(FailureCategory::ConfigurationInvalidated),
            CleanupStatus::NotRequired
        ))
    );
    assert_eq!(
        fixture.coordinator.admit(rotated),
        Err(CancellationError::Terminal)
    );
}

#[tokio::test]
async fn admitted_cancel_notifies_driver_and_blocks_until_cleanup() {
    let fixture = Fixture::new();
    let (correlation, handle) = prepare_running(&fixture);
    let wait = tokio::spawn(async move {
        handle.cancelled().await;
    });
    fixture
        .coordinator
        .cancel(correlation)
        .expect("cancel running");
    wait.await.expect("cancel future");
    assert_eq!(
        fixture.coordinator.session_state(),
        Some(SessionState::Draining)
    );
    assert!(fixture.coordinator.resume_session(fixture.session).is_err());
    assert_eq!(fixture.event_count(), 1);
    assert_eq!(
        fixture
            .coordinator
            .protocol_terminal(correlation, ProtocolTerminal::Success),
        Ok(Delivery::DroppedLate)
    );
    fixture
        .coordinator
        .protocol_ack(correlation, CancelAck::Requested)
        .expect("ack");
    fixture
        .coordinator
        .driver_stopped(correlation)
        .expect("driver stop");
    assert!(!fixture.coordinator.can_reuse_session(fixture.session));
    fixture
        .coordinator
        .clear_in_flight(correlation)
        .expect("clear handoff");
    assert!(fixture.coordinator.can_reuse_session(fixture.session));
    fixture
        .coordinator
        .resume_session(fixture.session)
        .expect("resume");
    assert_eq!(fixture.event_count(), 2);
}

#[test]
fn cancel_ack_and_original_terminal_are_order_independent() {
    for ack_first in [true, false] {
        let fixture = Fixture::new();
        let (correlation, _) = prepare_running(&fixture);
        fixture.coordinator.cancel(correlation).expect("cancel");
        if ack_first {
            fixture
                .coordinator
                .protocol_ack(correlation, CancelAck::NotPending)
                .expect("ack");
            assert_eq!(
                fixture
                    .coordinator
                    .protocol_terminal(correlation, ProtocolTerminal::Success),
                Ok(Delivery::DroppedLate)
            );
        } else {
            assert_eq!(
                fixture
                    .coordinator
                    .protocol_terminal(correlation, ProtocolTerminal::Success),
                Ok(Delivery::DroppedLate)
            );
            fixture
                .coordinator
                .protocol_ack(correlation, CancelAck::Requested)
                .expect("ack");
        }
        fixture
            .coordinator
            .driver_stopped(correlation)
            .expect("driver stop");
        fixture
            .coordinator
            .clear_in_flight(correlation)
            .expect("clear handoff");
        assert_eq!(
            fixture.coordinator.terminal(correlation),
            Some((
                TerminalOutcome::Failure(FailureCategory::Cancelled),
                CleanupStatus::Confirmed
            ))
        );
    }
}

#[test]
fn missing_ack_or_driver_stop_isolates_session_and_prevents_reuse() {
    for (missing_ack, missing_driver_stop) in [(true, false), (false, true)] {
        let fixture = Fixture::new();
        let (correlation, _) = prepare_running(&fixture);
        fixture.coordinator.cancel(correlation).expect("cancel");
        fixture
            .coordinator
            .protocol_terminal(correlation, ProtocolTerminal::Failure)
            .expect("original");
        if !missing_ack {
            fixture
                .coordinator
                .protocol_ack(correlation, CancelAck::Requested)
                .expect("ack");
        }
        if !missing_driver_stop {
            fixture
                .coordinator
                .driver_stopped(correlation)
                .expect("driver stop");
        }
        fixture
            .coordinator
            .clear_in_flight(correlation)
            .expect("clear handoff");
        fixture.advance(501);
        fixture.coordinator.timeout_now().expect("cleanup timeout");
        assert_eq!(
            fixture.coordinator.session_state(),
            Some(SessionState::Isolated)
        );
        assert!(!fixture.coordinator.can_reuse_session(fixture.session));
        assert_eq!(
            fixture.coordinator.resume_session(fixture.session),
            Err(CancellationError::Isolated)
        );
    }
}

#[test]
fn generation_change_after_admission_cancels_and_late_success_is_dropped() {
    let fixture = Fixture::new();
    let (correlation, _) = prepare_running(&fixture);
    assert_eq!(
        fixture
            .coordinator
            .invalidate_generation(7, fixture.version(2)),
        Ok(1)
    );
    assert_eq!(
        fixture
            .coordinator
            .protocol_terminal(correlation, ProtocolTerminal::Success),
        Ok(Delivery::DroppedLate)
    );
    assert_eq!(fixture.event_count(), 1);
}

#[test]
fn request_id_cannot_be_reused_and_no_replay_happens_before_handoff_clear() {
    let fixture = Fixture::new();
    let (correlation, _) = prepare_running(&fixture);
    fixture.coordinator.cancel(correlation).expect("cancel");
    assert_eq!(
        fixture
            .coordinator
            .register(correlation, fixture.version(1), fixture.deadline(100)),
        Err(CancellationError::SessionUnavailable)
    );
    fixture
        .coordinator
        .protocol_ack(correlation, CancelAck::Requested)
        .expect("ack");
    fixture
        .coordinator
        .protocol_terminal(correlation, ProtocolTerminal::Failure)
        .expect("original");
    fixture
        .coordinator
        .driver_stopped(correlation)
        .expect("driver stop");
    assert!(fixture.coordinator.resume_session(fixture.session).is_err());
    fixture
        .coordinator
        .clear_in_flight(correlation)
        .expect("clear");
    fixture
        .coordinator
        .resume_session(fixture.session)
        .expect("resume");
    assert_eq!(
        fixture
            .coordinator
            .register(correlation, fixture.version(1), fixture.deadline(100)),
        Err(CancellationError::DuplicateRequest)
    );
}
