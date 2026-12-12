//! 复用已保存资源和宿主授权。MQTT 候选当前只在 Rust 内部提供。

use std::{collections::HashMap, sync::Mutex, time::Duration};

use rustls::pki_types::ServerName;
use tokio::{sync::watch, time::Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    database_agent_protocol::ConnectionRef,
    error::AppError,
    models::{ConnectionMode, DatabaseConnection, ResourceCapabilities, ResourceCategory},
    services::{
        database_agent::host_policy::{AuthenticatedSubject, ConnectionVersion, ResourcePolicy},
        database_connection_ref::ReadOperation,
        resource_connection::{ResourceAdapter, ResourceParams, ResourceRoute, TlsMode},
    },
};

use super::mqtt_protocol::Observation;

const DRIVER: &str = "mqtt-v5-observation";
const TOPIC_SCOPE: &str = "mqtt-topic";
const MAX_TOPIC_BYTES: usize = 256;
const MAX_PENDING: usize = 32;
const DEFAULT_MS: u64 = 10_000;
const MAX_MS: u64 = 30_000;

pub(super) struct Trust<'a> {
    pub(super) subject: &'a AuthenticatedSubject<'a>,
    pub(super) policy: &'a ResourcePolicy<'a>,
    pub(super) version: ConnectionVersion,
    /// 宿主通过此通道撤销授权或更新代次。销毁发送端同样使授权失效。
    pub(super) live: &'a watch::Receiver<Option<ConnectionVersion>>,
}

struct Grant {
    subject_id: String,
    version: ConnectionVersion,
    target: Target,
    redeem_by: Instant,
    live: watch::Receiver<Option<ConnectionVersion>>,
}

#[derive(Default)]
pub(super) struct MqttObservationService {
    pending: Mutex<HashMap<String, Grant>>,
}

enum Target {
    Broker,
    Topic(String),
}

impl Target {
    fn authorize(&self, trust: &Trust<'_>) -> Result<(), AppError> {
        let subject = trust.subject;
        let policy = trust.policy;
        if trust.version != policy.connection
            || subject.id.is_empty()
            || subject.id != policy.subject_id
            || current_expiry(trust) <= Instant::now()
        {
            return Err(denied());
        }
        // 复用资源对象的精确授权范围。MQTT 主题独占命名空间，范围内不解释通配符。
        let operation = match self {
            Self::Broker => ReadOperation::TestConnection,
            Self::Topic(_) => ReadOperation::InspectObject,
        };
        let target = match self {
            Self::Broker => crate::services::database_connection_ref::ReadTarget::Connection,
            Self::Topic(topic) => crate::services::database_connection_ref::ReadTarget::Object {
                namespace: TOPIC_SCOPE.into(),
                name: topic.clone(),
            },
        };
        if !subject.permissions.contains(&operation)
            || policy.scope.restrict_to(operation, &target).is_err()
        {
            return Err(denied());
        }
        Ok(())
    }

    fn topic(&self) -> Option<&str> {
        match self {
            Self::Broker => None,
            Self::Topic(topic) => Some(topic),
        }
    }
}

impl MqttObservationService {
    /// 宿主提供已持有的连接快照与 Topic 授权，签发过程无需读取 SQLite。
    pub(super) fn issue(
        &self,
        connection: &DatabaseConnection,
        trust: &Trust<'_>,
        topic: Option<String>,
        duration_ms: Option<u64>,
    ) -> Result<ConnectionRef, AppError> {
        let duration_ms = duration_ms.unwrap_or(DEFAULT_MS);
        if !(200..=MAX_MS).contains(&duration_ms) {
            return Err(invalid("MQTT 观察时间超出范围"));
        }
        let target = match topic {
            Some(topic) if valid_topic(&topic) => Target::Topic(topic),
            Some(_) => return Err(invalid("MQTT 需要有效的精确 Topic")),
            None => Target::Broker,
        };
        target.authorize(trust)?;
        let mut live = trust.live.clone();
        if *live.borrow_and_update() != Some(trust.version) {
            return Err(denied());
        }
        if connection.id != trust.version.id {
            return Err(denied());
        }
        validate_broker(connection, &target)?;
        let expires = current_expiry(trust);
        if Instant::now() >= expires || !matches!(live.has_changed(), Ok(false)) {
            return Err(denied());
        }
        let grant = Grant {
            subject_id: trust.subject.id.to_owned(),
            version: trust.version,
            target,
            redeem_by: expires.min(Instant::now() + Duration::from_millis(MAX_MS)),
            live,
        };
        let mut pending = self.pending.try_lock().map_err(|_| denied())?;
        pending.retain(|_, grant| grant.redeem_by > Instant::now());
        if pending.len() >= MAX_PENDING {
            return Err(AppError::ResourceUnsupported(
                "MQTT 连接引用数已达上限".into(),
            ));
        }
        let key = format!("cr_{}", Uuid::new_v4());
        let reference = ConnectionRef::try_from(key.clone()).map_err(|_| denied())?;
        pending.insert(key, grant);
        Ok(reference)
    }

    pub(super) fn run(
        &self,
        trust: &Trust<'_>,
        reference: ConnectionRef,
        cancel: &CancellationToken,
    ) -> Result<Observation, AppError> {
        let grant = {
            let key = String::from(reference);
            let mut pending = self.pending.try_lock().map_err(|_| denied())?;
            let grant = pending.get(&key).ok_or_else(denied)?;
            if grant.subject_id != trust.subject.id {
                return Err(denied());
            }
            // 同主体兑换时消费引用。拒绝、取消和代次失效后也不能重放。
            pending.remove(&key).ok_or_else(denied)?
        };
        if grant.redeem_by <= Instant::now()
            || grant.version != trust.version
            || !trust.live.same_channel(&grant.live)
            || !matches!(grant.live.has_changed(), Ok(false))
            || cancel.is_cancelled()
        {
            return Err(denied());
        }
        grant.target.authorize(trust)?;
        // SQLite、系统凭据和审计接口没有可强制执行的总截止时间。
        // 在持有连接、凭据或审计资源前拒绝，避免超时后继续执行底层调用。
        Err(AppError::ResourceUnsupported(
            "MQTT 观测暂不可执行，当前 SQLite、凭据和审计接口无法保证 30 秒硬上限".into(),
        ))
    }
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

fn current_expiry(trust: &Trust<'_>) -> Instant {
    trust
        .subject
        .valid_until
        .min(trust.policy.valid_until)
        .into()
}

fn validate_broker(connection: &DatabaseConnection, target: &Target) -> Result<(), AppError> {
    if !connection.engine.eq_ignore_ascii_case("mqtt")
        || connection.category != ResourceCategory::MessageQueue
        || connection.connection_mode != ConnectionMode::Native
        || connection.driver != DRIVER
        || connection.username.len() > 512
        || !connection.capabilities.test_connection
        || (target.topic().is_some() && !connection.capabilities.execute_read)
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
    let ResourceRoute::Direct { host, .. } = params.route else {
        return Err(invalid("MQTT 候选只接受直连 Broker"));
    };
    if params.tls != (TlsMode::Required { verify: true }) {
        return Err(invalid("MQTT 连接须启用并校验 TLS"));
    }
    ServerName::try_from(host).map_err(|_| invalid("MQTT Broker 主机名无效"))?;
    Ok(())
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
