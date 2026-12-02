//! 宿主侧数据库 Agent 一次性连接引用。
//!
//! 该模块只保存短期、结构化的授权上下文。它不接触凭据、连接字符串或数据库句柄，
//! 也不负责启动 Agent。生产连接入口应在构造协议请求前取得宿主生成的请求 ID，
//! 用可信授权上下文签发引用，并在发送前原子消费引用。

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Instant,
};

use thiserror::Error;
use uuid::{Uuid, Version};

use crate::database_agent_protocol::{ConnectionRef, RpcError, MAX_CONNECTION_REF_TTL_MS};

const MAX_IDENTIFIER_BYTES: usize = 256;

/// 受引用保护的只读操作。写入、任意 SQL 和凭据操作没有对应变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOperation {
    TestConnection,
    ListNamespaces,
    ListObjects,
    InspectObject,
    ReadRows,
}

/// 结构化数据库目标。列表操作只使用连接或命名空间目标，对象读取使用完整对象目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadTarget {
    Connection,
    Namespace(String),
    Object { namespace: String, name: String },
}

impl ReadTarget {
    pub fn connection() -> Self {
        Self::Connection
    }

    pub fn namespace(namespace: impl Into<String>) -> Result<Self, ConnectionRefError> {
        let namespace = validate_identifier(namespace.into())?;
        Ok(Self::Namespace(namespace))
    }

    pub fn object(
        namespace: impl Into<String>,
        name: impl Into<String>,
    ) -> Result<Self, ConnectionRefError> {
        Ok(Self::Object {
            namespace: validate_identifier(namespace.into())?,
            name: validate_identifier(name.into())?,
        })
    }

    pub(crate) fn validate_for(&self, operation: ReadOperation) -> Result<(), ConnectionRefError> {
        let valid = match (operation, self) {
            (ReadOperation::TestConnection, Self::Connection)
            | (ReadOperation::ListNamespaces, Self::Connection)
            | (ReadOperation::ListObjects, Self::Namespace(_))
            | (ReadOperation::InspectObject, Self::Object { .. })
            | (ReadOperation::ReadRows, Self::Object { .. }) => true,
            _ => false,
        };
        valid
            .then_some(())
            .ok_or(ConnectionRefError::TargetMismatch)
    }
}

/// 一个已由宿主策略层核验过的授权范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationScope {
    operations: Vec<ReadOperation>,
    namespaces: Vec<String>,
    objects: Vec<ObjectGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ObjectGrant {
    namespace: String,
    name: String,
}

impl AuthorizationScope {
    pub fn new(
        operations: impl IntoIterator<Item = ReadOperation>,
        namespaces: impl IntoIterator<Item = String>,
        objects: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, ConnectionRefError> {
        let operations = operations.into_iter().collect::<Vec<_>>();
        if operations.is_empty() {
            return Err(ConnectionRefError::ScopeDenied);
        }
        let namespaces = namespaces
            .into_iter()
            .map(validate_identifier)
            .collect::<Result<Vec<_>, _>>()?;
        let objects = objects
            .into_iter()
            .map(|(namespace, name)| {
                Ok(ObjectGrant {
                    namespace: validate_identifier(namespace)?,
                    name: validate_identifier(name)?,
                })
            })
            .collect::<Result<Vec<_>, ConnectionRefError>>()?;
        Ok(Self {
            operations,
            namespaces,
            objects,
        })
    }

    fn permits(&self, operation: ReadOperation, target: &ReadTarget) -> bool {
        if !self.operations.contains(&operation) {
            return false;
        }
        match target {
            ReadTarget::Connection => true,
            ReadTarget::Namespace(namespace) => self.contains_namespace(namespace),
            ReadTarget::Object { namespace, name } => self.contains_object(namespace, name),
        }
    }

    pub(crate) fn contains_namespace(&self, namespace: &str) -> bool {
        self.namespaces.iter().any(|value| value == namespace)
    }

    pub(crate) fn contains_object(&self, namespace: &str, name: &str) -> bool {
        self.objects
            .iter()
            .any(|grant| grant.namespace == namespace && grant.name == name)
    }

    /// 冻结单个动作的授权和列表可见范围。按集合比较，避免续页依赖策略条目顺序。
    pub(crate) fn restrict_to(
        &self,
        operation: ReadOperation,
        target: &ReadTarget,
    ) -> Result<Self, ConnectionRefError> {
        target.validate_for(operation)?;
        if !self.permits(operation, target) {
            return Err(ConnectionRefError::ScopeDenied);
        }

        let (mut namespaces, mut objects) = match target {
            ReadTarget::Connection if operation == ReadOperation::ListNamespaces => {
                (self.namespaces.clone(), Vec::new())
            }
            ReadTarget::Connection => (Vec::new(), Vec::new()),
            ReadTarget::Namespace(namespace) => (
                vec![namespace.clone()],
                self.objects
                    .iter()
                    .filter(|grant| grant.namespace == *namespace)
                    .cloned()
                    .collect(),
            ),
            ReadTarget::Object { namespace, name } => (
                Vec::new(),
                vec![ObjectGrant {
                    namespace: namespace.clone(),
                    name: name.clone(),
                }],
            ),
        };
        namespaces.sort_unstable();
        namespaces.dedup();
        objects.sort_unstable();
        objects.dedup();
        Ok(Self {
            operations: vec![operation],
            namespaces,
            objects,
        })
    }
}

/// 宿主策略层交给引用管理器的可信上下文。
///
/// 字段保持私有，签发请求不能自行声明会话、连接或授权范围。当前模块不负责产生该上下文，
/// 接入时应由宿主持有的连接策略和已认证会话构造它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedAuthorization {
    session_id: String,
    connection_id: i64,
    scope: AuthorizationScope,
    valid_until_ms: u64,
}

