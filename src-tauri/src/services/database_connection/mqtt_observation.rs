//! 复用已保存资源和宿主授权。MQTT 候选当前只在 Rust 内部提供。

mod approval;

use std::{collections::HashMap, net::SocketAddr, sync::Mutex, time::Duration};

use rustls::pki_types::ServerName;
use tokio::{
    sync::{oneshot, watch},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    database::MqttEpoch,
    database_agent_protocol::{Capability, ConnectionRef, PageLimit, PageParams, TimeoutMs},
    error::AppError,
    models::{ConnectionMode, DatabaseConnection, ResourceCapabilities, ResourceCategory},
    services::{
        database_agent::host_audit::{
            mqtt::{Permit, Receipt},
            FailureCategory,
        },
        database_agent::host_policy::{
            self, AdapterReadCapabilities, AuthenticatedSubject, ConnectionSnapshot,
            ConnectionVersion, FrozenReadScope, ReadRequest, ResourcePolicy,
        },
        database_connection_ref::{ReadOperation, ReadTarget},
        resource_connection::{ResourceAdapter, ResourceParams, ResourceRoute, TlsMode},
    },
};

pub(crate) use super::mqtt_protocol::{End, Observation, PreparedTls};
use super::{
    mqtt_protocol::{self, Budget, Session, MAX_MESSAGES},
    DatabaseCredentialRef, DatabasePassword,
};

const DRIVER: &str = "mqtt-v5-observation";
const TOPIC_SCOPE: &str = "mqtt-topic";
const MAX_TOPIC_BYTES: usize = 256;
const MAX_PENDING: usize = 32;
const DEFAULT_MS: u64 = 10_000;
const MAX_MS: u64 = 30_000;

pub(crate) struct Trust<'a> {
    /// 与认证主体同源的宿主审计 ID，不能从桌面请求中读取。
    audit_subject: i64,
    subject: &'a AuthenticatedSubject<'a>,
    policy: &'a ResourcePolicy<'a>,
    version: ConnectionVersion,
    live: &'a BoundAuthority,
}

/// 在宿主建立授权时绑定快照。持久代次即使相同，也不能把旧授权套到新快照上。
#[derive(Clone)]
struct BoundAuthority {
    epoch: MqttEpoch,
    host: watch::Receiver<Option<ConnectionVersion>>,
    source: approval::Authority,
}

impl BoundAuthority {
    fn matches(&self, other: &Self) -> bool {
        self.host.same_channel(&other.host)
            && matches!(self.host.has_changed(), Ok(false))
            && self.epoch.matches(&other.epoch)
            && self.source == other.source
    }
}

// 协议阶段另留出 DISCONNECT 时间。终态审计不能延长接收时的总预算。
const MAX_AUDIT_RESERVE: Duration = Duration::from_secs(2);
// Windows 定时器唤醒有粒度，给释放资源和返回拒绝预留时间。
const RETURN_RESERVE: Duration = Duration::from_millis(40);

/// 宿主在排队和选取预置快照前创建。字段私有且不实现 Clone，签发时一次性消费。
pub(crate) struct MqttRequest {
    id: Uuid,
    started_at: Instant,
    budget: TimeoutMs,
    deadline: Instant,
}

impl MqttRequest {
    pub(crate) fn receive(duration_ms: Option<u64>) -> Result<Self, AppError> {
        let started_at = Instant::now();
        let id = Uuid::new_v4();
        let duration_ms = duration_ms.unwrap_or(DEFAULT_MS);
        if !(200..=MAX_MS).contains(&duration_ms) {
            return Err(invalid("MQTT 观察时间超出范围"));
        }
        let budget = TimeoutMs::try_from(duration_ms as u32).map_err(|_| denied())?;
        Ok(Self {
            id,
            started_at,
            budget,
            deadline: started_at + Duration::from_millis(duration_ms),
        })
    }

    pub(crate) fn id(&self) -> Uuid {
        self.id
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    fn duration_ms(&self) -> u64 {
        u64::from(u32::from(self.budget))
    }
}

struct Grant {
    audit_subject: i64,
    scope: FrozenReadScope,
    request: MqttRequest,
    broker: Broker,
    live: BoundAuthority,
}

impl Grant {
    fn deadline(&self) -> Instant {
        // 授权可能更早过期。签发、兑换和交付都不能占用返回预留。
        self.request
            .deadline()
            .min(Instant::from_std(self.scope.deadline()))
            - RETURN_RESERVE
    }

