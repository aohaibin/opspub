//! MQTT 5 短会话。复用 rumqttc 的编解码器，由本适配器掌控连接和出站帧。

use std::{future::Future, io::ErrorKind, sync::Arc, time::Duration};

use bytes::BytesMut;
use rumqttc::v5::mqttbytes::{
    v5::{
        Connect, ConnectProperties, ConnectReturnCode, Filter, Login, Packet, RetainForwardRule,
        SubAck, Subscribe, SubscribeReasonCode,
    },
    QoS,
};
use rustls::{pki_types::ServerName, ClientConfig, RootCertStore};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
    time::{sleep_until, timeout_at, Instant},
};
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::database::MqttEpoch;
use crate::services::database_agent::host_policy::ConnectionVersion;

const MAX_PACKET: usize = 64 * 1024;
const MAX_MESSAGE: usize = 32 * 1024;
const MAX_TOTAL: usize = 1024 * 1024;
pub(super) const MAX_MESSAGES: usize = 200;
pub(super) const DISCONNECT_BUDGET: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum End {
    Probed,
    Deadline,
    Cancelled,
    MessageLimit,
    ByteLimit,
    PacketLimit,
    Disconnected,
    Rejected,
    ProtocolError,
    TlsError,
    Unavailable,
    AuthorizationChanged,
    ProjectionFailed,
    CredentialUnavailable,
}