impl TrustedAuthorization {
    pub(crate) fn new(
        session_id: impl Into<String>,
        connection_id: i64,
        scope: AuthorizationScope,
        valid_until_ms: u64,
    ) -> Result<Self, ConnectionRefError> {
        let session_id = validate_uuid(session_id.into(), "会话标识")?;
        if connection_id <= 0 {
            return Err(ConnectionRefError::InvalidInput("连接 ID 无效"));
        }
        Ok(Self {
            session_id,
            connection_id,
            scope,
            valid_until_ms,
        })
    }
}

/// 申请一次性引用时需要的宿主请求信息。
#[derive(Debug, Clone)]
pub struct IssueRequest {
    pub request_id: String,
    pub operation: ReadOperation,
    pub target: ReadTarget,
    pub ttl_ms: u32,
}

/// 消费成功后交给请求执行层的最小授权上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumedAuthorization {
    pub session_id: String,
    pub request_id: String,
    pub connection_id: i64,
    pub operation: ReadOperation,
    pub target: ReadTarget,
    pub scope: AuthorizationScope,
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionRefError {
    #[error("参数无效: {0}")]
    InvalidInput(&'static str),
    #[error("连接引用已过期")]
    Expired,
    #[error("连接引用不存在或已被消费")]
    Replay,
    #[error("会话作用域不匹配")]
    SessionMismatch,
    #[error("请求作用域不匹配")]
    RequestMismatch,
    #[error("连接作用域不匹配")]
    ConnectionMismatch,
    #[error("只读操作不匹配")]
    OperationMismatch,
    #[error("数据库目标不匹配")]
    TargetMismatch,
    #[error("授权范围不允许该只读目标")]
    ScopeDenied,
    #[error("连接引用已取消")]
    Cancelled,
    #[error("会话已撤销")]
    SessionRevoked,
    #[error("会话内请求 ID 已使用")]
    DuplicateRequestId,
}

impl ConnectionRefError {
    pub fn rpc_error(self) -> RpcError {
        match self {
            Self::InvalidInput(_) => RpcError::InvalidParams,
            Self::Expired
            | Self::Replay
            | Self::SessionMismatch
            | Self::RequestMismatch
            | Self::ConnectionMismatch
            | Self::SessionRevoked => RpcError::AuthRequired,
            Self::Cancelled => RpcError::Cancelled,
            Self::ScopeDenied => RpcError::PolicyBlocked,
            Self::TargetMismatch | Self::OperationMismatch | Self::DuplicateRequestId => {
                RpcError::InvalidParams
            }
        }
    }
}

pub(super) trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

struct MonotonicClock {
    started: Instant,
}

impl Clock for MonotonicClock {
    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
    }
}

struct Entry {
    request_id: String,
    authorization: TrustedAuthorization,
    operation: ReadOperation,
    target: ReadTarget,
    expires_at_ms: u64,
}

enum SessionState {
    Active(HashSet<String>),
    Revoked,
}

#[derive(Default)]
struct ManagerState {
    entries: HashMap<String, Entry>,
    sessions: HashMap<String, SessionState>,
}

