use super::*;
use bytes::Bytes;
use rumqttc::v5::mqttbytes::v5::{ConnAck, Publish, PublishProperties};
use std::{cell::Cell, num::NonZeroU64, sync::mpsc};
use tokio::io::{duplex, DuplexStream};
use tokio::sync::oneshot;

const TOPIC: &str = "fixture/allowed";

async fn write(stream: &mut DuplexStream, packet: Packet) -> std::io::Result<()> {
    let mut bytes = BytesMut::new();
    packet.write(&mut bytes, None).expect("fixture packet");
    stream.write_all(&bytes).await
}

async fn outbound(stream: &mut DuplexStream) -> Packet {
    let first = stream.read_u8().await.expect("packet kind");
    let mut bytes = BytesMut::from(&[first][..]);
    let mut remaining = 0;
    for i in 0..4 {
        let byte = stream.read_u8().await.expect("frame length");
        bytes.extend_from_slice(&[byte]);
        remaining |= usize::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            let offset = bytes.len();
            bytes.resize(offset + remaining, 0);
            stream
                .read_exact(&mut bytes[offset..])
                .await
                .expect("frame");
            return Packet::read(&mut bytes, None).expect("decode outbound");
        }
    }
    panic!("invalid fixture size");
}

async fn accept(stream: &mut DuplexStream, topic: bool) -> String {
    let Packet::Connect(connect, will, login) = outbound(stream).await else {
        panic!("expected CONNECT");
    };
    assert!(connect.clean_start);
    assert!(will.is_none());
    assert!(login.is_none());
    let properties = connect.properties.expect("connect properties");
    assert_eq!(properties.session_expiry_interval, Some(0));
    assert_eq!(properties.max_packet_size, Some(MAX_PACKET as u32));
    write(
        stream,
        Packet::ConnAck(ConnAck {
            session_present: false,
            code: ConnectReturnCode::Success,
            properties: None,
        }),
    )
    .await
    .expect("connack");
    if topic {
        let Packet::Subscribe(subscribe) = outbound(stream).await else {
            panic!("expected SUBSCRIBE");
        };
        assert_eq!(subscribe.filters.len(), 1);
        assert_eq!(subscribe.filters[0].path, TOPIC);
        assert_eq!(subscribe.filters[0].qos, QoS::AtMostOnce);
        assert_eq!(
            subscribe.filters[0].retain_forward_rule,
            RetainForwardRule::Never
        );
        write(
            stream,
            Packet::SubAck(SubAck {
                pkid: subscribe.pkid,
                return_codes: vec![SubscribeReasonCode::Success(QoS::AtMostOnce)],
                properties: None,
            }),
        )
        .await
        .expect("suback");
    }
    connect.client_id
}

fn publication(topic: &str, payload: Bytes) -> Packet {
    Packet::Publish(Publish {
        dup: false,
        retain: false,
        qos: QoS::AtMostOnce,
        pkid: 0,
        topic: Bytes::copy_from_slice(topic.as_bytes()),
        payload,
        properties: None,
    })
}

async fn observe(
    stream: DuplexStream,
    topic: Option<&str>,
    duration_ms: u64,
    cancel: &CancellationToken,
) -> Observation {
    run(
        ready(stream),
        Session {
            topic,
            username: "",
            password: None,
            budget: Budget {
                cancel: Some(cancel),
                deadline: Instant::now() + Duration::from_millis(duration_ms),
                live: None,
                epoch: None,
            },
        },
        |_| async { Ok(()) },
        |text| Ok(text.replace("fixture-secret", "[REDACTED]")),
    )
    .await
}

async fn ready(stream: DuplexStream) -> Result<DuplexStream, End> {
    Ok(stream)
}

async fn closed(stream: &mut DuplexStream) {
    assert!(matches!(outbound(stream).await, Packet::Disconnect(_)));
    let mut byte = [0];
    assert_eq!(stream.read(&mut byte).await.expect("EOF"), 0);
}

#[tokio::test]
async fn probes_close_with_no_subscription_and_use_distinct_clients() {
    let cancel = CancellationToken::new();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let (client, mut server) = duplex(1024);
        let (result, id) = tokio::join!(observe(client, None, 500, &cancel), async {
            let id = accept(&mut server, false).await;
            closed(&mut server).await;
            id
        });
        assert!(result.connected);
        assert!(!result.subscribed);
        assert!(result.disconnected_cleanly);
        assert_eq!(result.end, End::Probed);
        ids.push(id);
    }
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test]
async fn projects_messages_and_disconnects_on_deadline() {
    let cancel = CancellationToken::new();
    let (client, mut server) = duplex(1024);
    let (result, ()) = tokio::join!(observe(client, Some(TOPIC), 300, &cancel), async {
        accept(&mut server, true).await;
        write(
            &mut server,
            publication(TOPIC, Bytes::from_static(b"fixture-secret")),
        )
        .await
        .expect("text");
        write(
            &mut server,
            publication(TOPIC, Bytes::from_static(&[0xff, 0xff])),
        )
        .await
        .expect("binary");
        closed(&mut server).await;
    });
    assert_eq!(result.end, End::Deadline);
    assert!(result.subscribed && result.disconnected_cleanly);
    assert_eq!(result.raw_bytes, 16);
    let json = serde_json::to_value(result).expect("projection");
    assert_eq!(json["messages"][0]["text"], "[REDACTED]");
    assert_eq!(
        json["messages"][1],
        serde_json::json!({"kind":"binary","byte_length":2})
    );
}

