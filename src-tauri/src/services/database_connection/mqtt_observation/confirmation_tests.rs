use super::*;

use approval::{Authority, Confirmation, Requirement};

#[test]
fn missing_or_insufficient_authority_cannot_issue() {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let expiry = std::time::Instant::now() + Duration::from_secs(60);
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
    let reject = |snapshot: &SavedSnapshot, trust: &Trust<'_>| {
        for topic in [None, Some(TOPIC.into())] {
            assert!(matches!(
                service.issue_now(snapshot, trust, topic, None),
                Err(AppError::ResourceAuthRequired(_))
            ));
        }
    };
    assert!(fixture.snapshot.bind(None).is_err());
    for requirement in [Requirement::Denied, Requirement::TwoApprovers] {
        let (_owner, live) = fixture
            .snapshot
            .bind(Some(Authority::fixture(requirement)))
            .expect("bind");
        reject(
            &fixture.snapshot,
            &Trust {
                live: &live,
                ..trust
            },
        );
    }
    reject(
        &fixture.snapshot,
        &Trust {
            audit_subject: 2,
            ..trust
        },
    );
    let other = AuthenticatedSubject {
        id: "another",
        ..subject
    };
    let other_policy = ResourcePolicy {
        subject_id: other.id,
        ..policy
    };
    reject(
        &fixture.snapshot,
        &Trust {
            subject: &other,
            policy: &other_policy,
            ..trust
        },
    );
    let mut saved = fixture.snapshot.clone();
    for tier in ["disabled", "denied", "", "unknown"] {
        saved.connection.ai_tier = tier.into();
        reject(&saved, &trust);
    }
    saved.connection.is_prod_protect = true;
    saved.connection.ai_tier = "full".into();
    reject(&saved, &trust);
    assert!(service.pending.try_lock().expect("pending").is_empty());
}

#[test]
fn each_field_and_authority_instance_must_match() {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let expiry = std::time::Instant::now() + Duration::from_secs(60);
    let policy = fixture.policy(expiry);
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::InspectObject],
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
    let request = MqttRequest::receive(None).expect("receive");
    let decision = reviewed(&request, &trust, Some(TOPIC));
    let reference = service
        .issue(request, &fixture.snapshot, &trust, Some(TOPIC.into()))
        .expect("issue");
    let grant = service
        .pending
        .try_lock()
        .expect("pending")
        .remove(&String::from(reference))
        .expect("grant");
    let expected = approval::Request::for_grant(&grant);
    let reject = |change: fn(&mut approval::Request)| {
        let mut wrong = decision.clone();
        change(&mut wrong);
        assert!(!Confirmation::fixture(wrong, &fixture.live).consume(&expected, &grant.live));
    };
    reject(|r| r.id = Uuid::new_v4());
    reject(|r| r.audit_subject += 1);
    reject(|r| r.subject.push('x'));
    reject(|r| r.version.id += 1);
    reject(|r| r.version.config_generation = NonZeroU64::MAX);
    reject(|r| r.version.credential_generation = NonZeroU64::MAX);
    reject(|r| r.operation = ReadOperation::TestConnection);
    reject(|r| r.target = ReadTarget::object(TOPIC_SCOPE, "fixture/Allowed").expect("other topic"));
    reject(|r| r.duration_ms += 1);
    reject(|r| r.authorization_expires_at += Duration::from_nanos(1));
    reject(|r| r.deadline += Duration::from_nanos(1));
    let (_owner, other) = fixture.snapshot.bind(Some(source())).expect("rebind");
    assert!(!Confirmation::fixture(decision.clone(), &other).consume(&expected, &grant.live));
    assert!(Confirmation::fixture(decision, trust.live).consume(&expected, &grant.live));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Response {
    Refused,
    Revoked,
    OtherRequest,
    OtherTopic,
    Late,
    Accepted,
}