impl End {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Probed => "probed",
            Self::Deadline => "deadline",
            Self::Cancelled => "cancelled",
            Self::MessageLimit => "message_limit",
            Self::ByteLimit => "byte_limit",
            Self::PacketLimit => "packet_limit",
            Self::Disconnected => "disconnected",
            Self::Rejected => "rejected",
            Self::ProtocolError => "protocol_error",
            Self::TlsError => "tls_error",
            Self::Unavailable => "unavailable",
            Self::AuthorizationChanged => "authorization_changed",
            Self::ProjectionFailed => "projection_failed",
            Self::CredentialUnavailable => "credential_unavailable",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Observation {
    pub(crate) connected: bool,
    pub(crate) subscribed: bool,
    pub(crate) disconnected_cleanly: bool,
    pub(crate) messages: Vec<Message>,
    pub(crate) raw_bytes: usize,
    pub(crate) end: End,
    #[serde(skip)]
    outgoing_frame_complete: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Message {
    Text { byte_length: usize, text: String },
    Binary { byte_length: usize },
}

impl Observation {
    pub(super) fn ended(end: End) -> Self {
        Self {
            connected: false,
            subscribed: false,
            disconnected_cleanly: false,
            messages: Vec::new(),
            raw_bytes: 0,
            end,
            outgoing_frame_complete: true,
        }
    }

    pub(super) fn discard_messages(&mut self) {
        self.messages.clear();
        self.raw_bytes = 0;
    }

    fn push(
        &mut self,
        payload: &[u8],
        byte_stream: bool,
        redact: &impl Fn(&str) -> Result<String, End>,
    ) -> Result<(), End> {
        if payload.len() > MAX_MESSAGE || self.raw_bytes + payload.len() > MAX_TOTAL {
            return Err(End::ByteLimit);
        }
        let message = match std::str::from_utf8(payload) {
            Ok(text)
                if !byte_stream
                    && !text
                        .chars()
                        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')) =>
            {
                let text = redact(text)?;
                if text.len() > MAX_MESSAGE {
                    return Err(End::ByteLimit);
                }
                Message::Text {
                    byte_length: payload.len(),
                    text,
                }
            }
            _ => Message::Binary {
                byte_length: payload.len(),
            },
        };
        self.messages.push(message);
        self.raw_bytes += payload.len();
        if self.messages.len() == MAX_MESSAGES {
            return Err(End::MessageLimit);
        }
        Ok(())
    }
}

pub(crate) struct PreparedTls(TlsConnector);

#[cfg(test)]
impl PreparedTls {
    pub(super) fn fixture(roots: RootCertStore) -> Result<Self, End> {
        tls_connector(roots).map(Self)
    }
}

/// 宿主在签发观测引用前准备信任根。已进入系统调用的加载需要收尾后才能返回。
pub(crate) async fn prepare_tls(
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<PreparedTls, End> {
    load_roots(cancel, deadline, || {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        tls_connector(roots).map(PreparedTls)
    })
    .await?
}

async fn load_roots<T: Send + 'static>(
    cancel: &CancellationToken,
    deadline: Instant,
    load: impl FnOnce() -> T + Send + 'static,
) -> Result<T, End> {
    let budget = Budget {
        cancel: Some(cancel),
        deadline,
        live: None,
        epoch: None,
    };
    budget.check()?;
    let mut loader = tokio::task::spawn_blocking(load);
    let end = tokio::select! {
        biased;
        _ = cancel.cancelled() => End::Cancelled,
        _ = sleep_until(deadline) => End::Deadline,
        result = &mut loader => {
            budget.check()?;
            return result.map_err(|_| End::TlsError);
        }
    };
    loader.abort();
    let _ = loader.await;
    Err(end)
}

pub(super) async fn connect_tls(
    connector: &PreparedTls,
    address: std::net::SocketAddr,
    name: ServerName<'static>,
) -> Result<impl AsyncRead + AsyncWrite + Unpin, End> {
    // 只接受已确定的地址，避免 getaddrinfo 被转移到不可取消的阻塞池。
    let stream = TcpStream::connect(address)
        .await
        .map_err(|_| End::Unavailable)?;
    secure(&connector.0, name, stream).await
}

fn tls_connector(roots: RootCertStore) -> Result<TlsConnector, End> {
    if roots.is_empty() {
        return Err(End::TlsError);
    }
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|_| End::TlsError)?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

async fn secure<T: AsyncRead + AsyncWrite + Unpin>(
    connector: &TlsConnector,
    name: ServerName<'static>,
    stream: T,
) -> Result<tokio_rustls::client::TlsStream<T>, End> {
    connector
        .connect(name, stream)
        .await
        .map_err(|_| End::TlsError)
}

#[derive(Clone, Copy)]
pub(super) struct Budget<'a> {
    pub(super) cancel: Option<&'a CancellationToken>,
    pub(super) deadline: Instant,
    /// 每次变更或发送端关闭都使已经签发的引用失效。
    pub(super) live: Option<&'a watch::Receiver<Option<ConnectionVersion>>>,
    pub(super) epoch: Option<&'a MqttEpoch>,
}

impl Budget<'_> {
    pub(super) fn check_live(self) -> Result<(), End> {
        if self
            .live
            .is_some_and(|live| !matches!(live.has_changed(), Ok(false)))
            || self.epoch.is_some_and(|epoch| !epoch.current())
        {
            return Err(End::AuthorizationChanged);
        }
        Ok(())
    }

    pub(super) fn check(self) -> Result<(), End> {
        self.check_live()?;
        if self.cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(End::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(End::Deadline);
        }
        Ok(())
    }

    pub(super) async fn wait<T>(self, operation: impl Future<Output = T>) -> Result<T, End> {
        self.check()?;
        let result = tokio::select! {
            biased;
            _ = async {
                match self.epoch {
                    Some(epoch) => epoch.revoked().await,
                    None => std::future::pending().await,
                }
            } => return Err(End::AuthorizationChanged),
            _ = async {
                match self.live {
                    Some(live) => { let _ = live.clone().changed().await; }
                    None => std::future::pending().await,
                }
            } => return Err(End::AuthorizationChanged),
            _ = async {
                match self.cancel {
                    Some(cancel) => cancel.cancelled().await,
                    None => std::future::pending().await,
                }
            } => return Err(End::Cancelled),
            _ = sleep_until(self.deadline) => return Err(End::Deadline),
            result = operation => result,
        };
        self.check()?;
        Ok(result)
    }
}

pub(super) struct Session<'a> {
    pub(super) topic: Option<&'a str>,
    pub(super) username: &'a str,
    pub(super) password: Option<&'a str>,
    pub(super) budget: Budget<'a>,
}

