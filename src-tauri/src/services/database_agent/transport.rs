use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    time::{sleep_until, timeout, Instant},
};
use uuid::Uuid;

use crate::database_agent_protocol::{
    Call, CancelOutcome, CancelParams, Capability, EmptyParams, NegotiateParams, Reply, Request,
    RequestId, ResponseError, RpcError, PROTOCOL_VERSION,
};

use super::{Work, CANCEL_GRACE};

// 一帧一个 UTF-8 JSON 对象，以 LF 结束，兼容 CRLF。字节上限包含行结束符。
const MAX_FRAME_BYTES: usize = 1024 * 1024;

pub(super) struct Transport {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    frame: Vec<u8>,
}

pub(super) fn new_request(call: Call) -> Result<Request, RpcError> {
    Request::new(allocate_request_id()?, call)
}

pub(super) fn allocate_request_id() -> Result<RequestId, RpcError> {
    RequestId::try_from(Uuid::new_v4().to_string()).map_err(|_| RpcError::Internal)
}

impl Transport {
    pub(super) fn new(child: &mut Child) -> Result<Self, RpcError> {
        Ok(Self {
            stdin: child.stdin.take().ok_or(RpcError::Internal)?,
            stdout: BufReader::new(child.stdout.take().ok_or(RpcError::Internal)?),
            frame: Vec::new(),
        })
    }

    pub(super) async fn handshake(&mut self) -> Result<Vec<Capability>, RpcError> {
        let negotiate = new_request(Call::Negotiate(NegotiateParams {
            supported_versions: vec![PROTOCOL_VERSION],
        }))?;
        match self.exchange(&negotiate).await? {
            Reply::Negotiated(_) => {}
            Reply::Failure(failure) => return Err(failure.error()),
            _ => return Err(RpcError::InvalidRequest),
        }
        let capabilities = new_request(Call::Capabilities(EmptyParams {}))?;
        match self.exchange(&capabilities).await? {
            Reply::Capabilities(result) => Ok(result.capabilities),
            Reply::Failure(failure) => Err(failure.error()),
            _ => Err(RpcError::InvalidRequest),
        }
    }

    async fn exchange(&mut self, request: &Request) -> Result<Reply, RpcError> {
        self.write_frame(request).await?;
        decode(request, self.read_frame().await?)
    }

    pub(super) async fn execute(&mut self, mut job: Work) -> Result<(), RpcError> {
        if job.cancel.is_cancelled() || job.reply.is_closed() {
            let _ = job.reply.send(Err(RpcError::Cancelled));
            return Ok(());
        }
        if Instant::now() >= job.deadline {
            let _ = job.reply.send(Err(job.timeout_error));
            return Ok(());
        }

        let interrupted = tokio::select! {
            biased;
            _ = job.cancel.cancelled() => RpcError::Cancelled,
            _ = job.reply.closed() => RpcError::Cancelled,
            _ = sleep_until(job.deadline) => job.timeout_error,
            sent = self.write_frame(&job.request) => {
                if let Err(reason) = sent {
                    let _ = job.reply.send(Err(reason));
                    return Err(reason);
                }
                // 只有完整写入请求后才能在同一管道发送取消帧。
                return self.await_reply(job).await;
            }
        };
        let _ = job.reply.send(Err(interrupted));
        // write_all 中断可能留下半帧，本会话不能再复用。
        Err(RpcError::AgentUnavailable)
    }

    async fn await_reply(&mut self, mut job: Work) -> Result<(), RpcError> {
        let interrupted = tokio::select! {
            biased;
            _ = job.cancel.cancelled() => RpcError::Cancelled,
            _ = job.reply.closed() => RpcError::Cancelled,
            _ = sleep_until(job.deadline) => job.timeout_error,
            frame = self.read_frame() => {
                let reply = frame.and_then(|frame| decode(&job.request, frame));
                match reply {
                    Ok(Reply::Failure(failure)) => {
                        let _ = job.reply.send(Err(failure.error()));
                        return Ok(());
                    }
                    Ok(reply) => {
                        let _ = job.reply.send(Ok(reply));
                        return Ok(());
                    }
                    Err(reason) => {
                        let _ = job.reply.send(Err(reason));
                        return Err(reason);
                    }
                }
            }
        };
        let _ = job.reply.send(Err(interrupted));
        log::info!(target: "database_agent", "数据库 Agent 请求提前结束 ({interrupted:?})");
        timeout(CANCEL_GRACE, self.finish_cancel(&job.request))
            .await
            .map_err(|_| RpcError::AgentUnavailable)?
    }