#[tokio::test]
async fn cancellation_ends_one_session() {
    let cancel = CancellationToken::new();
    let (client, mut server) = duplex(1024);
    let (result, ()) = tokio::join!(observe(client, Some(TOPIC), 1000, &cancel), async {
        accept(&mut server, true).await;
        cancel.cancel();
        closed(&mut server).await;
    });
    assert_eq!(result.end, End::Cancelled);
    assert!(result.disconnected_cleanly);
}

#[tokio::test]
async fn flood_is_bounded_by_message_count_and_raw_bytes() {
    for (size, end, count) in [
        (1, End::MessageLimit, MAX_MESSAGES),
        (MAX_MESSAGE, End::ByteLimit, MAX_TOTAL / MAX_MESSAGE),
    ] {
        let cancel = CancellationToken::new();
        let (client, mut server) = duplex(2 * MAX_PACKET);
        let (result, ()) = tokio::join!(observe(client, Some(TOPIC), 4_000, &cancel), async {
            accept(&mut server, true).await;
            for _ in 0..=count {
                let sent = write(
                    &mut server,
                    publication(TOPIC, Bytes::from(vec![0xff; size])),
                )
                .await;
                if sent.is_err() {
                    break;
                }
            }
            closed(&mut server).await;
        });
        assert_eq!(result.end, end);
        assert_eq!(result.messages.len(), count);
        assert_eq!(result.raw_bytes, size * count);
    }
}

#[tokio::test]
async fn wire_limits_reject_wrong_topic_and_oversize_before_payload() {
    for (frame, end) in [
        (vec![0x30, 0x80, 0x80, 0x04], End::PacketLimit),
        (vec![], End::ProtocolError),
    ] {
        let (client, mut server) = duplex(1024);
        let cancel = CancellationToken::new();
        let (result, ()) = tokio::join!(observe(client, Some(TOPIC), 1200, &cancel), async {
            accept(&mut server, true).await;
            if frame.is_empty() {
                write(&mut server, publication("fixture/denied", Bytes::new()))
                    .await
                    .expect("topic");
            } else {
                server.write_all(&frame).await.expect("header");
            }
            closed(&mut server).await;
        });
        assert_eq!(result.end, end);
        assert!(result.messages.is_empty());
    }
}

#[tokio::test]
async fn disconnect_drops_transport_and_does_not_reconnect() {
    let (client, mut server) = duplex(1024);
    let cancel = CancellationToken::new();
    let (result, ()) = tokio::join!(observe(client, Some(TOPIC), 800, &cancel), async {
        accept(&mut server, true).await;
        server.shutdown().await.expect("close server write");
        let mut byte = [0];
        assert_eq!(
            server.read(&mut byte).await.expect("verify client closed"),
            0
        );
    });
    assert_eq!(result.end, End::Disconnected);
    assert!(!result.disconnected_cleanly);
}

#[tokio::test]
async fn tls_failure_is_reported_without_mqtt_or_retry() {
    let (client, mut server) = duplex(1024);
    let name = ServerName::try_from("fixture.invalid").expect("server name");
    let mut roots = RootCertStore::empty();
    // 使用当前系统的信任根，服务端只结束 TLS 握手，无需启动监听端口。
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let cancel = CancellationToken::new();
    let (result, ()) = tokio::join!(
        run(
            async { secure(&tls_connector(roots)?, name, client).await },
            Session {
                topic: None,
                username: "",
                password: None,
                budget: Budget {
                    cancel: Some(&cancel),
                    deadline: Instant::now() + Duration::from_secs(2),
                    live: None,
                    epoch: None,
                },
            },
            |_| async { Ok(()) },
            |value| Ok(value.into())
        ),
        async {
            let first = server.read_u8().await.expect("TLS ClientHello");
            assert_eq!(first, 0x16);
            server.shutdown().await.expect("abort handshake");
        },
    );
    assert_eq!(result.end, End::TlsError);
    assert!(!result.connected);
}