pub(super) async fn run<'a, T: AsyncRead + AsyncWrite + Unpin, Recheck>(
    open: impl Future<Output = Result<T, End>>,
    session: Session<'a>,
    recheck: impl Fn(Budget<'a>) -> Recheck,
    redact: impl Fn(&str) -> Result<String, End>,
) -> Observation
where
    Recheck: Future<Output = Result<(), End>>,
{
    let mut result = Observation::ended(End::Unavailable);
    let mut socket = None;
    // 给正常结束和取消留出发送 DISCONNECT 的时间，结束后直接释放流。
    let active = Budget {
        deadline: session.budget.deadline - DISCONNECT_BUDGET,
        ..session.budget
    };
    let outcome = active
        .wait(async {
            socket = Some(open.await?);
            let stream = socket.as_mut().ok_or(End::Unavailable)?;
            exchange(stream, &session, active, &mut result, &recheck, &redact).await
        })
        .await;
    result.end = outcome
        .and_then(|outcome| outcome)
        .unwrap_or_else(|end| end);
    if let Some(mut stream) = socket {
        // 显式重申过期时间为 0，防止异常 CONNACK 为本次会话保留状态。
        if result.connected
            && result.outgoing_frame_complete
            && result.end != End::Disconnected
            && Instant::now() < session.budget.deadline
        {
            result.disconnected_cleanly = matches!(
                timeout_at(
                    session
                        .budget
                        .deadline
                        .min(Instant::now() + DISCONNECT_BUDGET),
                    async {
                        stream.write_all(&[0xe0, 7, 0, 5, 0x11, 0, 0, 0, 0]).await?;
                        stream.flush().await
                    },
                )
                .await,
                Ok(Ok(()))
            );
        }
    }
    if let Err(end) = session.budget.check_live() {
        result.end = end;
    }
    if !result.subscribed || result.end == End::AuthorizationChanged {
        result.discard_messages();
    }
    result
}