    async fn finish_cancel(&mut self, original: &Request) -> Result<(), RpcError> {
        let cancel = new_request(Call::Cancel(CancelParams {
            request_id: original.id(),
        }))?;
        self.write_frame(&cancel).await?;
        let mut ack_received = false;
        let mut original_finished = false;
        // ACK 与原请求的终态可乱序到达。两者齐全后才允许发送下一条数据库请求。
        while !(ack_received && original_finished) {
            let frame = self.read_frame().await?;
            #[derive(Deserialize)]
            struct ResponseId {
                id: RequestId,
            }
            let ResponseId { id } =
                serde_json::from_str(frame).map_err(|_| RpcError::InvalidRequest)?;
            if id == original.id() && !original_finished {
                decode(original, frame)?;
                original_finished = true;
            } else if id == cancel.id() && !ack_received {
                match decode(&cancel, frame)? {
                    Reply::Cancel(result) => match result.outcome {
                        CancelOutcome::Requested | CancelOutcome::NotPending => ack_received = true,
                    },
                    _ => return Err(RpcError::InvalidRequest),
                }
            } else {
                return Err(RpcError::InvalidRequest);
            }
        }
        Ok(())
    }

    async fn write_frame(&mut self, request: &Request) -> Result<(), RpcError> {
        let mut bytes = serde_json::to_vec(request).map_err(|_| RpcError::Internal)?;
        if bytes.len() >= MAX_FRAME_BYTES {
            return Err(RpcError::InvalidParams);
        }
        bytes.push(b'\n');
        self.stdin
            .write_all(&bytes)
            .await
            .map_err(|_| RpcError::AgentUnavailable)?;
        self.stdin
            .flush()
            .await
            .map_err(|_| RpcError::AgentUnavailable)
    }

    pub(super) async fn read_frame(&mut self) -> Result<&str, RpcError> {
        // select! 可中断等待。已读取的半帧保存在 Transport 内，供下一次读取续接。
        if self.frame.ends_with(b"\n") {
            self.frame.clear();
        }
        loop {
            let available = self
                .stdout
                .fill_buf()
                .await
                .map_err(|_| RpcError::AgentUnavailable)?;
            if available.is_empty() {
                return Err(RpcError::AgentUnavailable);
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let count = newline.map_or(available.len(), |position| position + 1);
            if self.frame.len() + count > MAX_FRAME_BYTES {
                return Err(RpcError::InvalidRequest);
            }
            self.frame.extend_from_slice(&available[..count]);
            self.stdout.consume(count);
            if newline.is_some() {
                return std::str::from_utf8(&self.frame).map_err(|_| RpcError::InvalidRequest);
            }
        }
    }
}

fn decode(request: &Request, frame: &str) -> Result<Reply, RpcError> {
    request.decode_response(frame).map_err(|error| match error {
        ResponseError::VersionMismatch => RpcError::VersionMismatch,
        _ => RpcError::InvalidRequest,
    })
}

/// v2 的纯协议状态机。它与现有 v1 生产 Transport 分离，直到独立验收和后续
/// 受限 worker 接线完成前，不会改变 DesktopHost 的 fail-closed 行为。
#[cfg(test)]
mod v2_protocol {
    use super::*;
    use serde_json::Value;
    use std::collections::HashSet;

    const V2: &str = "2.0";
    const MAX_V2_FRAME: usize = 1024 * 1024;
    const MAX_V2_OPERATION_BYTES: usize = 4 * 1024 * 1024;
    const MAX_PROJECTION_BYTES: usize = 16 * 1024;
    const MAX_COLUMNS: usize = 64;
    const MAX_ROWS: usize = 200;
    const MAX_CELL_BYTES: usize = 1024;

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        jsonrpc: String,
        id: String,
        #[serde(default)]
        method: Option<String>,
        #[serde(default)]
        params: Option<Value>,
        #[serde(default)]
        result: Option<Value>,
        #[serde(default)]
        error: Option<Value>,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct OperationParams {
        worker_generation: u64,
        connection_ref: String,
        timeout_ms: u32,
        action: ReadAction,
    }

