//! Windows 安装包中的协议候选。构建与桌面主程序分离，只链接协议所需依赖。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    env,
    io::{self, BufRead, Read, Write},
    ops::ControlFlow,
    process::ExitCode,
};
use uuid::Uuid;

// 复用宿主协议。候选只使用请求解码及固定回执。
#[allow(dead_code)]
#[path = "../../src/database_agent_protocol.rs"]
mod database_agent_protocol;
mod models {
    // 共享协议引用这两种数据库成功结果。候选用无变体类型排除该结果，避免链接桌面模型和依赖。
    #[derive(serde::Serialize, serde::Deserialize)]
    pub enum DatabaseColumnItem {}

    #[derive(serde::Serialize, serde::Deserialize)]
    pub struct DatabaseTableItem {
        pub name: String,
        unavailable: DatabaseColumnItem,
    }
}

use database_agent_protocol::{
    Call, CancelOutcome, CancelResult, Capabilities, ConnectionRef, EmptyParams, Failure,
    Identifier, NegotiateParams, PageParams, Request, RequestId, RpcError, Success,
    UncorrelatedError,
};

const MAX_FRAME_BYTES: usize = 4 * 1024;
const MAX_CONSUMED_REFS: usize = 4096;
const V2_MAX_FRAME_BYTES: usize = 1024 * 1024;
const V2_MAX_OPERATION_BYTES: usize = 4 * 1024 * 1024;
const V2_MAX_PROJECTION_BYTES: usize = 16 * 1024;
const V2_MAX_ROWS: usize = 200;
const V2_MAX_COLUMNS: usize = 64;
const V2_MAX_CELL_BYTES: usize = 1024;

#[derive(Default)]
struct Session {
    negotiated: bool,
    protocol_v2: bool,
    worker_generation_v2: Option<u64>,
    seen_v2_ids: BTreeSet<String>,
    consumed_refs: BTreeSet<String>,
}