async fn exercise_response(journal: &mut Journal, response: Response) {
    let fixture = Fixture::saved("127.0.0.1", 8883);
    let (tls, _) = tls_pair();
    let service = MqttObservationService::default();
    let credential = fixture.credential();
    let request = MqttRequest::receive(Some(MAX_MS)).expect("receive");
    let id = request.id();
    // 让主体、策略分别限制原 30 秒请求。两个用例都应早于原截止结束。
    let short = request.started_at + Duration::from_secs(6);
    let long = request.deadline() + Duration::from_secs(10);
    let policy = fixture.policy(
        if response == Response::Late {
            short
        } else {
            long
        }
        .into_std(),
    );
    let subject = AuthenticatedSubject {
        id: policy.subject_id,
        permissions: &[ReadOperation::InspectObject],
        valid_until: if response == Response::Accepted {
            short
        } else {
            long
        }
        .into_std(),
    };
    let trust = Trust {
        audit_subject: 1,
        subject: &subject,
        policy: &policy,
        version: fixture.version,
        live: &fixture.live,
    };
    let expected = reviewed(&request, &trust, Some(TOPIC));
    let mut decision = expected.clone();
    match response {
        Response::OtherRequest => {
            decision.id = MqttRequest::receive(Some(MAX_MS)).expect("other").id()
        }
        Response::OtherTopic => {
            decision.target = ReadTarget::object(TOPIC_SCOPE, "fixture/other").expect("other")
        }
        _ => {}
    }
    let reference = service
        .issue(request, &fixture.snapshot, &trust, Some(TOPIC.into()))
        .expect("issue");
    let replay = String::from(reference);
    let (attempt, rx) = oneshot::channel();
    let cancel = CancellationToken::new();
    let (client, mut stream) = duplex(1024);
    let opened = Cell::new(false);
    let run = service.run_with_transport(
        &trust,
        reference,
        &cancel,
        Some(Host { tls: &tls, attempt }),
        |_, _, _| {
            assert_eq!(response, Response::Accepted, "unexpected transport open");
            assert!(!opened.replace(true));
            async move { Ok(client) }
        },
    );
    let host = async {
        let attempt = rx.await.expect("attempt");
        assert!(attempt.request == expected);
        assert!(!attempt.audit_command.contains(TOPIC));
        if response == Response::Refused {
            drop(attempt.approved);
            return;
        }
        // 错配组也交回本次合法首写、正确凭据和有效终态通道，唯一差别是逐次确认。
        let (pending, permit) = journal
            .begin(id, 1, fixture.version.id, ReadOperation::InspectObject)
            .expect("begin");
        let (terminal, rx) = oneshot::channel();
        let active = short - RETURN_RESERVE - MAX_AUDIT_RESERVE - mqtt_protocol::DISCONNECT_BUDGET;
        if response == Response::Late {
            tokio::time::sleep_until(active).await;
            assert!(Instant::now() >= active && Instant::now() < expected.deadline);
        }
        assert!(attempt
            .approved
            .send(Approved {
                confirmation: Confirmation::fixture(decision, trust.live),
                permit,
                credential,
                terminal,
            })
            .is_ok());
        if response == Response::Revoked {
            // 在交还执行权前撤销，模拟回执与撤权同时就绪。
            fixture._authority.send(None).expect("revoke");
            assert!(rx.await.is_err());
            pending
                .finish(Err(FailureCategory::Revoked))
                .expect("record revocation");
            return;
        }
        if response == Response::Accepted {
            send_fixture_frames(&mut stream, true).await;
            assert!(matches!(
                next_packet(&mut stream).await,
                Packet::Disconnect(_)
            ));
            assert!(Instant::now() >= active && Instant::now() < expected.deadline);
        }
        let terminal = rx.await.expect("terminal");
        assert_eq!(terminal.id, id);
        assert_eq!(terminal.deadline, expected.deadline);
        let collection = match response {
            Response::Accepted => Ok(()),
            Response::Late => Err(FailureCategory::OperationTimeout),
            Response::OtherRequest | Response::OtherTopic => Err(FailureCategory::Revoked),
            _ => panic!("unexpected terminal"),
        };
        assert_eq!(terminal.collection, collection);
        let receipt = pending.finish(collection).expect("persist");
        assert!(terminal.persisted.send(receipt).is_ok());
    };
    let (result, ()) = tokio::join!(run, host);
    assert_eq!(opened.get(), response == Response::Accepted);
    if response == Response::Accepted {
        let result = result.expect("accepted");
        assert_eq!(result.end, End::Deadline);
        assert!(result.connected && result.subscribed && result.disconnected_cleanly);
        assert_eq!(result.messages.len(), 1);
    } else {
        assert!(matches!(result, Err(AppError::ResourceAuthRequired(_))));
    }
    let (attempt, rx) = oneshot::channel();
    assert!(matches!(
        service
            .run_with_transport::<tokio::io::DuplexStream, _>(
                &trust,
                ConnectionRef::try_from(replay).expect("replay"),
                &cancel,
                Some(Host { tls: &tls, attempt }),
                |_, _, _| async { panic!("replay") },
            )
            .await,
        Err(AppError::ResourceAuthRequired(_))
    ));
    assert!(rx.await.is_err());
    eprintln!(
        "MQTT response={response:?} opens={} replay_attempts=0",
        u8::from(opened.get())
    );
}

#[tokio::test]
async fn only_current_confirmation_can_open_once() {
    let _serial = AUDIT_FIXTURE.lock().await;
    let dir = tempfile::tempdir().expect("temp");
    let mut journal = Journal::open(&dir.path().join("audit.sqlite")).expect("journal");
    for response in [
        Response::Refused,
        Response::Revoked,
        Response::OtherRequest,
        Response::OtherTopic,
        Response::Late,
        Response::Accepted,
    ] {
        exercise_response(&mut journal, response).await;
    }
}