#[tokio::test]
async fn cancellation_during_subscribe_write_closes_without_appending_a_frame() {
    let cancel = CancellationToken::new();
    let (client, mut server) = duplex(2);
    let (result, ()) = tokio::join!(observe(client, Some(TOPIC), 2500, &cancel), async {
        accept(&mut server, false).await;
        assert_eq!(server.read_u8().await.expect("partial SUBSCRIBE"), 0x82);
        cancel.cancel();
        let mut remaining = Vec::new();
        server.read_to_end(&mut remaining).await.expect("close");
        assert!(remaining.len() <= 2);
    });
    assert_eq!(result.end, End::Cancelled);
    assert!(result.connected);
    assert!(!result.subscribed);
    assert!(!result.disconnected_cleanly);
}

#[tokio::test]
async fn cancelling_or_timing_out_root_loading_joins_the_worker() {
    for expected in [End::Cancelled, End::Deadline] {
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let (started, loading) = oneshot::channel();
        let (release, blocked) = mpsc::channel();
        let (finished, joined) = oneshot::channel();
        let mut task = tokio::spawn(async move {
            let deadline = Instant::now()
                + if expected == End::Deadline {
                    Duration::from_millis(200)
                } else {
                    Duration::from_secs(2)
                };
            load_roots(&worker_cancel, deadline, move || {
                started.send(()).expect("started signal");
                blocked
                    .recv_timeout(Duration::from_secs(3))
                    .expect("release loader");
                finished.send(()).expect("finished signal");
            })
            .await
        });
        loading.await.expect("root loading entered");
        if expected == End::Cancelled {
            cancel.cancel();
        }
        assert!(tokio::time::timeout(Duration::from_millis(250), &mut task)
            .await
            .is_err());
        release.send(()).expect("loader remains owned");
        assert_eq!(task.await.expect("preparation"), Err(expected));
        joined
            .await
            .expect("loader finished before preparation returned");
    }
}

#[tokio::test]
async fn explicit_byte_stream_hides_printable_utf8() {
    let cancel = CancellationToken::new();
    let (client, mut server) = duplex(1024);
    let (result, ()) = tokio::join!(observe(client, Some(TOPIC), 350, &cancel), async {
        accept(&mut server, true).await;
        let Packet::Publish(mut packet) = publication(TOPIC, Bytes::from_static(b"printable"))
        else {
            panic!("expected PUBLISH");
        };
        packet.properties = Some(PublishProperties {
            payload_format_indicator: Some(0),
            ..Default::default()
        });
        write(&mut server, Packet::Publish(packet))
            .await
            .expect("marked byte stream");
        closed(&mut server).await;
    });
    let result = serde_json::to_value(result).expect("projection");
    assert_eq!(
        result["messages"],
        serde_json::json!([{"kind":"binary","byte_length":9}])
    );
}

#[tokio::test]
async fn live_revocation_or_generation_change_discards_buffer_and_disconnects() {
    let one = NonZeroU64::new(1).expect("generation");
    let two = NonZeroU64::new(2).expect("generation");
    let version = ConnectionVersion {
        id: 7,
        config_generation: one,
        credential_generation: one,
    };
    for change in [
        None,
        Some(ConnectionVersion {
            config_generation: two,
            ..version
        }),
        Some(ConnectionVersion {
            credential_generation: two,
            ..version
        }),
    ] {
        let (authority, live) = watch::channel(Some(version));
        let (client, mut server) = duplex(1024);
        let (first, projected) = oneshot::channel();
        let first = Cell::new(Some(first));
        let (result, ()) = tokio::join!(
            run(
                ready(client),
                Session {
                    topic: Some(TOPIC),
                    username: "",
                    password: None,
                    budget: Budget {
                        cancel: None,
                        deadline: Instant::now() + Duration::from_secs(2),
                        live: Some(&live),
                        epoch: None,
                    },
                },
                |_| async { Ok(()) },
                |text| {
                    first
                        .take()
                        .expect("no message projected after revocation")
                        .send(())
                        .expect("projection");
                    Ok(text.into())
                },
            ),
            async {
                accept(&mut server, true).await;
                write(
                    &mut server,
                    publication(TOPIC, Bytes::from_static(b"before")),
                )
                .await
                .expect("first payload");
                projected.await.expect("first payload projected");
                authority.send(change).expect("trusted update");
                write(
                    &mut server,
                    publication(TOPIC, Bytes::from_static(b"after")),
                )
                .await
                .expect("second payload");
                closed(&mut server).await;
            }
        );
        assert_eq!(result.end, End::AuthorizationChanged);
        assert!(result.subscribed && result.disconnected_cleanly);
        assert!(result.messages.is_empty());
        assert_eq!(result.raw_bytes, 0);
    }
}