    fn protocol_deadline(&self) -> Instant {
        // 文件审计只从原申请中预留四分之一，最多 2 秒。
        let reserve = Duration::from_millis(self.request.duration_ms() / 4).min(MAX_AUDIT_RESERVE);
        self.deadline() - reserve
    }

    fn can_start(&self, now: Instant) -> bool {
        // 协议层自行从 protocol_deadline 扣除断开时间。这里只判断是否还可发起审批。
        now < self.protocol_deadline() - mqtt_protocol::DISCONNECT_BUDGET
    }
}

#[derive(Default)]
pub(crate) struct MqttObservationService {
    pending: Mutex<HashMap<String, Grant>>,
}

#[derive(PartialEq, Eq)]
struct Broker {
    host: String,
    port: u16,
    username: String,
    account: String,
    tier: String,
    protected: bool,
    can_observe: bool,
}

/// 只在 Rust 宿主内传递。每次请求独占准入和终态回执，不能跨请求复用。
/// 只有能在 deadline 内撤销全部工作的宿主才可提供此通道。同步 SQLite、
/// keyring、审计或系统 DNS 不能在接到请求后启动，也不能转交阻塞池。
pub(crate) struct Host<'a> {
    // 现有同步审计无法保证截止。保留私有构造边界，禁止其他模块自行构造回执放行。
    tls: &'a PreparedTls,
    attempt: oneshot::Sender<Attempt>,
}

struct Attempt {
    request: approval::Request,
    // 主体和目标仅用于宿主核对审批，审计只记录摘要。
    audit_command: String,
    approved: oneshot::Sender<Approved>,
}

/// 可信宿主仅在逐项核对审批、代次及首写审计成功后交付，拒绝时关闭通道。
struct Approved {
    confirmation: approval::Confirmation,
    permit: Permit,
    credential: PreparedCredential,
    terminal: oneshot::Sender<Terminal>,
}

pub(crate) struct Terminal {
    pub(crate) id: Uuid,
    pub(crate) summary: String,
    pub(crate) collection: Result<(), FailureCategory>,
    pub(crate) deadline: Instant,
    pub(crate) persisted: oneshot::Sender<Receipt>,
}

fn collection_result(result: &Observation) -> Result<(), FailureCategory> {
    use FailureCategory as Failure;
    match result.end {
        End::Probed => Ok(()),
        End::Deadline | End::MessageLimit | End::ByteLimit if result.subscribed => Ok(()),
        End::Deadline => Err(Failure::OperationTimeout),
        End::AuthorizationChanged => Err(Failure::Revoked),
        End::Cancelled => Err(Failure::Cancelled),
        End::Rejected | End::CredentialUnavailable => Err(Failure::AuthenticationFailed),
        End::ProtocolError | End::PacketLimit => Err(Failure::ProtocolFailure),
        _ => Err(Failure::DriverFailure),
    }
}

/// 不接受调用方输入的口令。由宿主在建立可信连接快照时从系统凭据库预置，
/// 不在 MQTT 请求中执行同步读取。凭据不随引用驻留在 pending 表中。
pub(crate) struct PreparedCredential {
    version: ConnectionVersion,
    epoch: MqttEpoch,
    broker: Broker,
    password: DatabasePassword,
}

#[derive(Clone)]
pub(crate) struct SavedSnapshot {
    connection: DatabaseConnection,
    version: ConnectionVersion,
    epoch: MqttEpoch,
}

impl SavedSnapshot {
    // 宿主每次建立授权都得到独立撤权端，不能把恢复前的裸接收端重绑到新快照。
    fn bind(
        &self,
        source: Option<approval::Authority>,
    ) -> Result<(watch::Sender<Option<ConnectionVersion>>, BoundAuthority), AppError> {
        let source = source.ok_or_else(denied)?;
        if !self.epoch.current() {
            return Err(denied());
        }
        let (revoke, host) = watch::channel(Some(self.version));
        Ok((
            revoke,
            BoundAuthority {
                epoch: self.epoch.clone(),
                host,
                source,
            },
        ))
    }
}