async fn exchange<'a, Recheck>(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    session: &Session<'_>,
    active: Budget<'a>,
    result: &mut Observation,
    recheck: &impl Fn(Budget<'a>) -> Recheck,
    redact: &impl Fn(&str) -> Result<String, End>,
) -> Result<End, End>
where
    Recheck: Future<Output = Result<(), End>>,
{
    let mut properties = ConnectProperties::new();
    properties.session_expiry_interval = Some(0);
    properties.max_packet_size = Some(MAX_PACKET as u32);
    properties.topic_alias_max = Some(0);
    properties.request_problem_info = Some(0);
    let mut login = session
        .password
        .map(|password| Login::new(session.username, password));
    let connect = Connect {
        // 每次独占随机 client ID，避免复用用户已有会话。
        client_id: Uuid::new_v4().simple().to_string(),
        clean_start: true,
        keep_alive: 0,
        properties: Some(properties),
    };
    let mut frame = BytesMut::new();
    let encoded = connect.write(&None, &login, &mut frame);
    if let Some(login) = login.as_mut() {
        login.password.zeroize();
    }
    let encoded_frame = Zeroizing::new(frame.to_vec());
    frame.as_mut().zeroize();
    encoded.map_err(|_| End::ProtocolError)?;
    recheck(active).await?;
    active.check()?;
    stream
        .write_all(&encoded_frame)
        .await
        .map_err(transport_error)?;
    stream.flush().await.map_err(transport_error)?;
    drop(encoded_frame);

    let Packet::ConnAck(ack) = read(stream).await? else {
        return Err(End::ProtocolError);
    };
    if ack.code != ConnectReturnCode::Success {
        return Err(End::Rejected);
    }
    result.connected = true;
    if ack.session_present
        || ack.properties.as_ref().is_some_and(|props| {
            props.session_expiry_interval.unwrap_or(0) != 0
                || props.authentication_method.is_some()
                || props.authentication_data.is_some()
                || props
                    .server_keep_alive
                    .is_some_and(|seconds| seconds < 30 && seconds != 0)
        })
    {
        return Err(End::ProtocolError);
    }

    let Some(topic) = session.topic else {
        return Ok(End::Probed);
    };
    let mut filter = Filter::new(topic, QoS::AtMostOnce);
    filter.retain_forward_rule = RetainForwardRule::Never;
    let mut subscription = Subscribe::new(filter, None);
    subscription.pkid = 1;
    let broker_max = ack
        .properties
        .as_ref()
        .and_then(|props| props.max_packet_size);
    let mut frame = BytesMut::new();
    Packet::Subscribe(subscription)
        .write(&mut frame, broker_max)
        .map_err(|_| End::PacketLimit)?;
    recheck(active).await?;
    active.check()?;
    // 取消若中断了 SUBSCRIBE 写入，直接关流，避免 DISCONNECT 被拼接到半个帧。
    result.outgoing_frame_complete = false;
    stream.write_all(&frame).await.map_err(transport_error)?;
    stream.flush().await.map_err(transport_error)?;
    result.outgoing_frame_complete = true;

    loop {
        match read(stream).await? {
            Packet::SubAck(SubAck {
                pkid: 1,
                return_codes,
                ..
            }) if !result.subscribed => match return_codes.as_slice() {
                [SubscribeReasonCode::Success(QoS::AtMostOnce)] => result.subscribed = true,
                [SubscribeReasonCode::NotAuthorized] => return Err(End::Rejected),
                _ => return Err(End::ProtocolError),
            },
            Packet::Publish(packet)
                if packet.qos == QoS::AtMostOnce
                    && !packet.dup
                    && !packet.retain
                    && packet.topic == topic.as_bytes()
                    && packet
                        .properties
                        .as_ref()
                        .is_none_or(|props| props.topic_alias.is_none()) =>
            {
                // MQTT 允许在 SUBACK 前投递。授权只覆盖本次请求中的精确 Topic。
                active.check()?;
                let byte_stream = packet
                    .properties
                    .as_ref()
                    .and_then(|props| props.payload_format_indicator)
                    == Some(0);
                result.push(&packet.payload, byte_stream, redact)?;
            }
            _ => return Err(End::ProtocolError),
        }
        // 内存传输或套接字缓冲区已满时也应让计时器和取消得到调度。
        tokio::task::yield_now().await;
    }
}

fn transport_error(error: std::io::Error) -> End {
    match error.kind() {
        ErrorKind::UnexpectedEof
        | ErrorKind::BrokenPipe
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted => End::Disconnected,
        _ => End::Unavailable,
    }
}

async fn read(stream: &mut (impl AsyncRead + Unpin)) -> Result<Packet, End> {
    // 按帧读取。总长度超过上限时只读取固定头，避免为超大 Remaining Length 分配空间。
    let mut header = [0u8; 5];
    header[0] = stream.read_u8().await.map_err(transport_error)?;
    let mut remaining = 0;
    for shift in 0..4 {
        let byte = stream.read_u8().await.map_err(transport_error)?;
        header[shift + 1] = byte;
        remaining |= usize::from(byte & 0x7f) << (7 * shift);
        if byte & 0x80 == 0 {
            if shift > 0 && byte == 0 {
                return Err(End::ProtocolError);
            }
            let header_len = shift + 2;
            let length = header_len + remaining;
            if length > MAX_PACKET {
                return Err(End::PacketLimit);
            }
            match header[0] {
                0xe0 => return Err(End::Disconnected),
                0x20 | 0x90 | 0x30 => {}
                _ => return Err(End::ProtocolError),
            }
            let mut frame = BytesMut::with_capacity(length);
            frame.extend_from_slice(&header[..header_len]);
            frame.resize(length, 0);
            stream
                .read_exact(&mut frame[header_len..])
                .await
                .map_err(transport_error)?;
            return Packet::read(&mut frame, Some(MAX_PACKET as u32))
                .map_err(|_| End::ProtocolError);
        }
    }
    Err(End::ProtocolError)
}

#[cfg(test)]
#[path = "mqtt_protocol/tests.rs"]
mod tests;