/// 线程安全的短期引用存储。所有消费路径在同一把锁内完成校验和移除。
pub struct ConnectionRefManager {
    state: Mutex<ManagerState>,
    clock: Arc<dyn Clock>,
}

impl Default for ConnectionRefManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionRefManager {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(MonotonicClock {
            started: Instant::now(),
        }))
    }

    pub(super) fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Mutex::new(ManagerState::default()),
            clock,
        }
    }

    pub fn issue(
        &self,
        authorization: &TrustedAuthorization,
        request: IssueRequest,
    ) -> Result<ConnectionRef, ConnectionRefError> {
        request.target.validate_for(request.operation)?;
        if !authorization
            .scope
            .permits(request.operation, &request.target)
        {
            return Err(ConnectionRefError::ScopeDenied);
        }
        let request_id = validate_uuid(request.request_id, "请求标识")?;
        if request.ttl_ms == 0 || request.ttl_ms > MAX_CONNECTION_REF_TTL_MS {
            return Err(ConnectionRefError::InvalidInput(
                "连接引用有效期超出 30 秒上限",
            ));
        }
        let now = self.clock.now_ms();
        let requested_expiry = now
            .checked_add(u64::from(request.ttl_ms))
            .ok_or(ConnectionRefError::InvalidInput("连接引用有效期无效"))?;
        let expires_at_ms = requested_expiry.min(authorization.valid_until_ms);
        if expires_at_ms <= now {
            return Err(ConnectionRefError::Expired);
        }
        let reference = ConnectionRef::try_from(format!("cr_{}", Uuid::new_v4()))
            .map_err(|_| ConnectionRefError::InvalidInput("无法生成连接引用"))?;
        let key = String::from(reference);
        let entry = Entry {
            request_id,
            authorization: authorization.clone(),
            operation: request.operation,
            target: request.target,
            expires_at_ms,
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| ConnectionRefError::InvalidInput("连接引用存储不可用"))?;
        // 已签发的请求 ID 保留到会话撤销，引用消费或取消后也不能重新分配。
        let SessionState::Active(request_ids) = state
            .sessions
            .entry(authorization.session_id.clone())
            .or_insert_with(|| SessionState::Active(HashSet::new()))
        else {
            return Err(ConnectionRefError::SessionRevoked);
        };
        if !request_ids.insert(entry.request_id.clone()) {
            return Err(ConnectionRefError::DuplicateRequestId);
        }
        state.entries.insert(key, entry);
        Ok(reference)
    }

    /// 校验并原子消费。成功、失败、超时或取消后的执行层都不能再次使用该引用。
    pub fn consume(
        &self,
        reference: ConnectionRef,
        session_id: &str,
        request_id: &str,
        connection_id: i64,
        operation: ReadOperation,
        target: &ReadTarget,
    ) -> Result<ConsumedAuthorization, ConnectionRefError> {
        let key = String::from(reference);
        let mut state = self
            .state
            .lock()
            .map_err(|_| ConnectionRefError::InvalidInput("连接引用存储不可用"))?;
        let Some(entry) = state.entries.get(&key) else {
            return Err(ConnectionRefError::Replay);
        };
        let now = self.clock.now_ms();
        if now >= entry.expires_at_ms {
            state.entries.remove(&key);
            return Err(ConnectionRefError::Expired);
        }
        if entry.authorization.session_id != session_id {
            return Err(ConnectionRefError::SessionMismatch);
        }
        if entry.request_id != request_id {
            return Err(ConnectionRefError::RequestMismatch);
        }
        if entry.authorization.connection_id != connection_id {
            return Err(ConnectionRefError::ConnectionMismatch);
        }
        if entry.operation != operation {
            return Err(ConnectionRefError::OperationMismatch);
        }
        if entry.target != *target {
            return Err(ConnectionRefError::TargetMismatch);
        }
        if !entry.authorization.scope.permits(operation, target) {
            return Err(ConnectionRefError::ScopeDenied);
        }
        let entry = state
            .entries
            .remove(&key)
            .ok_or(ConnectionRefError::Replay)?;
        Ok(ConsumedAuthorization {
            session_id: entry.authorization.session_id,
            request_id: entry.request_id,
            connection_id: entry.authorization.connection_id,
            operation: entry.operation,
            target: entry.target,
            scope: entry.authorization.scope,
        })
    }

    /// 取消尚未认领的引用。已消费的引用自然不可取消，也不可重放。
    pub fn cancel(&self, reference: ConnectionRef) -> Result<(), ConnectionRefError> {
        let removed = self
            .state
            .lock()
            .map_err(|_| ConnectionRefError::InvalidInput("连接引用存储不可用"))?
            .entries
            .remove(&String::from(reference));
        removed.map(|_| ()).ok_or(ConnectionRefError::Cancelled)
    }

    /// 关闭该会话并撤销全部待用引用。Agent 重启须使用新的会话 ID。
    pub fn revoke_session(&self, session_id: &str) -> Result<usize, ConnectionRefError> {
        let session_id = validate_uuid(session_id.to_owned(), "会话标识")?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| ConnectionRefError::InvalidInput("连接引用存储不可用"))?;
        let before = state.entries.len();
        state
            .entries
            .retain(|_, entry| entry.authorization.session_id != session_id);
        state.sessions.insert(session_id, SessionState::Revoked);
        Ok(before - state.entries.len())
    }

    pub fn pending_count(&self) -> Result<usize, ConnectionRefError> {
        self.state
            .lock()
            .map(|state| state.entries.len())
            .map_err(|_| ConnectionRefError::InvalidInput("连接引用存储不可用"))
    }

    /// 主动回收待用引用。已签发请求 ID 仍留在本代次的账本中。
    pub(super) fn reap_expired(&self) -> Result<usize, ConnectionRefError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ConnectionRefError::InvalidInput("连接引用存储不可用"))?;
        let now = self.clock.now_ms();
        let before = state.entries.len();
        state.entries.retain(|_, entry| now < entry.expires_at_ms);
        Ok(before - state.entries.len())
    }
}