/// 只供可信宿主预置快照，不在请求预算内执行同步 SQL。
fn saved_snapshot(db: &crate::database::Database, id: i64) -> Result<SavedSnapshot, AppError> {
    let saved = db
        .mqtt_snapshot(id)
        .map_err(|_| denied())?
        .ok_or_else(denied)?;
    let version = ConnectionVersion {
        id: saved.connection.id,
        config_generation: saved.config_generation,
        credential_generation: saved.credential_generation,
    };
    Ok(SavedSnapshot {
        connection: saved.connection,
        version,
        epoch: saved.epoch,
    })
}

impl PreparedCredential {
    fn matches(&self, grant: &Grant) -> bool {
        self.version == grant.scope.binding().connection
            && self.broker == grant.broker
            && self.epoch.matches(&grant.live.epoch)
    }

    fn from_saved_snapshot(
        db: &crate::database::Database,
        expected: &SavedSnapshot,
    ) -> Result<Self, AppError> {
        let _guard = super::DATABASE_CONNECTION_WRITES
            .try_lock()
            .map_err(|_| unavailable())?;
        Self::load_saved(db, expected, DatabaseCredentialRef::read)
    }

    fn load_saved(
        db: &crate::database::Database,
        expected: &SavedSnapshot,
        read: impl FnOnce(&DatabaseCredentialRef) -> Result<Option<DatabasePassword>, AppError>,
    ) -> Result<Self, AppError> {
        let current = saved_snapshot(db, expected.version.id)?;
        if current.version != expected.version || !current.epoch.matches(&expected.epoch) {
            return Err(denied());
        }
        Self::load(&current, read)
    }

    fn load(
        snapshot: &SavedSnapshot,
        read: impl FnOnce(&DatabaseCredentialRef) -> Result<Option<DatabasePassword>, AppError>,
    ) -> Result<Self, AppError> {
        let saved = &snapshot.connection;
        let version = snapshot.version;
        let broker = validate_broker(saved, false)?;
        if saved.id != version.id
            || saved.id <= 0
            || !broker.has_private_account(saved.id)
            || broker.host.parse::<std::net::IpAddr>().is_err()
            || !snapshot.epoch.current()
        {
            return Err(denied());
        }
        let password = read(&DatabaseCredentialRef::from_connection(saved)?)
            .map_err(|_| denied())?
            .filter(|value| !value.is_empty() && value.len() <= 4096)
            .ok_or_else(denied)?;
        // 同步读取不能被撤销。期间发生轮换或恢复时丢弃刚读取的凭据。
        if !snapshot.epoch.current() {
            return Err(denied());
        }
        Ok(Self {
            version,
            epoch: snapshot.epoch.clone(),
            broker,
            password,
        })
    }
}

impl Broker {
    fn has_private_account(&self, id: i64) -> bool {
        !self.username.trim().is_empty()
            && self
                .account
                .strip_prefix(&format!("database-{id}-"))
                .is_some_and(|suffix| Uuid::parse_str(suffix).is_ok())
    }
}

fn authorize(
    trust: &Trust<'_>,
    target: ReadTarget,
    request: &MqttRequest,
) -> Result<FrozenReadScope, AppError> {
    // 上游 validate_broker 已核实保存的能力。只映射这一项动作，不授予列表或写入。
    let (operation, capability, page) = match &target {
        ReadTarget::Connection => (
            ReadOperation::TestConnection,
            Capability::TestConnection,
            None,
        ),
        ReadTarget::Object { .. } => (
            ReadOperation::InspectObject,
            Capability::InspectObject,
            Some(PageParams {
                limit: PageLimit::try_from(MAX_MESSAGES as u16).map_err(|_| denied())?,
                cursor: None,
            }),
        ),
        _ => return Err(denied()),
    };
    host_policy::evaluate(
        trust.subject,
        trust.policy,
        &ConnectionSnapshot {
            version: trust.version,
            saved_capabilities: &[capability],
            max_page_size: MAX_MESSAGES as u16,
        },
        &AdapterReadCapabilities {
            connection: trust.version,
            verified: &[capability],
        },
        ReadRequest {
            connection_id: trust.version.id,
            operation,
            target,
            page,
            budget: request.budget,
            started_at: request.started_at.into_std(),
        },
        None,
        Instant::now().into_std(),
    )
    .map_err(|_| denied())
}

