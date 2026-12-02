//! 受控 SQL Agent 的 JSON-RPC 2.0 线协议。
//!
//! 每条消息是一个 JSON 对象，使用具名 params 和字符串 id。宿主为每条请求分配
//! 会话内唯一的 id，收到响应时按 id 和原请求方法解码。批处理及无 id 的通知不属于 v1。
//! 新会话先成功协商，再发现能力。协商结果固定到会话，握手失败则结束会话。
//! 能力仅描述实现支持的操作，宿主仍需在每次调用前执行权限和审计策略。

use serde::{
    de::{value::MapAccessDeserializer, IgnoredAny, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{fmt, marker::PhantomData};
use uuid::{Uuid, Version};

pub use crate::models::{DatabaseColumnItem, DatabaseTableItem};

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_PAGE_SIZE: u16 = 200;
pub const MAX_TIMEOUT_MS: u32 = 60_000;
pub const MAX_CONNECTION_REF_TTL_MS: u32 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum JsonRpc {
    #[serde(rename = "2.0")]
    V2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RequestId(Uuid);

impl TryFrom<String> for RequestId {
    type Error = &'static str;

    fn try_from(wire: String) -> Result<Self, Self::Error> {
        canonical_v4(&wire).map(Self).ok_or("无效的请求标识")
    }
}

impl From<RequestId> for String {
    fn from(id: RequestId) -> Self {
        id.0.to_string()
    }
}

/// 由宿主签发的短生命周期一次性引用。有效期从签发起算，最多 30 秒，且不得超出原授权。
/// 引用绑定宿主授权的会话、请求、连接、操作及请求中的命名空间和对象。
/// 成功认领即原子消耗，即使随后失败、超时或取消也不能复用。
/// 继续分页或重试必须使用新请求 id 和新引用。
/// 引用不得持久化或写入日志。签发、核验和消耗由后续运行时实现。
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ConnectionRef(Uuid);

impl TryFrom<String> for ConnectionRef {
    type Error = &'static str;

    fn try_from(wire: String) -> Result<Self, Self::Error> {
        wire.strip_prefix("cr_")
            .and_then(canonical_v4)
            .map(Self)
            .ok_or("无效的连接引用")
    }
}

impl From<ConnectionRef> for String {
    fn from(reference: ConnectionRef) -> Self {
        format!("cr_{}", reference.0)
    }
}

fn canonical_v4(wire: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(wire).ok()?;
    (id.get_version() == Some(Version::Random)
        && id.get_variant() == uuid::Variant::RFC4122
        && id.hyphenated().to_string() == wire)
        .then_some(id)
}

#[derive(Serialize)]
pub struct Request {
    jsonrpc: JsonRpc,
    id: RequestId,
    #[serde(flatten)]
    call: Call,
}

#[derive(Serialize)]
#[serde(tag = "method", content = "params")]
pub enum Call {
    #[serde(rename = "agent.negotiate")]
    Negotiate(NegotiateParams),
    #[serde(rename = "agent.capabilities")]
    Capabilities(EmptyParams),
    #[serde(rename = "agent.cancel")]
    Cancel(CancelParams),
    #[serde(rename = "db.testConnection")]
    TestConnection(ConnectionParams),
    #[serde(rename = "db.listNamespaces")]
    ListNamespaces(ListParams),
    #[serde(rename = "db.listObjects")]
    ListObjects(ListObjectsParams),
    #[serde(rename = "db.inspectObject")]
    InspectObject(ObjectPageParams),
    #[serde(rename = "db.readRows")]
    ReadRows(ObjectPageParams),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestEnvelope<P> {
    jsonrpc: JsonRpc,
    id: RequestId,
    method: String,
    params: P,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Named<T>(#[serde(deserialize_with = "object")] T);

// serde 默认允许以数组表示某些结构体。线协议仅接受具名对象。
fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<T, D::Error> {
    struct Object<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }

    decoder.deserialize_map(Object(PhantomData))
}

impl Request {
    pub fn new(id: RequestId, call: Call) -> Result<Self, RpcError> {
        if let Call::Negotiate(params) = &call {
            params.validate()?;
        }
        if matches!(&call, Call::Cancel(params) if params.request_id == id) {
            return Err(RpcError::InvalidParams);
        }
        Ok(Self {
            jsonrpc: JsonRpc::V2,
            id,
            call,
        })
    }

    pub fn id(&self) -> RequestId {
        self.id
    }

    pub fn call(&self) -> &Call {
        &self.call
    }

    /// 直接从原始 JSON 分别读取信封和具名参数，保留 serde 对重复字段的检测。
    pub fn decode(json: &str) -> Result<Self, Failure> {
        serde_json::from_str::<IgnoredAny>(json)
            .map_err(|_| Failure::uncorrelated(UncorrelatedError::Parse))?;
        let envelope =
            object::<_, RequestEnvelope<IgnoredAny>>(&mut serde_json::Deserializer::from_str(json))
                .map_err(|_| Failure::uncorrelated(UncorrelatedError::InvalidRequest))?;
        let call = match envelope.method.as_str() {
            "agent.negotiate" => decode_call(json, Call::Negotiate),
            "agent.capabilities" => decode_call(json, Call::Capabilities),
            "agent.cancel" => decode_call(json, Call::Cancel),
            "db.testConnection" => decode_call(json, Call::TestConnection),
            "db.listNamespaces" => decode_call(json, Call::ListNamespaces),
            "db.listObjects" => decode_call(json, Call::ListObjects),
            "db.inspectObject" => decode_call(json, Call::InspectObject),
            "db.readRows" => decode_call(json, Call::ReadRows),
            _ => Err(RpcError::MethodNotFound),
        };
        call.and_then(|call| Self::new(envelope.id, call))
            .map_err(|kind| Failure::for_request(envelope.id, kind))
    }

    /// 宿主将完整响应交给原请求校验。只有匹配的响应才能结束该请求。
    /// 无请求标识的失败须由会话层处理，不能用于结束某一条在途请求。
    pub fn decode_response(&self, json: &str) -> Result<Reply, ResponseError> {
        match &self.call {
            Call::Negotiate(params) => self.decode_reply(json, |selected| {
                params
                    .verify_selection(&selected)
                    .map_err(|_| ResponseError::VersionMismatch)?;
                Ok(Reply::Negotiated(selected))
            }),
            Call::Capabilities(_) => {
                self.decode_reply(json, |result| Ok(Reply::Capabilities(result)))
            }
            Call::Cancel(_) => self.decode_reply(json, |result| Ok(Reply::Cancel(result))),
            Call::TestConnection(_) => {
                self.decode_reply(json, |result| Ok(Reply::TestConnection(result)))
            }
            Call::ListNamespaces(params) => self.decode_reply(json, |result: Page<Identifier>| {
                params.page.check_count(result.items.len())?;
                Ok(Reply::Namespaces(result))
            }),
            Call::ListObjects(params) => self.decode_reply(json, |result: ObjectsPage| {
                params.page.check_count(result.items.len())?;
                if result.namespace != params.namespace {
                    return Err(ResponseError::TargetMismatch);
                }
                Ok(Reply::Objects(result))
            }),
            Call::InspectObject(params) => self.decode_reply(json, |result: ColumnsPage| {
                params.page.check_count(result.items.len())?;
                if result.object != params.object {
                    return Err(ResponseError::TargetMismatch);
                }
                Ok(Reply::Columns(result))
            }),
            Call::ReadRows(params) => self.decode_reply(json, |result: RowPage| {
                params.page.check_count(result.rows.len())?;
                if result.object != params.object {
                    return Err(ResponseError::TargetMismatch);
                }
                if result
                    .rows
                    .iter()
                    .any(|row| row.len() != result.columns.len())
                {
                    return Err(ResponseError::RowWidthMismatch);
                }
                Ok(Reply::Rows(result))
            }),
        }
    }

    fn decode_reply<T: serde::de::DeserializeOwned>(
        &self,
        json: &str,
        validate: impl FnOnce(T) -> Result<Reply, ResponseError>,
    ) -> Result<Reply, ResponseError> {
        let response = serde_json::from_str::<Response<T>>(json)
            .map_err(|_| ResponseError::InvalidEnvelopeOrResult)?;
        match response {
            Response::Success(success) if success.id == self.id => validate(success.result),
            Response::Failure(failure) if failure.id() == Some(self.id) => {
                if matches!(
                    failure.error(),
                    RpcError::Cancelled | RpcError::ConnectTimeout | RpcError::OperationTimeout
                ) && matches!(
                    self.call,
                    Call::Negotiate(_) | Call::Capabilities(_) | Call::Cancel(_)
                ) {
                    return Err(ResponseError::InvalidEnvelopeOrResult);
                }
                Ok(Reply::Failure(failure))
            }
            _ => Err(ResponseError::IdMismatch),
        }
    }
}

fn decode_call<P: serde::de::DeserializeOwned>(
    json: &str,
    call: impl FnOnce(P) -> Call,
) -> Result<Call, RpcError> {
    let RequestEnvelope {
        jsonrpc: JsonRpc::V2,
        params: Named(params),
        ..
    } = serde_json::from_str(json).map_err(|_| RpcError::InvalidParams)?;
    Ok(call(params))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NegotiateParams {
    pub supported_versions: Vec<u16>,
}

impl NegotiateParams {
    fn validate(&self) -> Result<(), RpcError> {
        if self.supported_versions.is_empty() || self.supported_versions.contains(&0) {
            return Err(RpcError::InvalidParams);
        }
        Ok(())
    }

    /// 选取双方支持的最高版本。v1 的版本集合只有 1。
    pub fn negotiate(&self) -> Result<Negotiated, RpcError> {
        self.validate()?;
        if !self.supported_versions.contains(&PROTOCOL_VERSION) {
            return Err(RpcError::VersionMismatch);
        }
        Ok(Negotiated {
            protocol_version: PROTOCOL_VERSION,
        })
    }

    /// 宿主只接受自己提出且自身实现支持的版本。
    pub fn verify_selection(&self, selected: &Negotiated) -> Result<(), RpcError> {
        if selected.protocol_version == self.negotiate()?.protocol_version {
            Ok(())
        } else {
            Err(RpcError::VersionMismatch)
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Negotiated {
    pub protocol_version: u16,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyParams {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Capability {
    TestConnection,
    ListNamespaces,
    ListObjects,
    InspectObject,
    ReadRows,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub capabilities: Vec<Capability>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectionParams {
    #[serde(rename = "connection_ref")]
    pub connection_ref: ConnectionRef,
    pub timeout_ms: TimeoutMs,
}

/// 宿主从发出请求起计时，Agent 从接受请求起使用不长于此值的预算。先进入终态的
/// 结果生效，宿主超时后可发送取消并丢弃原请求的迟到响应。连接和操作超时可区分。
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct TimeoutMs(u32);

impl TryFrom<u32> for TimeoutMs {
    type Error = &'static str;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        (1..=MAX_TIMEOUT_MS)
            .contains(&value)
            .then_some(Self(value))
            .ok_or("超时预算超出范围")
    }
}

impl From<TimeoutMs> for u32 {
    fn from(timeout: TimeoutMs) -> Self {
        timeout.0
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    #[serde(deserialize_with = "object")]
    pub connection: ConnectionParams,
    #[serde(deserialize_with = "object")]
    pub page: PageParams,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListObjectsParams {
    #[serde(deserialize_with = "object")]
    pub connection: ConnectionParams,
    pub namespace: Identifier,
    #[serde(deserialize_with = "object")]
    pub page: PageParams,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectPageParams {
    #[serde(deserialize_with = "object")]
    pub connection: ConnectionParams,
    #[serde(deserialize_with = "object")]
    pub object: ObjectTarget,
    #[serde(deserialize_with = "object")]
    pub page: PageParams,
}

/// 驱动须按方言独立处理命名空间和对象名，保留原始拼写。组件中的点属于标识符本身。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectTarget {
    pub namespace: Identifier,
    pub name: Identifier,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Identifier(String);

impl TryFrom<String> for Identifier {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if !valid_identifier(&value) {
            return Err("无效的数据库标识符");
        }
        Ok(Self(value))
    }
}

fn valid_identifier(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

impl From<Identifier> for String {
    fn from(name: Identifier) -> Self {
        name.0
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageParams {
    #[serde(default = "default_page_limit")]
    pub limit: PageLimit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

impl PageParams {
    fn check_count(&self, count: usize) -> Result<(), ResponseError> {
        // PageLimit 已在构造时保证上限，同时检查当前请求实际选择的页大小。
        if count > usize::from(u16::from(self.limit)) {
            return Err(ResponseError::PageLimitExceeded);
        }
        Ok(())
    }
}

fn default_page_limit() -> PageLimit {
    PageLimit(MAX_PAGE_SIZE)
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct PageLimit(u16);

impl TryFrom<u16> for PageLimit {
    type Error = &'static str;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        (1..=MAX_PAGE_SIZE)
            .contains(&value)
            .then_some(Self(value))
            .ok_or("分页大小超出范围")
    }
}

impl From<PageLimit> for u16 {
    fn from(limit: PageLimit) -> Self {
        limit.0
    }
}

/// 游标由 Agent 生成，绑定原请求的会话、连接、操作、命名空间、对象和授权范围。
/// 续页必须沿用原目标及授权范围，并持有绑定到新请求 id 的新 connection_ref。
/// 宿主和 Agent 在续页时核验目标一致性，游标签发与核验由后续运行时实现。
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Cursor(Uuid);

impl TryFrom<String> for Cursor {
    type Error = &'static str;

    fn try_from(wire: String) -> Result<Self, Self::Error> {
        wire.strip_prefix("cur_")
            .and_then(canonical_v4)
            .map(Self)
            .ok_or("无效的分页游标")
    }
}

impl From<Cursor> for String {
    fn from(cursor: Cursor) -> Self {
        format!("cur_{}", cursor.0)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<Cursor>,
}

/// 页面中的对象名按此命名空间解释。客户端据此构造 ObjectTarget。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectsPage {
    pub namespace: Identifier,
    #[serde(deserialize_with = "table_items")]
    pub items: Vec<DatabaseTableItem>,
    pub next_cursor: Option<Cursor>,
}

fn table_items<'de, D: Deserializer<'de>>(decoder: D) -> Result<Vec<DatabaseTableItem>, D::Error> {
    let items: Vec<DatabaseTableItem> = named_items(decoder)?;
    if items.iter().any(|item| !valid_identifier(&item.name)) {
        return Err(serde::de::Error::custom("无效的数据库对象名"));
    }
    Ok(items)
}

fn named_items<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    decoder: D,
) -> Result<Vec<T>, D::Error> {
    let items = Vec::<Named<T>>::deserialize(decoder)?;
    Ok(items.into_iter().map(|Named(item)| item).collect())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ColumnsPage {
    #[serde(deserialize_with = "object")]
    pub object: ObjectTarget,
    #[serde(deserialize_with = "named_items")]
    pub items: Vec<DatabaseColumnItem>,
    pub next_cursor: Option<Cursor>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectionTest {
    pub latency_ms: u64,
}

/// 列表和读取均须在请求的 limit 处停止。读取仅针对已授权可只读访问的对象，
/// 由驱动生成有界查询。SQL NULL 用 JSON null 表示，每行按 columns 排序。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RowPage {
    #[serde(deserialize_with = "object")]
    pub object: ObjectTarget,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub next_cursor: Option<Cursor>,
}

/// 仅允许取消同一会话的在途数据库请求。取消 RPC 自身使用独立 id。
/// 重复取消、目标已终结和未知 id 均可得到同一个 NotPending 回执。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CancelParams {
    pub request_id: RequestId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CancelOutcome {
    /// 已提出取消。原请求仍只返回一次终态。若取消先于完成或超时生效，回 Cancelled。
    Requested,
    NotPending,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelResult {
    pub outcome: CancelOutcome,
}

/// Request::decode_response 返回的、已与原请求关联的结果。
pub enum Reply {
    Negotiated(Negotiated),
    Capabilities(Capabilities),
    Cancel(CancelResult),
    TestConnection(ConnectionTest),
    Namespaces(Page<Identifier>),
    Objects(ObjectsPage),
    Columns(ColumnsPage),
    Rows(RowPage),
    Failure(Failure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseError {
    InvalidEnvelopeOrResult,
    IdMismatch,
    VersionMismatch,
    TargetMismatch,
    PageLimitExceeded,
    RowWidthMismatch,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged, bound(deserialize = "T: Deserialize<'de>"))]
enum Response<T> {
    Success(#[serde(deserialize_with = "object")] SuccessEnvelope<T>),
    Failure(Failure),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct SuccessEnvelope<T> {
    jsonrpc: JsonRpc,
    id: RequestId,
    #[serde(deserialize_with = "object")]
    result: T,
}

/// Agent 发送的成功响应。接收方通过 Request::decode_response 解码。
#[derive(Serialize)]
pub struct Success<T> {
    jsonrpc: JsonRpc,
    pub id: RequestId,
    pub result: T,
}

impl<T> Success<T> {
    pub fn new(id: RequestId, result: T) -> Self {
        Self {
            jsonrpc: JsonRpc::V2,
            id,
            result,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(try_from = "Named<FailureEnvelope>")]
pub struct Failure {
    jsonrpc: JsonRpc,
    id: Option<RequestId>,
    error: RpcError,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureEnvelope {
    #[serde(rename = "jsonrpc")]
    _jsonrpc: JsonRpc,
    /// 仅当请求信封无效、无法信任其标识时使用 null。字段必须存在。
    #[serde(deserialize_with = "Deserialize::deserialize")]
    id: Option<RequestId>,
    #[serde(deserialize_with = "object")]
    error: RpcError,
}

#[derive(Clone, Copy)]
pub enum UncorrelatedError {
    Parse,
    InvalidRequest,
}

impl Failure {
    pub fn for_request(id: RequestId, error: RpcError) -> Self {
        Self {
            jsonrpc: JsonRpc::V2,
            id: Some(id),
            error,
        }
    }

    pub fn uncorrelated(error: UncorrelatedError) -> Self {
        let error = match error {
            UncorrelatedError::Parse => RpcError::ParseError,
            UncorrelatedError::InvalidRequest => RpcError::InvalidRequest,
        };
        Self {
            jsonrpc: JsonRpc::V2,
            id: None,
            error,
        }
    }

    pub fn id(&self) -> Option<RequestId> {
        self.id
    }

    pub fn error(&self) -> RpcError {
        self.error
    }
}

impl TryFrom<Named<FailureEnvelope>> for Failure {
    type Error = &'static str;

    fn try_from(Named(envelope): Named<FailureEnvelope>) -> Result<Self, Self::Error> {
        match (envelope.id, envelope.error) {
            (Some(id), error) => Ok(Self::for_request(id, error)),
            (None, RpcError::ParseError) => Ok(Self::uncorrelated(UncorrelatedError::Parse)),
            (None, RpcError::InvalidRequest) => {
                Ok(Self::uncorrelated(UncorrelatedError::InvalidRequest))
            }
            (None, _) => Err("此 Agent 错误必须携带有效的请求标识"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireError", into = "WireError")]
pub enum RpcError {
    ParseError,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    Internal,
    VersionMismatch,
    NegotiationRequired,
    Unsupported,
    AuthRequired,
    ConnectTimeout,
    OperationTimeout,
    Cancelled,
    AgentUnavailable,
    PolicyBlocked,
    RemoteFailure,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireError {
    code: i32,
    message: String,
}

// 枚举映射同时用于编码和解码，错误文本由协议生成，避免转发驱动或对端原文。
const ERRORS: &[(RpcError, i32, &str)] = &[
    (RpcError::ParseError, -32700, "Parse error"),
    (RpcError::InvalidRequest, -32600, "Invalid Request"),
    (RpcError::MethodNotFound, -32601, "Method not found"),
    (RpcError::InvalidParams, -32602, "Invalid params"),
    (RpcError::Internal, -32603, "Internal error"),
    (
        RpcError::VersionMismatch,
        -32001,
        "Incompatible protocol version",
    ),
    (
        RpcError::NegotiationRequired,
        -32002,
        "Protocol negotiation required",
    ),
    (
        RpcError::Unsupported,
        -32003,
        "Unsupported database capability",
    ),
    (
        RpcError::AuthRequired,
        -32004,
        "Connection reference unavailable",
    ),
    (
        RpcError::ConnectTimeout,
        -32005,
        "Database connection timed out",
    ),
    (
        RpcError::OperationTimeout,
        -32006,
        "Database operation timed out",
    ),
    (RpcError::Cancelled, -32007, "Request cancelled"),
    (
        RpcError::AgentUnavailable,
        -32008,
        "Database agent unavailable",
    ),
    (
        RpcError::PolicyBlocked,
        -32009,
        "Operation blocked by policy",
    ),
    (RpcError::RemoteFailure, -32010, "Database operation failed"),
];

impl RpcError {
    /// 转换到冻结的资源错误契约。操作超时在线上保留单独错误码。
    pub fn resource_code(self) -> &'static str {
        match self {
            Self::InvalidParams => "RESOURCE_INVALID_CONFIG",
            Self::MethodNotFound | Self::Unsupported => "RESOURCE_UNSUPPORTED",
            Self::AuthRequired => "RESOURCE_AUTH_REQUIRED",
            Self::ConnectTimeout => "RESOURCE_CONNECT_TIMEOUT",
            Self::Cancelled => "RESOURCE_CANCELLED",
            Self::VersionMismatch | Self::NegotiationRequired | Self::AgentUnavailable => {
                "RESOURCE_AGENT_UNAVAILABLE"
            }
            Self::PolicyBlocked => "RESOURCE_POLICY_BLOCKED",
            Self::ParseError
            | Self::InvalidRequest
            | Self::Internal
            | Self::OperationTimeout
            | Self::RemoteFailure => "RESOURCE_REMOTE_FAILURE",
        }
    }
}

impl From<RpcError> for WireError {
    fn from(error: RpcError) -> Self {
        let (_, code, message) = ERRORS
            .iter()
            .find(|(kind, _, _)| *kind == error)
            .copied()
            .unwrap_or((RpcError::Internal, -32603, "Internal error"));
        Self {
            code,
            message: message.into(),
        }
    }
}

impl TryFrom<WireError> for RpcError {
    type Error = &'static str;

    fn try_from(wire: WireError) -> Result<Self, Self::Error> {
        ERRORS
            .iter()
            .find(|(_, code, _)| *code == wire.code)
            .map(|(error, _, _)| *error)
            .ok_or("未知的 Agent 错误码")
    }
}

#[cfg(test)]
mod tests;