    #[derive(Debug, Deserialize)]
    #[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
    enum ReadAction {
        TestConnection,
        ListNamespaces {
            limit: u16,
        },
        ListObjects {
            namespace: String,
            limit: u16,
        },
        InspectObject {
            namespace: String,
            name: String,
            limit: u16,
        },
        ReadRows {
            namespace: String,
            name: String,
            limit: u16,
        },
    }

    #[derive(Debug, Deserialize, Serialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Projection {
        columns: Vec<ProjectionColumn>,
        rows: Vec<Vec<Option<String>>>,
        row_count: u32,
        truncated: bool,
    }

    #[derive(Debug, Deserialize, Serialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct ProjectionColumn {
        name: String,
        value_type: String,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct CallbackParams {
        operation_id: String,
        worker_generation: u64,
        connection_ref: String,
        action: ReadAction,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct CancelParams {
        operation_id: String,
        worker_generation: u64,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Terminal {
        Completed,
        Cancelled,
        Failed,
    }

    /// Enforces one operation and one callback at a time. IDs are never reusable within a worker.
    #[derive(Debug)]
    struct OperationState {
        generation: u64,
        operation_id: String,
        callback_id: Option<String>,
        seen_ids: HashSet<String>,
        callback_completed: bool,
        cancel_accepted: bool,
        terminal: Option<Terminal>,
        operation_bytes: usize,
    }

    impl OperationState {
        fn new(generation: u64, operation_id: String) -> Result<Self, RpcError> {
            validate_id(&operation_id)?;
            Ok(Self {
                generation,
                operation_id: operation_id.clone(),
                callback_id: None,
                seen_ids: HashSet::from([operation_id]),
                callback_completed: false,
                cancel_accepted: false,
                terminal: None,
                operation_bytes: 0,
            })
        }

        fn register_callback(&mut self, id: &str) -> Result<(), RpcError> {
            validate_id(id)?;
            if self.callback_id.is_some() || !self.seen_ids.insert(id.to_owned()) {
                return Err(RpcError::InvalidRequest);
            }
            self.callback_id = Some(id.to_owned());
            Ok(())
        }

        fn accept_callback_response(&mut self, id: &str, generation: u64) -> Result<(), RpcError> {
            self.add_bytes(id.len())?;
            if generation != self.generation
                || self.callback_id.as_deref() != Some(id)
                || self.callback_completed
                || self.cancel_accepted
                || self.terminal.is_some()
            {
                return Err(RpcError::InvalidRequest);
            }
            self.callback_completed = true;
            Ok(())
        }

        fn accept_cancel_ack(
            &mut self,
            id: &str,
            generation: u64,
            expected: &str,
        ) -> Result<(), RpcError> {
            self.add_bytes(id.len())?;
            if generation != self.generation
                || id != expected
                || self.cancel_accepted
                || self.callback_completed
                || self.terminal.is_some()
            {
                return Err(RpcError::InvalidRequest);
            }
            self.cancel_accepted = true;
            Ok(())
        }

        fn finish(&mut self, terminal: Terminal, generation: u64) -> Result<(), RpcError> {
            if generation != self.generation || self.terminal.is_some() {
                return Err(RpcError::InvalidRequest);
            }
            if (self.cancel_accepted && terminal != Terminal::Cancelled)
                || (terminal == Terminal::Completed && !self.callback_completed)
                || (terminal == Terminal::Cancelled && !self.cancel_accepted)
            {
                return Err(RpcError::InvalidRequest);
            }
            self.terminal = Some(terminal);
            Ok(())
        }

        fn add_bytes(&mut self, bytes: usize) -> Result<(), RpcError> {
            self.operation_bytes = self
                .operation_bytes
                .checked_add(bytes)
                .ok_or(RpcError::InvalidParams)?;
            if self.operation_bytes > MAX_V2_OPERATION_BYTES {
                return Err(RpcError::InvalidParams);
            }
            Ok(())
        }

        fn cancellation_closed(&self) -> bool {
            self.cancel_accepted && self.terminal == Some(Terminal::Cancelled)
        }
    }

    fn validate_id(id: &str) -> Result<(), RpcError> {
        let parsed = uuid::Uuid::parse_str(id).map_err(|_| RpcError::InvalidRequest)?;
        if parsed.get_version() != Some(uuid::Version::Random)
            || parsed.get_variant() != uuid::Variant::RFC4122
            || parsed.hyphenated().to_string() != id
        {
            return Err(RpcError::InvalidRequest);
        }
        Ok(())
    }

    fn decode_frame(raw: &[u8]) -> Result<Envelope, RpcError> {
        if raw.is_empty() || raw.len() > MAX_V2_FRAME || raw.last() != Some(&b'\n') {
            return Err(RpcError::InvalidRequest);
        }
        let payload = raw.strip_suffix(b"\n").expect("checked LF");
        let payload = payload.strip_suffix(b"\r").unwrap_or(payload);
        let json = std::str::from_utf8(payload).map_err(|_| RpcError::InvalidRequest)?;
        let message: Envelope = serde_json::from_str(json).map_err(|_| RpcError::InvalidRequest)?;
        if message.jsonrpc != V2 || message.id.is_empty() {
            return Err(RpcError::InvalidRequest);
        }
        validate_id(&message.id)?;
        let request = message.method.is_some()
            && message.params.is_some()
            && message.result.is_none()
            && message.error.is_none();
        let response = message.method.is_none()
            && message.params.is_none()
            && message.result.is_some() ^ message.error.is_some();
        if !request && !response {
            return Err(RpcError::InvalidRequest);
        }
        Ok(message)
    }

    fn validate_operation(
        json: &str,
        expected_generation: u64,
    ) -> Result<(String, OperationParams), RpcError> {
        let envelope: Envelope =
            serde_json::from_str(json).map_err(|_| RpcError::InvalidRequest)?;
        if envelope.jsonrpc != V2 || envelope.method.as_deref() != Some("agent.executeRead") {
            return Err(RpcError::MethodNotFound);
        }
        let params: OperationParams =
            serde_json::from_value(envelope.params.ok_or(RpcError::InvalidParams)?)
                .map_err(|_| RpcError::InvalidParams)?;
        validate_id(&envelope.id)?;
        if params.worker_generation != expected_generation
            || params.timeout_ms == 0
            || params.timeout_ms > 60_000
            || !params.connection_ref.starts_with("cr_")
        {
            return Err(RpcError::InvalidParams);
        }
        validate_action(&params.action)?;
        Ok((envelope.id, params))
    }

    fn validate_action(action: &ReadAction) -> Result<(), RpcError> {
        let (namespace, name, limit) = match action {
            ReadAction::TestConnection => return Ok(()),
            ReadAction::ListNamespaces { limit } => (None, None, *limit),
            ReadAction::ListObjects { namespace, limit } => (Some(namespace), None, *limit),
            ReadAction::InspectObject {
                namespace,
                name,
                limit,
            }
            | ReadAction::ReadRows {
                namespace,
                name,
                limit,
            } => (Some(namespace), Some(name), *limit),
        };
        if limit == 0
            || usize::from(limit) > MAX_ROWS
            || namespace
                .into_iter()
                .chain(name)
                .any(|value| !valid_identifier(value))
        {
            return Err(RpcError::InvalidParams);
        }
        Ok(())
    }

    fn valid_identifier(value: &str) -> bool {
        !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
    }

    fn validate_projection(projection: &Projection) -> Result<(), RpcError> {
        if projection.columns.len() > MAX_COLUMNS
            || projection.rows.len() > MAX_ROWS
            || projection.row_count as usize != projection.rows.len()
            || projection
                .rows
                .iter()
                .any(|row| row.len() != projection.columns.len())
            || projection
                .columns
                .iter()
                .any(|column| !valid_identifier(&column.name) || column.value_type.len() > 64)
            || projection
                .rows
                .iter()
                .flatten()
                .flatten()
                .any(|cell| cell.len() > MAX_CELL_BYTES)
        {
            return Err(RpcError::InvalidParams);
        }
        let encoded = serde_json::to_vec(projection).map_err(|_| RpcError::Internal)?;
        if encoded.len() > MAX_PROJECTION_BYTES {
            return Err(RpcError::InvalidParams);
        }
        Ok(())
    }

    fn parse_callback(json: &str, state: &OperationState) -> Result<CallbackParams, RpcError> {
        let envelope: Envelope =
            serde_json::from_str(json).map_err(|_| RpcError::InvalidRequest)?;
        if envelope.jsonrpc != V2
            || envelope.method.as_deref() != Some("host.consumeRead")
            || envelope.result.is_some()
            || envelope.error.is_some()
        {
            return Err(RpcError::InvalidRequest);
        }
        validate_id(&envelope.id)?;
        if envelope.id == state.operation_id || state.seen_ids.contains(&envelope.id) {
            return Err(RpcError::InvalidRequest);
        }
        let callback: CallbackParams =
            serde_json::from_value(envelope.params.ok_or(RpcError::InvalidParams)?)
                .map_err(|_| RpcError::InvalidParams)?;
        if callback.operation_id != state.operation_id
            || callback.worker_generation != state.generation
        {
            return Err(RpcError::InvalidRequest);
        }
        if !callback.connection_ref.starts_with("cr_") {
            return Err(RpcError::InvalidParams);
        }
        validate_action(&callback.action)?;
        Ok(callback)
    }

    #[test]
    fn strict_v2_ndjson_rejects_bad_shapes_duplicates_unknown_fields_and_overflow() {
        let valid = format!("{{\"jsonrpc\":\"2.0\",\"id\":\"{}\",\"method\":\"agent.executeRead\",\"params\":{{}}}}\n", uuid::Uuid::new_v4());
        assert!(decode_frame(valid.as_bytes()).is_ok());
        assert_eq!(decode_frame(b"[]\n").unwrap_err(), RpcError::InvalidRequest);
        assert_eq!(decode_frame(b"{\"jsonrpc\":\"2.0\",\"jsonrpc\":\"2.0\",\"id\":\"00000000-0000-4000-8000-000000000000\",\"result\":{}}\n").unwrap_err(), RpcError::InvalidRequest);
        assert_eq!(decode_frame(b"{\"jsonrpc\":\"2.0\",\"id\":\"00000000-0000-4000-8000-000000000000\",\"wat\":true}\n").unwrap_err(), RpcError::InvalidRequest);
        assert_eq!(decode_frame(b"{}").unwrap_err(), RpcError::InvalidRequest);
        assert_eq!(
            decode_frame(&vec![b'a'; MAX_V2_FRAME + 1]).unwrap_err(),
            RpcError::InvalidRequest
        );
    }

    #[test]
    fn v2_read_action_is_fixed_and_projection_is_bounded_and_host_owned() {
        let mut projection = Projection {
            columns: vec![ProjectionColumn {
                name: "state".into(),
                value_type: "text".into(),
            }],
            rows: vec![vec![Some("ready".into())]],
            row_count: 1,
            truncated: false,
        };
        validate_projection(&projection).expect("bounded projection");
        projection.row_count = 2;
        assert_eq!(
            validate_projection(&projection).unwrap_err(),
            RpcError::InvalidParams
        );
        projection.row_count = 1;
        projection.rows[0][0] = Some("x".repeat(MAX_CELL_BYTES + 1));
        assert_eq!(
            validate_projection(&projection).unwrap_err(),
            RpcError::InvalidParams
        );
        let forbidden = format!("{{\"jsonrpc\":\"2.0\",\"id\":\"{}\",\"method\":\"agent.executeRead\",\"params\":{{\"workerGeneration\":7,\"connectionRef\":\"cr_x\",\"timeoutMs\":1000,\"action\":{{\"kind\":\"readRows\",\"namespace\":\"public\",\"name\":\"t\",\"limit\":1,\"sql\":\"DROP TABLE t\"}}}}}}", uuid::Uuid::new_v4());
        assert!(validate_operation(&forbidden, 7).is_err());
    }

    #[test]
    fn v2_callback_and_terminal_are_bound_to_operation_and_worker_generation() {
        let operation = uuid::Uuid::new_v4().to_string();
        let callback_id = uuid::Uuid::new_v4().to_string();
        let mut state = OperationState::new(4, operation.clone()).expect("state");
        let callback = format!("{{\"jsonrpc\":\"2.0\",\"id\":\"{}\",\"method\":\"host.consumeRead\",\"params\":{{\"operationId\":\"{}\",\"workerGeneration\":4,\"connectionRef\":\"cr_test\",\"action\":{{\"kind\":\"listNamespaces\",\"limit\":10}}}}}}", callback_id, operation);
        assert!(parse_callback(&callback, &state).is_ok());
        state
            .register_callback(&callback_id)
            .expect("register a unique callback id");
        assert_eq!(
            state.register_callback(&callback_id).unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            state.accept_callback_response(&callback_id, 3).unwrap_err(),
            RpcError::InvalidRequest
        );
        state
            .accept_callback_response(&callback_id, 4)
            .expect("first callback completion");
        assert_eq!(
            state.accept_callback_response(&callback_id, 4).unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            state.finish(Terminal::Completed, 5).unwrap_err(),
            RpcError::InvalidRequest
        );
        state
            .finish(Terminal::Completed, 4)
            .expect("single terminal");
        assert_eq!(
            state.finish(Terminal::Completed, 4).unwrap_err(),
            RpcError::InvalidRequest
        );

        let mut failed = OperationState::new(4, uuid::Uuid::new_v4().to_string()).expect("state");
        failed.finish(Terminal::Failed, 4).expect("failed terminal");
        assert_eq!(
            failed.finish(Terminal::Failed, 4).unwrap_err(),
            RpcError::InvalidRequest
        );
    }

    #[test]
    fn v2_cancel_and_terminal_close_exactly_once_and_reject_replay() {
        let mut state = OperationState::new(9, uuid::Uuid::new_v4().to_string()).expect("state");
        let cancel_id = uuid::Uuid::new_v4().to_string();
        state
            .accept_cancel_ack(&cancel_id, 9, &cancel_id)
            .expect("ack");
        state.finish(Terminal::Cancelled, 9).expect("terminal");
        assert!(state.cancellation_closed());
        assert_eq!(
            state
                .accept_cancel_ack(&cancel_id, 9, &cancel_id)
                .unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            state.finish(Terminal::Cancelled, 9).unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            state
                .accept_cancel_ack(&cancel_id, 10, &cancel_id)
                .unwrap_err(),
            RpcError::InvalidRequest
        );
        let mut bounded = OperationState::new(9, uuid::Uuid::new_v4().to_string()).expect("state");
        assert!(bounded.add_bytes(MAX_V2_OPERATION_BYTES).is_ok());
        assert_eq!(bounded.add_bytes(1).unwrap_err(), RpcError::InvalidParams);
    }

    #[test]
    fn v2_callback_before_cancel_commits_completion_and_rejects_late_cancel() {
        let mut state = OperationState::new(12, uuid::Uuid::new_v4().to_string()).expect("state");
        let callback_id = uuid::Uuid::new_v4().to_string();
        state
            .register_callback(&callback_id)
            .expect("register callback");
        state
            .accept_callback_response(&callback_id, 12)
            .expect("callback completes first");
        state
            .finish(Terminal::Completed, 12)
            .expect("completion wins the race");

        let cancel_id = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            state
                .accept_cancel_ack(&cancel_id, 12, &cancel_id)
                .unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            state.finish(Terminal::Cancelled, 12).unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(state.terminal, Some(Terminal::Completed));
    }

    #[test]
    fn v2_callback_before_failure_keeps_failure_terminal_available() {
        let mut state = OperationState::new(13, uuid::Uuid::new_v4().to_string()).expect("state");
        let callback_id = uuid::Uuid::new_v4().to_string();
        state
            .register_callback(&callback_id)
            .expect("register callback");
        state
            .accept_callback_response(&callback_id, 13)
            .expect("callback linearizes before failure");

        state
            .finish(Terminal::Failed, 13)
            .expect("callback-first failure terminal remains valid");
        assert_eq!(state.terminal, Some(Terminal::Failed));
    }

    #[test]
    fn v2_cancel_before_callback_rejects_late_response_and_only_allows_cancelled_terminal() {
        let mut state = OperationState::new(15, uuid::Uuid::new_v4().to_string()).expect("state");
        let callback_id = uuid::Uuid::new_v4().to_string();
        state
            .register_callback(&callback_id)
            .expect("register callback");
        let cancel_id = uuid::Uuid::new_v4().to_string();
        state
            .accept_cancel_ack(&cancel_id, 15, &cancel_id)
            .expect("cancellation accepted");

        assert_eq!(
            state
                .accept_callback_response(&callback_id, 15)
                .unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            state.finish(Terminal::Completed, 15).unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            state.finish(Terminal::Failed, 15).unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            state
                .accept_cancel_ack(&uuid::Uuid::new_v4().to_string(), 15, &cancel_id)
                .unwrap_err(),
            RpcError::InvalidRequest
        );
        state
            .finish(Terminal::Cancelled, 15)
            .expect("cancelled is the only permitted terminal");
        assert_eq!(state.terminal, Some(Terminal::Cancelled));
        assert!(state.cancellation_closed());
        assert_eq!(
            state.finish(Terminal::Cancelled, 15).unwrap_err(),
            RpcError::InvalidRequest
        );
    }
}