fn main() -> ExitCode {
    if env::args_os().len() != 1 || run(io::stdin().lock(), io::stdout().lock()).is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run(mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut session = Session::default();
    let mut frame = Vec::with_capacity(MAX_FRAME_BYTES);
    loop {
        frame.clear();
        let frame_limit = if session.protocol_v2 {
            V2_MAX_FRAME_BYTES
        } else {
            MAX_FRAME_BYTES
        };
        let count = input
            .by_ref()
            .take(frame_limit as u64)
            .read_until(b'\n', &mut frame)?;
        if count == 0 {
            return Ok(());
        }
        // 丢失帧边界后结束会话，防止把超长帧的剩余内容当成下一条请求。
        if count > frame_limit || frame.last() != Some(&b'\n') {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let request = match std::str::from_utf8(&frame) {
            Ok(json) => {
                if session.protocol_v2 || is_v2_negotiation(json) {
                    if session.respond_v2(json, &mut input, &mut output)? {
                        return Ok(());
                    }
                    continue;
                }
                Request::decode(json)
            }
            Err(_) => Err(Failure::uncorrelated(UncorrelatedError::Parse)),
        };
        match request {
            Ok(request) => {
                if session.respond(request, &mut output)?.is_break() {
                    return Ok(());
                }
            }
            Err(failure) => send(&mut output, &failure)?,
        }
    }
}

impl Session {
    fn respond(
        &mut self,
        request: Request,
        output: &mut impl Write,
    ) -> io::Result<ControlFlow<()>> {
        let id = request.id();
        let error = match request.call() {
            Call::Negotiate(params) => return self.negotiate(id, params, output),
            _ if !self.negotiated => RpcError::NegotiationRequired,
            Call::Capabilities(_) => {
                send(
                    output,
                    &Success::new(
                        id,
                        Capabilities {
                            capabilities: vec![],
                        },
                    ),
                )?;
                return Ok(ControlFlow::Continue(()));
            }
            Call::Cancel(_) => {
                // 所有数据库请求同步进入拒绝终态，没有在途操作可取消。
                send(
                    output,
                    &Success::new(
                        id,
                        CancelResult {
                            outcome: CancelOutcome::NotPending,
                        },
                    ),
                )?;
                return Ok(ControlFlow::Continue(()));
            }
            Call::TestConnection(params) => self.deny_operation(params.connection_ref),
            Call::ListNamespaces(params) => {
                self.deny_page(params.connection.connection_ref, &params.page, &[])
            }
            Call::ListObjects(params) => self.deny_page(
                params.connection.connection_ref,
                &params.page,
                &[&params.namespace],
            ),
            Call::InspectObject(params) | Call::ReadRows(params) => self.deny_page(
                params.connection.connection_ref,
                &params.page,
                &[&params.object.namespace, &params.object.name],
            ),
        };
        send(output, &Failure::for_request(id, error))?;
        Ok(ControlFlow::Continue(()))
    }

    fn respond_v2(
        &mut self,
        json: &str,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        let envelope = match serde_json::from_str::<V2Envelope>(json) {
            Ok(envelope) if envelope.jsonrpc == "2.0" => envelope,
            _ => {
                send_json(
                    output,
                    &json!({"jsonrpc":"2.0","id":Value::Null,"error":{"code":-32600,"message":"Invalid Request"}}),
                )?;
                return Ok(true);
            }
        };

        if envelope.id.as_deref().is_none_or(|id| !valid_id(id))
            || envelope.method.is_none()
            || envelope.params.is_none()
            || envelope.result.is_some()
            || envelope.error.is_some()
        {
            send_v2_error(output, envelope.id.as_deref(), -32600, "Invalid Request")?;
            return Ok(true);
        }

        if envelope.method.as_deref() == Some("agent.negotiate") {
            if self.protocol_v2 {
                send_v2_error(output, envelope.id.as_deref(), -32600, "Invalid Request")?;
                return Ok(true);
            }
            let params = envelope
                .params
                .clone()
                .and_then(|value| serde_json::from_value::<V2NegotiateParams>(value).ok());
            if params.is_some_and(|params| {
                !params.supported_versions.is_empty()
                    && !params.supported_versions.contains(&0)
                    && params.supported_versions.contains(&2)
            }) {
                let id = envelope.id.as_deref().expect("validated request id");
                if !self.seen_v2_ids.insert(id.to_owned()) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                send_json(
                    output,
                    &json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":2}}),
                )?;
                self.protocol_v2 = true;
                self.negotiated = true;
            } else {
                send_v2_error(
                    output,
                    envelope.id.as_deref(),
                    -32001,
                    "Incompatible protocol version",
                )?;
                return Ok(true);
            }
            return Ok(false);
        }

        if !self.protocol_v2 {
            send_v2_error(
                output,
                envelope.id.as_deref(),
                -32002,
                "Protocol negotiation required",
            )?;
            return Ok(false);
        }
        let Some(id) = envelope.id.as_deref().filter(|id| valid_id(id)) else {
            return Ok(true);
        };
        if !self.seen_v2_ids.insert(id.to_owned()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match envelope.method.as_deref() {
            Some("agent.capabilities") => {
                let valid_empty = envelope
                    .params
                    .clone()
                    .and_then(|value| serde_json::from_value::<EmptyParams>(value).ok())
                    .is_some();
                if !valid_empty {
                    send_v2_error(output, Some(id), -32602, "Invalid params")?;
                    return Ok(false);
                }
                send_json(
                    output,
                    &json!({"jsonrpc":"2.0","id":id,"result":{"capabilities":["executeRead","host.consumeRead","cancel"]}}),
                )?;
            }
            Some("agent.executeRead") => {
                let params = match envelope.params {
                    Some(value) => serde_json::from_value::<V2OperationParams>(value),
                    None => Err(serde::de::Error::custom("missing params")),
                };
                let params = match params {
                    Ok(params)
                        if params.worker_generation > 0
                            && self.worker_generation_v2.is_none_or(|generation| {
                                generation == params.worker_generation
                            })
                            && (1..=60_000).contains(&params.timeout_ms)
                            && valid_connection_ref(&params.connection_ref)
                            && valid_read_action(&params.action) =>
                    {
                        params
                    }
                    _ => {
                        send_v2_error(output, Some(id), -32602, "Invalid params")?;
                        return Ok(false);
                    }
                };
                self.worker_generation_v2
                    .get_or_insert(params.worker_generation);
                if self.consumed_refs.len() >= MAX_CONSUMED_REFS
                    || !self.consumed_refs.insert(params.connection_ref.clone())
                {
                    send_v2_error(output, Some(id), -32004, "Connection reference unavailable")?;
                    return Ok(false);
                }
                self.execute_v2_callback(id, params, input, output)?;
            }
            Some("agent.cancel") => {
                // 没有在途 operation 时，只能回报未处理，不改变其他会话状态。
                if envelope
                    .params
                    .clone()
                    .and_then(|value| serde_json::from_value::<V2CancelParams>(value).ok())
                    .is_none()
                {
                    send_v2_error(output, Some(id), -32602, "Invalid params")?;
                    return Ok(false);
                }
                send_json(
                    output,
                    &json!({"jsonrpc":"2.0","id":id,"result":{"outcome":"notPending"}}),
                )?;
            }
            _ => send_v2_error(output, Some(id), -32601, "Method not found")?,
        }
        Ok(false)
    }

    fn execute_v2_callback(
        &mut self,
        operation_id: &str,
        params: V2OperationParams,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let operation_uuid = Uuid::parse_str(operation_id)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        // Derive a distinct canonical id without enabling a random-number feature in this helper.
        let callback_id = Uuid::from_u128(operation_uuid.as_u128() ^ 1).to_string();
        if !self.seen_v2_ids.insert(callback_id.clone()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let callback = json!({
            "jsonrpc":"2.0",
            "id":callback_id,
            "method":"host.consumeRead",
            "params":{
                "operationId":operation_id,
                "workerGeneration":params.worker_generation,
                "connectionRef":params.connection_ref,
                "action":params.action,
            }
        });
        send_json(output, &callback)?;
        let mut bytes_read = 0usize;
        let mut cancel_ack_sent = false;
        loop {
            let raw = read_v2_frame(input, &mut bytes_read)?;
            let response: V2Envelope = serde_json::from_slice(&raw)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            if response.jsonrpc != "2.0" {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if response.method.as_deref() == Some("agent.cancel") {
                if response.result.is_some() || response.error.is_some() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let cancel_id = response
                    .id
                    .as_deref()
                    .filter(|id| valid_id(id))
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
                let cancel: V2CancelParams = response
                    .params
                    .clone()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
                    .and_then(|value| {
                        serde_json::from_value(value)
                            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
                    })?;
                if cancel.operation_id != operation_id
                    || cancel.worker_generation != params.worker_generation
                {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if cancel_ack_sent {
                    send_v2_error(
                        output,
                        Some(cancel_id),
                        -32009,
                        "Cancellation already accepted",
                    )?;
                    continue;
                }
                send_json(
                    output,
                    &json!({"jsonrpc":"2.0","id":cancel_id,"result":{"outcome":"accepted"}}),
                )?;
                cancel_ack_sent = true;
                continue;
            }
            if response.id.as_deref() != Some(callback_id.as_str())
                || response.method.is_some()
                || response.params.is_some()
                || (response.result.is_some() == response.error.is_some())
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // accepted ACK makes cancellation the only valid operation terminal.
            // A late Host result is drained to preserve framing, then ignored.
            if cancel_ack_sent {
                send_json(
                    output,
                    &json!({"jsonrpc":"2.0","id":operation_id,"result":{"workerGeneration":params.worker_generation,"outcome":"cancelled","analysis":null}}),
                )?;
                return Ok(());
            }
            if let Some(error) = response.error {
                let code = error.code;
                let _safe_protocol_message = error.message;
                let outcome = if code == -32007 {
                    "cancelled"
                } else {
                    "failed"
                };
                send_json(
                    output,
                    &json!({"jsonrpc":"2.0","id":operation_id,"result":{"workerGeneration":params.worker_generation,"outcome":outcome,"analysis":null}}),
                )?;
                return Ok(());
            }
            let result = response
                .result
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
            let callback_result: V2CallbackResult = serde_json::from_value(result)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            if callback_result.outcome != "completed"
                || callback_result.worker_generation != params.worker_generation
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            validate_projection(&callback_result.projection)?;
            let projection_bytes = serde_json::to_vec(&callback_result.projection)?;
            if projection_bytes.len() > V2_MAX_PROJECTION_BYTES
                || bytes_read.saturating_add(projection_bytes.len()) > V2_MAX_OPERATION_BYTES
            {
                send_v2_error(output, Some(operation_id), -32011, "Result limit exceeded")?;
                return Ok(());
            }
            // 仅根据 Host 过滤的投影生成非权威说明，不产生或替换任何行数据。
            let analysis = json!({"summary":format!("Host 提供了 {} 行、{} 列的只读结果。", callback_result.projection.rows.len(), callback_result.projection.columns.len())});
            let analysis_bytes = serde_json::to_vec(&analysis)?;
            if analysis_bytes.len() > 2048 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            send_json(
                output,
                &json!({"jsonrpc":"2.0","id":operation_id,"result":{"workerGeneration":params.worker_generation,"outcome":"completed","analysis":analysis}}),
            )?;
            return Ok(());
        }
    }

    fn negotiate(
        &mut self,
        id: RequestId,
        params: &NegotiateParams,
        output: &mut impl Write,
    ) -> io::Result<ControlFlow<()>> {
        // 协商结果固定到会话。再次协商与首次版本不匹配都在回执刷出后关闭会话。
        let result = if self.negotiated {
            Err(RpcError::InvalidRequest)
        } else {
            params.negotiate()
        };
        match result {
            Ok(version) => {
                send(output, &Success::new(id, version))?;
                self.negotiated = true;
                Ok(ControlFlow::Continue(()))
            }
            Err(error) => {
                send(output, &Failure::for_request(id, error))?;
                Ok(ControlFlow::Break(()))
            }
        }
    }

    fn deny_page(
        &mut self,
        reference: ConnectionRef,
        page: &PageParams,
        names: &[&Identifier],
    ) -> RpcError {
        // 候选从未签发游标，标识符仅接受字母、数字和下划线，排除路径及连接串语法。
        if page.cursor.is_some() || !names.iter().all(|name| simple_identifier(name)) {
            return RpcError::InvalidParams;
        }
        self.deny_operation(reference)
    }

    fn deny_operation(&mut self, reference: ConnectionRef) -> RpcError {
        // 宿主负责签发和授权。候选只记住本进程用过的引用，容量用尽时也拒绝新引用。
        if self.consumed_refs.len() == MAX_CONSUMED_REFS
            || !self.consumed_refs.insert(reference.into())
        {
            return RpcError::AuthRequired;
        }
        // 沿用 v1 的 operation_unsupported 线错误。
        RpcError::Unsupported
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct V2Envelope {
    jsonrpc: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<Value>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<V2WireError>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct V2WireError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct V2OperationParams {
    worker_generation: u64,
    connection_ref: String,
    timeout_ms: u32,
    action: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct V2NegotiateParams {
    supported_versions: Vec<u16>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct V2CancelParams {
    operation_id: String,
    worker_generation: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct V2CallbackResult {
    worker_generation: u64,
    outcome: String,
    projection: V2Projection,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct V2Projection {
    columns: Vec<V2Column>,
    rows: Vec<Vec<Option<String>>>,
    row_count: u32,
    truncated: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct V2Column {
    name: String,
    value_type: String,
}

fn is_v2_negotiation(json: &str) -> bool {
    serde_json::from_str::<V2Envelope>(json)
        .ok()
        .is_some_and(|envelope| {
            envelope.method.as_deref() == Some("agent.negotiate")
                && envelope
                    .params
                    .as_ref()
                    .and_then(|params| params.get("supportedVersions"))
                    .and_then(Value::as_array)
                    .is_some_and(|versions| {
                        versions.iter().any(|version| version.as_u64() == Some(2))
                    })
        })
}

fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).ok().is_some_and(|parsed| {
        parsed.get_version() == Some(uuid::Version::Random)
            && parsed.get_variant() == uuid::Variant::RFC4122
            && parsed.hyphenated().to_string() == id
    })
}

fn valid_connection_ref(reference: &str) -> bool {
    let parsed: Result<ConnectionRef, _> = reference.to_owned().try_into();
    parsed.is_ok()
}

fn valid_read_action(action: &Value) -> bool {
    let Some(object) = action.as_object() else {
        return false;
    };
    let Some(kind) = object.get("kind").and_then(Value::as_str) else {
        return false;
    };
    let required = match kind {
        "testConnection" => return object.len() == 1,
        "listNamespaces" => vec!["limit"],
        "listObjects" => vec!["namespace", "limit"],
        "inspectObject" | "readRows" => vec!["namespace", "name", "limit"],
        _ => return false,
    };
    if object.len() != required.len() + 1
        || required.iter().any(|field| !object.contains_key(*field))
    {
        return false;
    }
    let limit = object.get("limit").and_then(Value::as_u64).unwrap_or(0);
    (1..=V2_MAX_ROWS as u64).contains(&limit)
        && ["namespace", "name"]
            .iter()
            .filter_map(|field| object.get(*field))
            .all(|value| {
                value.as_str().is_some_and(|text| {
                    !text.is_empty() && text.len() <= 256 && !text.chars().any(char::is_control)
                })
            })
}

fn validate_projection(projection: &V2Projection) -> io::Result<()> {
    if projection.columns.len() > V2_MAX_COLUMNS
        || projection.rows.len() > V2_MAX_ROWS
        || projection.row_count as usize != projection.rows.len()
        || projection
            .rows
            .iter()
            .any(|row| row.len() != projection.columns.len())
        || projection.columns.iter().any(|column| {
            column.name.is_empty()
                || column.name.len() > 256
                || column.name.chars().any(char::is_control)
                || column.value_type.len() > 64
        })
        || projection
            .rows
            .iter()
            .flatten()
            .flatten()
            .any(|cell| cell.len() > V2_MAX_CELL_BYTES)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

fn read_v2_frame(input: &mut impl BufRead, total: &mut usize) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    let read = input
        .take((V2_MAX_FRAME_BYTES + 1) as u64)
        .read_until(b'\n', &mut frame)?;
    if read == 0 || read > V2_MAX_FRAME_BYTES || frame.last() != Some(&b'\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    *total = total
        .checked_add(read)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
    if *total > V2_MAX_OPERATION_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(frame)
}

fn send_json(output: &mut impl Write, value: &Value) -> io::Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    if frame.len() + 1 > V2_MAX_FRAME_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    frame.push(b'\n');
    output.write_all(&frame)?;
    output.flush()
}

fn send_v2_error(
    output: &mut impl Write,
    id: Option<&str>,
    code: i32,
    message: &str,
) -> io::Result<()> {
    send_json(
        output,
        &json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
    )
}

fn simple_identifier(name: &Identifier) -> bool {
    let name = String::from(name.clone());
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn send(output: &mut impl Write, response: &impl serde::Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *output, response)?;
    output.write_all(b"\n")?;
    output.flush()
}