impl MqttObservationService {
    /// 宿主初始化时加载，不得在接收请求后启动系统根证书读取。
    pub(crate) async fn prepare_tls(
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<PreparedTls, End> {
        mqtt_protocol::prepare_tls(cancel, deadline).await
    }

    /// 宿主提供已持有的连接快照与 Topic 授权，签发过程无需读取 SQLite。
    pub(crate) fn issue(
        &self,
        request: MqttRequest,
        snapshot: &SavedSnapshot,
        trust: &Trust<'_>,
        topic: Option<String>,
    ) -> Result<ConnectionRef, AppError> {
        let connection = &snapshot.connection;
        if Instant::now() >= request.deadline() - RETURN_RESERVE
            || trust.audit_subject <= 0
            || trust.subject.id.len() > 256
            || !trust
                .live
                .source
                .allows(trust.subject.id, trust.audit_subject)
        {
            return Err(denied());
        }
        let broker = validate_broker(connection, topic.is_some())?;
        let target = match topic {
            Some(topic) if valid_topic(&topic) => ReadTarget::Object {
                namespace: TOPIC_SCOPE.into(),
                name: topic,
            },
            Some(_) => return Err(invalid("MQTT 需要有效的精确 Topic")),
            None => ReadTarget::Connection,
        };
        let scope = authorize(trust, target, &request)?;
        let live = trust.live.clone();
        if connection.id != trust.version.id
            || snapshot.version != trust.version
            || *live.host.borrow() != Some(trust.version)
            || !matches!(live.host.has_changed(), Ok(false))
            || !live.epoch.matches(&snapshot.epoch)
        {
            return Err(denied());
        }
        let grant = Grant {
            audit_subject: trust.audit_subject,
            scope,
            request,
            broker,
            live,
        };
        let mut pending = self.pending.try_lock().map_err(|_| denied())?;
        pending.retain(|_, grant| grant.live.epoch.current() && grant.deadline() > Instant::now());
        if pending.len() >= MAX_PENDING {
            return Err(AppError::ResourceUnsupported(
                "MQTT 连接引用数已达上限".into(),
            ));
        }
        // 引用独立生成，不能用审计中可见的请求 ID 兑换授权。
        let key = format!("cr_{}", Uuid::new_v4());
        let reference = ConnectionRef::try_from(key.clone()).map_err(|_| denied())?;
        if !grant.live.epoch.current() || Instant::now() >= grant.deadline() {
            return Err(denied());
        }
        pending.insert(key, grant);
        Ok(reference)
    }

    pub(crate) async fn run(
        &self,
        trust: &Trust<'_>,
        reference: ConnectionRef,
        cancel: &CancellationToken,
        host: Option<Host<'_>>,
    ) -> Result<Observation, AppError> {
        self.run_with_transport(trust, reference, cancel, host, mqtt_protocol::connect_tls)
            .await
    }

    // 对外入口固定使用校验过的 TLS。仅同模块测试可换用内存流验证完整交付流程。
    async fn run_with_transport<'a, T, Open>(
        &self,
        trust: &Trust<'_>,
        reference: ConnectionRef,
        cancel: &CancellationToken,
        host: Option<Host<'a>>,
        open: impl FnOnce(&'a PreparedTls, SocketAddr, ServerName<'static>) -> Open,
    ) -> Result<Observation, AppError>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        Open: std::future::Future<Output = Result<T, End>>,
    {
        let grant = {
            let key = String::from(reference);
            let mut pending = self.pending.try_lock().map_err(|_| denied())?;
            let grant = pending.get(&key).ok_or_else(denied)?;
            if grant.scope.binding().subject_id != trust.subject.id {
                return Err(denied());
            }
            // 同主体兑换时消费引用。拒绝、取消和代次失效后也不能重放。
            pending.remove(&key).ok_or_else(denied)?
        };
        let binding = grant.scope.binding();
        let deadline = grant.deadline();
        let budget = Budget {
            cancel: Some(cancel),
            deadline,
            live: Some(&grant.live.host),
            epoch: Some(&grant.live.epoch),
        };
        let recheck = || {
            budget.check().map_err(|_| denied())?;
            if !trust.live.matches(&grant.live)
                || trust.audit_subject != grant.audit_subject
                || trust.version != binding.connection
                || authorize(trust, binding.target.clone(), &grant.request)?.binding() != binding
            {
                return Err(denied());
            }
            budget.check().map_err(|_| denied())
        };
        recheck()?;
        let host = host.ok_or_else(unavailable)?;
        let broker = &grant.broker;
        if !broker.has_private_account(binding.connection.id) {
            return Err(denied());
        }
        // 系统解析器不能保证及时退出。仅在已保存的 IP 与证书 SAN 匹配时使用。
        let address = SocketAddr::new(broker.host.parse().map_err(|_| unavailable())?, broker.port);
        let name = ServerName::from(address.ip());
        let topic = match &binding.target {
            ReadTarget::Object { name, .. } => Some(name.as_str()),
            ReadTarget::Connection => None,
            _ => return Err(denied()),
        };
        let id = grant.request.id();
        let duration_ms = grant.request.duration_ms();
        let (approved, receipt) = oneshot::channel();
        let audit_command = audit_command(id, binding.connection.id, topic, duration_ms)?;
        let expected = approval::Request::for_grant(&grant);
        budget.check().map_err(|_| denied())?;
        if !grant.can_start(Instant::now()) {
            return Err(denied());
        }
        host.attempt
            .send(Attempt {
                request: expected.clone(),
                audit_command,
                approved,
            })
            .map_err(|_| unavailable())?;
        let admission = budget
            .wait(receipt)
            .await
            .map_err(|_| denied())?
            .map_err(|_| denied())?;
        let authorized = |permit: &Permit| {
            permit.allows(
                id,
                grant.audit_subject,
                binding.connection.id,
                binding.operation,
            )
        };
        if !authorized(&admission.permit) || admission.terminal.is_closed() {
            return Err(unavailable());
        }
        let Approved {
            confirmation,
            permit,
            credential,
            mut terminal,
        } = admission;
        // 首写本身不能放行。即使尚有审计和断开预留，迟到的确认也不能启动连接。
        let rejection = if !confirmation.consume(&expected, &grant.live) {
            Some(End::AuthorizationChanged)
        } else if !grant.can_start(Instant::now()) {
            Some(End::Deadline)
        } else {
            None
        };
        if let Some(end) = rejection {
            drop(credential);
            return Self::finish(
                id,
                budget,
                permit,
                terminal,
                Observation::ended(end),
                || Err(denied()),
            )
            .await;
        }
        let protocol_budget = Budget {
            deadline: grant.protocol_deadline(),
            ..budget
        };
        let result = if !credential.matches(&grant) {
            Observation::ended(End::CredentialUnavailable)
        } else if recheck().is_err() {
            Observation::ended(End::AuthorizationChanged)
        } else {
            let protocol = mqtt_protocol::run(
                open(host.tls, address, name),
                Session {
                    topic,
                    username: &broker.username,
                    password: Some(&credential.password),
                    budget: protocol_budget,
                },
                |active| {
                    let recheck = &recheck;
                    let permit = &permit;
                    async move {
                        active.check()?;
                        if !authorized(permit) {
                            return Err(End::Unavailable);
                        }
                        recheck().map_err(|_| End::AuthorizationChanged)
                    }
                },
                // 不运行可能同步编译正则或写敏感库的投影器。只交付消息类型与长度。
                |_| Ok("[REDACTED]".into()),
            );
            // 审计接收端若中途退出，直接丢弃协议 future 和流，不继续收取消息。
            tokio::select! {
                biased;
                _ = permit.closed() => return Err(unavailable()),
                _ = terminal.closed() => return Err(unavailable()),
                outcome = protocol => outcome,
            }
        };
        drop(credential);
        Self::finish(id, budget, permit, terminal, result, recheck).await
    }