fn validate_identifier(value: String) -> Result<String, ConnectionRefError> {
    if value.trim().is_empty()
        || value.len() > MAX_IDENTIFIER_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(ConnectionRefError::InvalidInput("数据库目标标识无效"));
    }
    Ok(value)
}

fn validate_uuid(value: String, label: &'static str) -> Result<String, ConnectionRefError> {
    let uuid = Uuid::parse_str(&value).map_err(|_| ConnectionRefError::InvalidInput(label))?;
    if uuid.get_version() != Some(Version::Random)
        || uuid.get_variant() != uuid::Variant::RFC4122
        || uuid.hyphenated().to_string() != value
    {
        return Err(ConnectionRefError::InvalidInput(label));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Barrier,
    };
    use std::thread;

    struct TestClock(AtomicU64);

    impl Clock for TestClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct BlockingClock {
        pause_next_read: AtomicBool,
        entered: Barrier,
        released: Barrier,
    }

    impl Clock for BlockingClock {
        fn now_ms(&self) -> u64 {
            if self.pause_next_read.swap(false, Ordering::SeqCst) {
                self.entered.wait();
                self.released.wait();
            }
            100
        }
    }

    fn setup() -> (
        ConnectionRefManager,
        Arc<TestClock>,
        TrustedAuthorization,
        String,
        ReadTarget,
    ) {
        let clock = Arc::new(TestClock(AtomicU64::new(100)));
        let manager = ConnectionRefManager::with_clock(clock.clone());
        let session = "11111111-1111-4111-8111-111111111111";
        let scope = AuthorizationScope::new(
            [ReadOperation::ReadRows],
            [String::from("north")],
            [(String::from("north"), String::from("inventory"))],
        )
        .expect("scope");
        let authorization =
            TrustedAuthorization::new(session, 42, scope, 60_100).expect("authorization");
        let target = ReadTarget::object("north", "inventory").expect("target");
        (manager, clock, authorization, session.into(), target)
    }

    fn request_id(value: u8) -> String {
        format!("00000000-0000-4000-8000-{value:012}")
    }

    #[test]
    fn issue_consume_is_bound_and_single_use() {
        let (manager, _, authorization, session, target) = setup();
        let reference = manager
            .issue(
                &authorization,
                IssueRequest {
                    request_id: request_id(1),
                    operation: ReadOperation::ReadRows,
                    target: target.clone(),
                    ttl_ms: 30_000,
                },
            )
            .expect("issue");
        let consumed = manager
            .consume(
                reference,
                &session,
                &request_id(1),
                42,
                ReadOperation::ReadRows,
                &target,
            )
            .expect("consume");
        assert_eq!(consumed.connection_id, 42);
        assert_eq!(manager.pending_count().expect("count"), 0);
        assert_eq!(
            manager.consume(
                reference,
                &session,
                &request_id(1),
                42,
                ReadOperation::ReadRows,
                &target
            ),
            Err(ConnectionRefError::Replay)
        );
    }

    #[test]
    fn expiry_and_cancel_remove_pending_references() {
        let (manager, clock, authorization, session, target) = setup();
        let reference = manager
            .issue(
                &authorization,
                IssueRequest {
                    request_id: request_id(2),
                    operation: ReadOperation::ReadRows,
                    target: target.clone(),
                    ttl_ms: 30_000,
                },
            )
            .expect("issue");
        clock.0.store(30_100, Ordering::SeqCst);
        assert_eq!(
            manager.consume(
                reference,
                &session,
                &request_id(2),
                42,
                ReadOperation::ReadRows,
                &target
            ),
            Err(ConnectionRefError::Expired)
        );
        let reference = manager
            .issue(
                &authorization,
                IssueRequest {
                    request_id: request_id(3),
                    operation: ReadOperation::ReadRows,
                    target,
                    ttl_ms: 1_000,
                },
            )
            .expect("issue");
        manager.cancel(reference).expect("cancel");
        assert_eq!(manager.pending_count().expect("count"), 0);
        assert_eq!(
            manager.cancel(reference),
            Err(ConnectionRefError::Cancelled)
        );
    }

    #[test]
    fn scope_mismatch_does_not_consume_until_valid_claim() {
        let (manager, _, authorization, session, target) = setup();
        let reference = manager
            .issue(
                &authorization,
                IssueRequest {
                    request_id: request_id(4),
                    operation: ReadOperation::ReadRows,
                    target: target.clone(),
                    ttl_ms: 1_000,
                },
            )
            .expect("issue");
        assert_eq!(
            manager.consume(
                reference,
                &session,
                &request_id(4),
                99,
                ReadOperation::ReadRows,
                &target
            ),
            Err(ConnectionRefError::ConnectionMismatch)
        );
        assert_eq!(manager.pending_count().expect("count"), 1);
        manager
            .consume(
                reference,
                &session,
                &request_id(4),
                42,
                ReadOperation::ReadRows,
                &target,
            )
            .expect("valid claim");
    }

    fn read_request(id: u8, target: &ReadTarget) -> IssueRequest {
        IssueRequest {
            request_id: request_id(id),
            operation: ReadOperation::ReadRows,
            target: target.clone(),
            ttl_ms: 1_000,
        }
    }

    #[test]
    fn request_ids_stay_reserved_after_consume_and_cancel() {
        let (manager, _, authorization, session, target) = setup();
        let first = manager
            .issue(&authorization, read_request(7, &target))
            .expect("first issue");
        manager
            .consume(
                first,
                &session,
                &request_id(7),
                42,
                ReadOperation::ReadRows,
                &target,
            )
            .expect("consume first");
        assert_eq!(
            manager
                .issue(&authorization, read_request(7, &target))
                .err(),
            Some(ConnectionRefError::DuplicateRequestId)
        );

        let second = manager
            .issue(&authorization, read_request(8, &target))
            .expect("new ID");
        manager.cancel(second).expect("cancel second");
        assert_eq!(
            manager
                .issue(&authorization, read_request(8, &target))
                .err(),
            Some(ConnectionRefError::DuplicateRequestId)
        );
        let third = manager
            .issue(&authorization, read_request(9, &target))
            .expect("another new ID");
        manager
            .consume(
                third,
                &session,
                &request_id(9),
                42,
                ReadOperation::ReadRows,
                &target,
            )
            .expect("consume new ID");
    }

    #[test]
    fn concurrent_duplicate_request_ids_have_one_winner() {
        let (manager, _, authorization, _, target) = setup();
        // 唯一性按会话检查，即使两份宿主授权针对不同连接。
        let second = TrustedAuthorization::new(
            &authorization.session_id,
            99,
            authorization.scope.clone(),
            60_100,
        )
        .expect("second authorization");
        let barrier = Barrier::new(2);
        let [first, second] = thread::scope(|scope| {
            let workers = [&authorization, &second].map(|grant| {
                scope.spawn(|| {
                    barrier.wait();
                    manager.issue(grant, read_request(10, &target))
                })
            });
            workers.map(|worker| worker.join().expect("issue worker"))
        });
        assert_eq!(
            [first.is_ok(), second.is_ok()]
                .into_iter()
                .filter(|ok| *ok)
                .count(),
            1
        );
        assert_eq!(
            [first.err(), second.err()]
                .into_iter()
                .filter(|error| *error == Some(ConnectionRefError::DuplicateRequestId))
                .count(),
            1
        );
        assert_eq!(manager.pending_count().expect("pending"), 1);
    }

    #[test]
    fn revoke_rejects_old_authorization_and_late_inflight_issue() {
        let (_, _, authorization, session, target) = setup();
        let clock = Arc::new(BlockingClock {
            pause_next_read: AtomicBool::new(false),
            entered: Barrier::new(2),
            released: Barrier::new(2),
        });
        let manager = ConnectionRefManager::with_clock(clock.clone());
        let first = manager
            .issue(&authorization, read_request(11, &target))
            .expect("first issue");
        clock.pause_next_read.store(true, Ordering::SeqCst);
        let (revoked, late_issue) = thread::scope(|scope| {
            let worker = scope.spawn(|| manager.issue(&authorization, read_request(12, &target)));
            clock.entered.wait();
            let revoked = manager.revoke_session(&session);
            clock.released.wait();
            (revoked, worker.join().expect("issue worker"))
        });
        assert_eq!(revoked, Ok(1));
        assert_eq!(late_issue.err(), Some(ConnectionRefError::SessionRevoked));
        assert_eq!(
            manager.consume(
                first,
                &session,
                &request_id(11),
                42,
                ReadOperation::ReadRows,
                &target
            ),
            Err(ConnectionRefError::Replay)
        );
        assert_eq!(
            manager
                .issue(&authorization, read_request(13, &target))
                .err(),
            Some(ConnectionRefError::SessionRevoked)
        );
        assert_eq!(manager.pending_count().expect("pending"), 0);
    }

    #[test]
    fn revoke_before_first_issue_keeps_the_session_closed() {
        let (manager, _, authorization, session, target) = setup();
        assert_eq!(manager.revoke_session(&session), Ok(0));
        assert_eq!(
            manager
                .issue(&authorization, read_request(14, &target))
                .err(),
            Some(ConnectionRefError::SessionRevoked)
        );
        let restarted = TrustedAuthorization::new(
            "33333333-3333-4333-8333-333333333333",
            42,
            authorization.scope.clone(),
            60_100,
        )
        .expect("new session authorization");
        manager
            .issue(&restarted, read_request(14, &target))
            .expect("issue in new session");
    }

    #[test]
    fn session_revoke_isolation_and_concurrent_consume() {
        let (manager, _, authorization, session, target) = setup();
        let other_scope = AuthorizationScope::new(
            [ReadOperation::ReadRows],
            [String::from("north")],
            [(String::from("north"), String::from("inventory"))],
        )
        .expect("scope");
        let other = TrustedAuthorization::new(
            "22222222-2222-4222-8222-222222222222",
            42,
            other_scope,
            60_100,
        )
        .expect("other authorization");
        let first = manager
            .issue(
                &authorization,
                IssueRequest {
                    request_id: request_id(5),
                    operation: ReadOperation::ReadRows,
                    target: target.clone(),
                    ttl_ms: 1_000,
                },
            )
            .expect("first");
        let second = manager
            .issue(
                &other,
                IssueRequest {
                    request_id: request_id(6),
                    operation: ReadOperation::ReadRows,
                    target: target.clone(),
                    ttl_ms: 1_000,
                },
            )
            .expect("second");
        let manager = Arc::new(manager);
        let barrier = Arc::new(Barrier::new(2));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let manager = manager.clone();
            let barrier = barrier.clone();
            let session = session.clone();
            let target = target.clone();
            workers.push(thread::spawn(move || {
                barrier.wait();
                manager.consume(
                    first,
                    &session,
                    &request_id(5),
                    42,
                    ReadOperation::ReadRows,
                    &target,
                )
            }));
        }
        let results = workers
            .into_iter()
            .map(|worker| worker.join().expect("worker"))
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| **result == Err(ConnectionRefError::Replay))
                .count(),
            1
        );
        assert_eq!(manager.revoke_session(&session).expect("revoke"), 0);
        assert_eq!(
            manager
                .revoke_session("22222222-2222-4222-8222-222222222222")
                .expect("revoke other"),
            1
        );
        assert_eq!(manager.pending_count().expect("count"), 0);
        let _ = second;
    }
}