    async fn finish(
        id: Uuid,
        budget: Budget<'_>,
        permit: Permit,
        terminal: oneshot::Sender<Terminal>,
        mut result: Observation,
        recheck: impl FnOnce() -> Result<(), AppError>,
    ) -> Result<Observation, AppError> {
        let deadline = budget.deadline;
        if let Err(end) = budget.check() {
            result.end = end;
        }
        if !matches!(
            result.end,
            End::Deadline | End::MessageLimit | End::ByteLimit
        ) {
            result.discard_messages();
        }
        // 取消、撤权也要尝试记录终态，但不能延长总截止或交付消息。
        let (persisted, ack) = oneshot::channel();
        let summary = format!(
            "phase=collection end={} count={} bytes={}",
            result.end.as_str(),
            result.messages.len(),
            result.raw_bytes
        );
        let final_budget = Budget {
            cancel: None,
            live: None,
            epoch: None,
            deadline,
        };
        final_budget.check().map_err(|_| unavailable())?;
        let collection = collection_result(&result);
        terminal
            .send(Terminal {
                id,
                summary,
                collection,
                deadline,
                persisted,
            })
            .map_err(|_| unavailable())?;
        // 终态始终尝试发送。等待回执期间若工作区失效，无需等待剩余预算才拒绝交付。
        let delivery = Budget {
            epoch: budget.epoch,
            ..final_budget
        };
        if !delivery
            .wait(ack)
            .await
            .map_err(|_| unavailable())?
            .is_ok_and(|receipt| receipt.matches(&permit, collection))
        {
            return Err(unavailable());
        }
        if matches!(
            result.end,
            End::CredentialUnavailable | End::AuthorizationChanged | End::Cancelled
        ) {
            return Err(denied());
        }
        recheck()?;
        Ok(result)
    }
}

fn audit_command(
    id: Uuid,
    connection_id: i64,
    topic: Option<&str>,
    duration_ms: u64,
) -> Result<String, AppError> {
    // 审计只保留单次请求内可关联的标签，避免 Topic 明文及低熵字典反查。
    let action = if let Some(topic) = topic {
        use ring::{hmac, rand::SystemRandom};
        let key = hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
            .map_err(|_| unavailable())?;
        let tag = hmac::sign(&key, topic.as_bytes());
        let digest: String = tag.as_ref()[..12]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("observe topic={digest}")
    } else {
        "test".into()
    };
    Ok(format!(
        "mqtt.{action} request={id} connection={connection_id} budget_ms={duration_ms}"
    ))
}

fn unavailable() -> AppError {
    AppError::ResourceUnsupported("MQTT 需要有界的宿主审批、凭据、直连地址和审计回执".into())
}

fn valid_topic(topic: &str) -> bool {
    !topic.is_empty()
        && topic.len() <= MAX_TOPIC_BYTES
        && !topic.starts_with("$share/")
        && !topic.starts_with("$queue/")
        && !topic
            .chars()
            .any(|ch| matches!(ch, '#' | '+') || ch.is_control())
}

fn validate_broker(connection: &DatabaseConnection, observe: bool) -> Result<Broker, AppError> {
    // 保存档位只能收紧权限。生产保护、禁用档位及未识别的策略均无可用审批路径。
    if connection.is_prod_protect
        || !matches!(
            connection.ai_tier.as_str(),
            "default" | "readonly" | "restricted" | "full"
        )
    {
        return Err(denied());
    }
    if !connection.engine.eq_ignore_ascii_case("mqtt")
        || connection.category != ResourceCategory::MessageQueue
        || connection.connection_mode != ConnectionMode::Native
        || connection.driver != DRIVER
        || connection.server_id != 0
        || connection.ssh_tunnel
        || connection.host.len() > 253
        || connection.credentials_ref.len() > 128
        || connection.tls_config.len() > 256
        || connection.username.len() > 512
        || !connection.capabilities.test_connection
        || (observe && !connection.capabilities.execute_read)
    {
        return Err(AppError::ResourceUnsupported(
            "当前连接未启用 MQTT 观测候选".into(),
        ));
    }
    let adapter = ResourceAdapter {
        driver: DRIVER,
        category: ResourceCategory::MessageQueue,
        mode: ConnectionMode::Native,
        capabilities: ResourceCapabilities {
            test_connection: true,
            execute_read: true,
            ..Default::default()
        },
    };
    let params = ResourceParams::from_adapter(connection, &adapter)?;
    let ResourceRoute::Direct { host, port } = params.route else {
        return Err(invalid("MQTT 候选只接受直连 Broker"));
    };
    if params.tls != (TlsMode::Required { verify: true }) {
        return Err(invalid("MQTT 连接须启用并校验 TLS"));
    }
    ServerName::try_from(host).map_err(|_| invalid("MQTT Broker 主机名无效"))?;
    Ok(Broker {
        host: host.into(),
        port,
        username: connection.username.clone(),
        account: connection.credentials_ref.clone(),
        tier: connection.ai_tier.clone(),
        protected: connection.is_prod_protect,
        can_observe: connection.capabilities.execute_read,
    })
}

fn denied() -> AppError {
    AppError::ResourceAuthRequired("MQTT 观测授权或连接引用无效".into())
}

fn invalid(message: &str) -> AppError {
    AppError::ResourceInvalidConfig(message.into())
}

#[cfg(test)]
#[path = "mqtt_observation/tests.rs"]
mod tests;
