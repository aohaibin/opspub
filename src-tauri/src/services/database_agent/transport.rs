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
pub(super) mod v2_protocol {
    use super::*;
    use serde_json::{json, Value};
    use std::collections::HashSet;
    use std::{future::Future, pin::Pin, time::Duration};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
    use tokio_util::sync::CancellationToken;

    pub(in crate::services::database_agent) const V2: &str = "2.0";
    const MAX_V2_FRAME: usize = 1024 * 1024;
    const MAX_V2_OPERATION_BYTES: usize = 4 * 1024 * 1024;
    const MAX_PROJECTION_BYTES: usize = 16 * 1024;
    const MAX_COLUMNS: usize = 64;
    const MAX_ROWS: usize = 200;
    const MAX_CELL_BYTES: usize = 1024;

    #[derive(Debug, Serialize, Deserialize)]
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

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
    pub(super) enum ReadAction {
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

    #[derive(Debug, Clone, Deserialize, Serialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub(super) struct Projection {
        pub(super) columns: Vec<ProjectionColumn>,
        pub(super) rows: Vec<Vec<Option<String>>>,
        pub(super) row_count: u32,
        pub(super) truncated: bool,
    }

    #[derive(Debug, Clone, Deserialize, Serialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub(super) struct ProjectionColumn {
        pub(super) name: String,
        pub(super) value_type: String,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub(super) struct CallbackParams {
        pub(super) operation_id: String,
        pub(super) worker_generation: u64,
        pub(super) connection_ref: String,
        pub(super) action: ReadAction,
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

    type CallbackFuture = Pin<Box<dyn Future<Output = Result<Projection, RpcError>> + Send>>;

    /// Sustained host-side v2 transport over an injected asynchronous byte stream.
    /// This type is intentionally not wired into DesktopHost in this batch.
    pub(super) struct HostTransport<R, W> {
        reader: FrameReader<R>,
        writer: W,
        generation: u64,
        negotiated: bool,
        poisoned: bool,
        session_ids: HashSet<String>,
    }

    impl<R, W> HostTransport<R, W>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        pub(super) fn new(reader: R, writer: W, generation: u64) -> Self {
            Self {
                reader: FrameReader::new(reader),
                writer,
                generation,
                negotiated: false,
                poisoned: false,
                session_ids: HashSet::new(),
            }
        }

        pub(super) async fn negotiate(&mut self, deadline: Instant) -> Result<(), RpcError> {
            if self.poisoned {
                return Err(RpcError::AgentUnavailable);
            }
            if self.negotiated {
                return Err(RpcError::InvalidRequest);
            }
            self.poisoned = true;
            let result = self.negotiate_inner(deadline).await;
            if result.is_ok() {
                self.poisoned = false;
            }
            result
        }

        async fn negotiate_inner(&mut self, deadline: Instant) -> Result<(), RpcError> {
            let id = fresh_id(&mut self.session_ids)?;
            self.write_value(
                &json!({
                    "jsonrpc": V2,
                    "id": id,
                    "method": "agent.negotiate",
                    "params": {"supportedVersions": [V2]}
                }),
                deadline,
                None,
            )
            .await?;
            let response = self.read_response(&id, deadline, None).await?;
            let result = response
                .result
                .ok_or_else(|| response_error(response.error))?;
            let versions = result
                .get("supportedVersions")
                .and_then(Value::as_array)
                .ok_or(RpcError::InvalidRequest)?;
            if !versions.iter().any(|value| value.as_str() == Some(V2)) {
                return Err(RpcError::VersionMismatch);
            }
            self.negotiated = true;
            Ok(())
        }

        pub(super) async fn execute_read<F>(
            &mut self,
            connection_ref: String,
            action: Value,
            timeout_ms: u32,
            cancellation: CancellationToken,
            mut host_callback: F,
        ) -> Result<Projection, RpcError>
        where
            F: FnMut(CallbackParams) -> CallbackFuture,
        {
            if self.poisoned {
                return Err(RpcError::AgentUnavailable);
            }
            if !self.negotiated || timeout_ms == 0 || timeout_ms > 60_000 {
                return Err(RpcError::InvalidParams);
            }
            let action: ReadAction =
                serde_json::from_value(action).map_err(|_| RpcError::InvalidParams)?;
            validate_action(&action)?;
            if !connection_ref.starts_with("cr_") || connection_ref.len() > 64 {
                return Err(RpcError::InvalidParams);
            }
            let operation_id = fresh_id(&mut self.session_ids)?;
            let mut state = OperationState::new(self.generation, operation_id.clone())?;
            let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
            let action_value = serde_json::to_value(&action).map_err(|_| RpcError::Internal)?;
            let execute = json!({
                "jsonrpc": V2,
                "id": operation_id,
                "method": "agent.executeRead",
                "params": {
                    "workerGeneration": self.generation,
                    "connectionRef": connection_ref,
                    "timeoutMs": timeout_ms,
                    "action": action_value
                }
            });
            self.poisoned = true;
            self.write_value(&execute, deadline, Some(&mut state))
                .await?;

            let mut cancel_id: Option<String> = None;
            let mut cancel_ack: Option<String> = None;
            let mut cancel_deadline = None;
            let mut interrupt_reason = None;
            let mut terminal: Option<Terminal> = None;
            let mut projection = None;
            loop {
                let frame = if let Some(grace_deadline) = cancel_deadline {
                    tokio::time::timeout_at(grace_deadline, self.reader.read_frame())
                        .await
                        .map_err(|_| RpcError::AgentUnavailable)??
                } else {
                    tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => {
                            interrupt_reason = Some(RpcError::Cancelled);
                            let (id, grace) = self.send_cancel(&operation_id, &mut state).await?;
                            cancel_id = Some(id);
                            cancel_deadline = Some(grace);
                            continue;
                        }
                        _ = tokio::time::sleep_until(deadline) => {
                            interrupt_reason = Some(RpcError::OperationTimeout);
                            let (id, grace) = self.send_cancel(&operation_id, &mut state).await?;
                            cancel_id = Some(id);
                            cancel_deadline = Some(grace);
                            continue;
                        }
                        frame = self.reader.read_frame() => frame?,
                    }
                };
                state.add_bytes(frame.len())?;
                if let Some(cancel_request_id) = cancel_id.as_ref() {
                    let message = decode_frame(&frame)?;
                    if message.method.is_some() {
                        // A terminal closes worker callback authority. Keep the
                        // transport poisoned if a callback arrives while its
                        // cancellation acknowledgement is still outstanding.
                        if terminal.is_some() {
                            return Err(RpcError::InvalidRequest);
                        }
                        self.handle_callback(
                            message,
                            &operation_id,
                            &connection_ref,
                            &action,
                            &mut state,
                            &cancellation,
                            cancel_deadline.unwrap_or(deadline),
                            &mut host_callback,
                            Some(RpcError::Cancelled),
                        )
                        .await?;
                        continue;
                    }
                    if message.id == *cancel_request_id {
                        if cancel_ack.is_some() {
                            return Err(RpcError::InvalidRequest);
                        }
                        let result = message
                            .result
                            .ok_or_else(|| response_error(message.error))?;
                        let outcome = result
                            .get("outcome")
                            .and_then(Value::as_str)
                            .ok_or(RpcError::InvalidRequest)?;
                        if !matches!(outcome, "accepted" | "notPending") {
                            return Err(RpcError::InvalidRequest);
                        }
                        if outcome == "accepted" {
                            state.accept_cancel_ack(
                                cancel_request_id,
                                self.generation,
                                cancel_request_id,
                            )?;
                        }
                        cancel_ack = Some(outcome.to_owned());
                        if let Some(terminal) = terminal {
                            let result = finish_result(
                                &mut state,
                                self.generation,
                                Some(terminal),
                                projection,
                            );
                            let result = match (outcome, result, interrupt_reason) {
                                (
                                    "accepted",
                                    Err(RpcError::Cancelled),
                                    Some(RpcError::OperationTimeout),
                                ) => Err(RpcError::OperationTimeout),
                                ("accepted", Err(RpcError::Cancelled), _) => {
                                    Err(RpcError::Cancelled)
                                }
                                (_, result, _) => result,
                            };
                            if state.terminal.is_some() && cancel_ack.is_some() {
                                self.poisoned = false;
                            }
                            return result;
                        }
                        continue;
                    }
                    if message.id == operation_id {
                        if terminal.is_some() {
                            return Err(RpcError::InvalidRequest);
                        }
                        terminal = Some(parse_terminal(message, self.generation, &state, true)?);
                    } else {
                        return Err(RpcError::InvalidRequest);
                    }
                    if cancel_ack.is_some() {
                        let outcome = cancel_ack.as_deref().unwrap_or_default();
                        let result =
                            finish_result(&mut state, self.generation, terminal, projection);
                        let result = match (outcome, result, interrupt_reason) {
                            (
                                "accepted",
                                Err(RpcError::Cancelled),
                                Some(RpcError::OperationTimeout),
                            ) => Err(RpcError::OperationTimeout),
                            ("accepted", Err(RpcError::Cancelled), _) => Err(RpcError::Cancelled),
                            (_, result, _) => result,
                        };
                        if state.terminal.is_some() && cancel_ack.is_some() {
                            self.poisoned = false;
                        }
                        return result;
                    }
                    continue;
                }

                let message = decode_frame(&frame)?;
                if message.method.is_some() {
                    let handled = self
                        .handle_callback(
                            message,
                            &operation_id,
                            &connection_ref,
                            &action,
                            &mut state,
                            &cancellation,
                            deadline,
                            &mut host_callback,
                            None,
                        )
                        .await;
                    match handled {
                        Ok((Some(value), None)) => projection = Some(value),
                        Ok((None, None)) => return Err(RpcError::InvalidRequest),
                        Ok((
                            None,
                            Some(reason @ (RpcError::Cancelled | RpcError::OperationTimeout)),
                        )) => {
                            interrupt_reason = Some(reason);
                            let (id, grace) = self.send_cancel(&operation_id, &mut state).await?;
                            cancel_id = Some(id);
                            cancel_deadline = Some(grace);
                            continue;
                        }
                        Ok((_, Some(reason))) => return Err(reason),
                        Err(reason) => return Err(reason),
                    }
                    continue;
                }
                if message.id != operation_id || terminal.is_some() {
                    return Err(RpcError::InvalidRequest);
                }
                terminal = Some(parse_terminal(message, self.generation, &state, false)?);
                let result = finish_result(&mut state, self.generation, terminal, projection);
                if result.is_ok() {
                    self.poisoned = false;
                }
                return result;
            }
        }

        async fn handle_callback<F>(
            &mut self,
            message: Envelope,
            operation_id: &str,
            connection_ref: &str,
            expected_action: &ReadAction,
            state: &mut OperationState,
            cancellation: &CancellationToken,
            deadline: Instant,
            host_callback: &mut F,
            forced_error: Option<RpcError>,
        ) -> Result<(Option<Projection>, Option<RpcError>), RpcError>
        where
            F: FnMut(CallbackParams) -> CallbackFuture,
        {
            let callback_id = message.id.clone();
            let raw = serde_json::to_string(&message).map_err(|_| RpcError::Internal)?;
            let callback = parse_callback(&raw, state)?;
            if callback.operation_id != operation_id
                || callback.worker_generation != self.generation
                || callback.connection_ref != connection_ref
                || callback.action != *expected_action
            {
                return Err(RpcError::InvalidRequest);
            }
            if !self.session_ids.insert(callback_id.clone()) {
                return Err(RpcError::InvalidRequest);
            }
            state.register_callback(&callback_id)?;
            let result = if let Some(error) = forced_error {
                Err(error)
            } else {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => Err(RpcError::Cancelled),
                    _ = tokio::time::sleep_until(deadline) => Err(RpcError::OperationTimeout),
                    value = host_callback(callback) => value,
                }
            };
            let (response, projection, callback_error) = match result {
                Ok(projection) => {
                    validate_projection(&projection)?;
                    state.accept_callback_response(&callback_id, self.generation)?;
                    (
                        json!({"jsonrpc":V2,"id":callback_id,"result":projection}),
                        Some(projection),
                        None,
                    )
                }
                Err(error) => {
                    if !matches!(error, RpcError::Cancelled | RpcError::OperationTimeout)
                        && !state.cancel_accepted
                    {
                        state.accept_callback_response(&callback_id, self.generation)?;
                    }
                    (
                        json!({"jsonrpc":V2,"id":callback_id,"error":wire_error(error)}),
                        None,
                        Some(error),
                    )
                }
            };
            let response_deadline = if matches!(
                callback_error.as_ref(),
                Some(RpcError::Cancelled | RpcError::OperationTimeout)
            ) {
                Instant::now() + super::CANCEL_GRACE
            } else {
                deadline
            };
            self.write_value(&response, response_deadline, Some(state))
                .await?;
            Ok((projection, callback_error))
        }

        async fn send_cancel(
            &mut self,
            operation_id: &str,
            state: &mut OperationState,
        ) -> Result<(String, Instant), RpcError> {
            let cancel_id = fresh_id(&mut self.session_ids)?;
            let cancel = json!({
                "jsonrpc": V2,
                "id": cancel_id,
                "method": "agent.cancel",
                "params": {"operationId": operation_id, "workerGeneration": self.generation}
            });
            let deadline = Instant::now() + super::CANCEL_GRACE;
            self.write_value(&cancel, deadline, Some(state)).await?;
            Ok((cancel_id, deadline))
        }

        async fn write_value(
            &mut self,
            value: &Value,
            deadline: Instant,
            state: Option<&mut OperationState>,
        ) -> Result<(), RpcError> {
            let mut frame = serde_json::to_vec(value).map_err(|_| RpcError::Internal)?;
            frame.push(b'\n');
            if frame.len() > MAX_V2_FRAME {
                return Err(RpcError::InvalidParams);
            }
            if let Some(state) = state {
                state.add_bytes(frame.len())?;
            }
            tokio::time::timeout_at(deadline, async {
                self.writer.write_all(&frame).await?;
                self.writer.flush().await
            })
            .await
            .map_err(|_| RpcError::OperationTimeout)?
            .map_err(|_| RpcError::AgentUnavailable)
        }

        async fn read_response(
            &mut self,
            expected_id: &str,
            deadline: Instant,
            state: Option<&mut OperationState>,
        ) -> Result<Envelope, RpcError> {
            let frame = tokio::time::timeout_at(deadline, self.reader.read_frame())
                .await
                .map_err(|_| RpcError::OperationTimeout)??;
            if let Some(state) = state {
                state.add_bytes(frame.len())?;
            }
            let message = decode_frame(&frame)?;
            if message.method.is_some() || message.id != expected_id {
                return Err(RpcError::InvalidRequest);
            }
            Ok(message)
        }
    }

    struct FrameReader<R> {
        inner: BufReader<R>,
        pending: Vec<u8>,
    }

    impl<R: AsyncRead + Unpin> FrameReader<R> {
        fn new(inner: R) -> Self {
            Self {
                inner: BufReader::new(inner),
                pending: Vec::new(),
            }
        }

        async fn read_frame(&mut self) -> Result<Vec<u8>, RpcError> {
            loop {
                let available = self
                    .inner
                    .fill_buf()
                    .await
                    .map_err(|_| RpcError::AgentUnavailable)?;
                if available.is_empty() {
                    return Err(if self.pending.is_empty() {
                        RpcError::AgentUnavailable
                    } else {
                        RpcError::InvalidRequest
                    });
                }
                let newline = available.iter().position(|byte| *byte == b'\n');
                let count = newline.map_or(available.len(), |index| index + 1);
                if self.pending.len().saturating_add(count) > MAX_V2_FRAME {
                    return Err(RpcError::InvalidRequest);
                }
                self.pending.extend_from_slice(&available[..count]);
                self.inner.consume(count);
                if newline.is_some() {
                    return Ok(std::mem::take(&mut self.pending));
                }
            }
        }
    }

    fn fresh_id(seen: &mut HashSet<String>) -> Result<String, RpcError> {
        for _ in 0..8 {
            let id = uuid::Uuid::new_v4().to_string();
            if seen.insert(id.clone()) {
                return Ok(id);
            }
        }
        Err(RpcError::Internal)
    }

    fn response_error(error: Option<Value>) -> RpcError {
        let code = error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(Value::as_i64);
        match code {
            Some(-32001) => RpcError::VersionMismatch,
            Some(-32002) => RpcError::NegotiationRequired,
            Some(-32003) => RpcError::Unsupported,
            Some(-32004) => RpcError::AuthRequired,
            Some(-32005) => RpcError::ConnectTimeout,
            Some(-32006) => RpcError::OperationTimeout,
            Some(-32007) => RpcError::Cancelled,
            Some(-32008) => RpcError::PolicyBlocked,
            Some(-32602) => RpcError::InvalidParams,
            _ => RpcError::RemoteFailure,
        }
    }

    fn wire_error(error: RpcError) -> Value {
        let code = match error {
            RpcError::Cancelled => -32007,
            RpcError::OperationTimeout => -32006,
            RpcError::PolicyBlocked => -32008,
            RpcError::InvalidParams => -32602,
            _ => -32603,
        };
        json!({"code":code,"message":"Host callback failed"})
    }

    fn parse_terminal(
        message: Envelope,
        generation: u64,
        state: &OperationState,
        cancellation_requested: bool,
    ) -> Result<Terminal, RpcError> {
        let result = message
            .result
            .ok_or_else(|| response_error(message.error))?;
        if result.get("workerGeneration").and_then(Value::as_u64) != Some(generation) {
            return Err(RpcError::InvalidRequest);
        }
        match result.get("status").and_then(Value::as_str) {
            Some("completed") if state.callback_completed => Ok(Terminal::Completed),
            Some("cancelled") if state.cancel_accepted || cancellation_requested => {
                Ok(Terminal::Cancelled)
            }
            Some("failed") => Ok(Terminal::Failed),
            _ => Err(RpcError::InvalidRequest),
        }
    }

    fn finish_result(
        state: &mut OperationState,
        generation: u64,
        terminal: Option<Terminal>,
        projection: Option<Projection>,
    ) -> Result<Projection, RpcError> {
        let terminal = terminal.ok_or(RpcError::InvalidRequest)?;
        state.finish(terminal, generation)?;
        match terminal {
            Terminal::Completed => projection.ok_or(RpcError::InvalidRequest),
            Terminal::Cancelled => Err(RpcError::Cancelled),
            Terminal::Failed => Err(RpcError::RemoteFailure),
        }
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

    fn test_projection() -> Projection {
        Projection {
            columns: vec![ProjectionColumn {
                name: "status".into(),
                value_type: "text".into(),
            }],
            rows: vec![vec![Some("ready".into())]],
            row_count: 1,
            truncated: false,
        }
    }

    async fn read_json_line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Value {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .await
            .expect("fixture receives a complete host frame");
        serde_json::from_str(&line).expect("host frame is JSON")
    }

    async fn write_json_line<W: AsyncWrite + Unpin>(writer: &mut W, value: Value) {
        let mut bytes = serde_json::to_vec(&value).expect("fixture JSON serializes");
        bytes.push(b'\n');
        writer
            .write_all(&bytes)
            .await
            .expect("fixture writes a complete frame");
    }

    #[tokio::test]
    async fn injected_duplex_transport_negotiates_and_routes_callback_by_operation_id() {
        let (host_stream, worker_stream) = tokio::io::duplex(64 * 1024);
        let (host_reader, host_writer) = tokio::io::split(host_stream);
        let (worker_reader, mut worker_writer) = tokio::io::split(worker_stream);
        let mut worker_reader = BufReader::new(worker_reader);
        let mut host = HostTransport::new(host_reader, host_writer, 23);

        let worker = tokio::spawn(async move {
            let negotiate = read_json_line(&mut worker_reader).await;
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc": V2,
                    "id": negotiate["id"],
                    "result": {"supportedVersions": [V2]}
                }),
            )
            .await;

            let execute = read_json_line(&mut worker_reader).await;
            let operation_id = execute["id"].as_str().expect("operation id");
            let callback_id = uuid::Uuid::new_v4().to_string();
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc": V2,
                    "id": callback_id,
                    "method": "host.consumeRead",
                    "params": {
                        "operationId": operation_id,
                        "workerGeneration": 23,
                        "connectionRef": "cr_fixture",
                        "action": {"kind": "testConnection"}
                    }
                }),
            )
            .await;

            let callback_response = read_json_line(&mut worker_reader).await;
            assert_eq!(callback_response["id"], callback_id);
            assert_eq!(callback_response["result"]["rowCount"], 1);
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc": V2,
                    "id": operation_id,
                    "result": {"workerGeneration": 23, "status": "completed"}
                }),
            )
            .await;
        });

        host.negotiate(Instant::now() + Duration::from_secs(2))
            .await
            .expect("v2 negotiation succeeds over injected duplex stream");
        let projection = host
            .execute_read(
                "cr_fixture".into(),
                json!({"kind": "testConnection"}),
                2_000,
                CancellationToken::new(),
                |_| Box::pin(async { Ok(test_projection()) }),
            )
            .await
            .expect("callback and operation result are correlated");
        assert_eq!(projection.rows[0][0].as_deref(), Some("ready"));
        worker.await.expect("worker fixture completes");
    }

    #[tokio::test]
    async fn injected_duplex_transport_accepts_terminal_before_cancel_ack() {
        let (host_stream, worker_stream) = tokio::io::duplex(64 * 1024);
        let (host_reader, host_writer) = tokio::io::split(host_stream);
        let (worker_reader, mut worker_writer) = tokio::io::split(worker_stream);
        let mut worker_reader = BufReader::new(worker_reader);
        let mut host = HostTransport::new(host_reader, host_writer, 24);
        let cancellation = CancellationToken::new();
        let callback_cancellation = cancellation.clone();
        let (callback_sent_tx, callback_sent_rx) = tokio::sync::oneshot::channel();

        let worker = tokio::spawn(async move {
            let negotiate = read_json_line(&mut worker_reader).await;
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc": V2,
                    "id": negotiate["id"],
                    "result": {"supportedVersions": [V2]}
                }),
            )
            .await;
            let execute = read_json_line(&mut worker_reader).await;
            let operation_id = execute["id"].as_str().expect("operation id").to_owned();
            let callback_id = uuid::Uuid::new_v4().to_string();
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc": V2,
                    "id": callback_id,
                    "method": "host.consumeRead",
                    "params": {
                        "operationId": operation_id,
                        "workerGeneration": 24,
                        "connectionRef": "cr_fixture",
                        "action": {"kind": "testConnection"}
                    }
                }),
            )
            .await;
            let _ = callback_sent_tx.send(());
            let callback_response = read_json_line(&mut worker_reader).await;
            assert_eq!(callback_response["error"]["code"], -32007);
            let cancel = read_json_line(&mut worker_reader).await;
            assert_eq!(cancel["method"], "agent.cancel");
            let cancel_id = cancel["id"].as_str().expect("cancel id").to_owned();
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc": V2,
                    "id": operation_id,
                    "result": {"workerGeneration": 24, "status": "cancelled"}
                }),
            )
            .await;
            write_json_line(
                &mut worker_writer,
                json!({"jsonrpc":V2,"id":cancel_id,"result":{"outcome":"accepted"}}),
            )
            .await;
        });

        host.negotiate(Instant::now() + Duration::from_secs(2))
            .await
            .expect("v2 negotiation succeeds");
        let execution = host.execute_read(
            "cr_fixture".into(),
            json!({"kind": "testConnection"}),
            2_000,
            cancellation.clone(),
            move |_| {
                let token = callback_cancellation.clone();
                Box::pin(async move {
                    token.cancelled().await;
                    Err(RpcError::Cancelled)
                })
            },
        );
        tokio::pin!(execution);
        tokio::select! {
            biased;
            result = &mut execution => panic!("execution ended before callback fixture: {result:?}"),
            sent = callback_sent_rx => sent.expect("worker sent the callback"),
        }
        cancellation.cancel();
        let result = execution.await;
        assert_eq!(result.unwrap_err(), RpcError::Cancelled);
        worker.await.expect("worker fixture completes");
    }

    #[tokio::test]
    async fn late_callback_after_terminal_keeps_cancelled_transport_poisoned() {
        let (host_stream, worker_stream) = tokio::io::duplex(64 * 1024);
        let (host_reader, host_writer) = tokio::io::split(host_stream);
        let (worker_reader, mut worker_writer) = tokio::io::split(worker_stream);
        let mut worker_reader = BufReader::new(worker_reader);
        let mut host = HostTransport::new(host_reader, host_writer, 25);
        let cancellation = CancellationToken::new();
        let test_cancellation = cancellation.clone();
        let (execute_seen_tx, execute_seen_rx) = tokio::sync::oneshot::channel();

        let worker = tokio::spawn(async move {
            let negotiate = read_json_line(&mut worker_reader).await;
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc":V2,
                    "id":negotiate["id"],
                    "result":{"supportedVersions":[V2]}
                }),
            )
            .await;

            let execute = read_json_line(&mut worker_reader).await;
            let operation_id = execute["id"].as_str().expect("operation id").to_owned();
            let _ = execute_seen_tx.send(());
            let cancel = read_json_line(&mut worker_reader).await;
            assert_eq!(cancel["method"], "agent.cancel");
            let cancel_id = cancel["id"].as_str().expect("cancel id").to_owned();

            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc":V2,
                    "id":operation_id,
                    "result":{"workerGeneration":25,"status":"cancelled"}
                }),
            )
            .await;
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc":V2,
                    "id":uuid::Uuid::new_v4().to_string(),
                    "method":"host.consumeRead",
                    "params":{
                        "operationId":execute["id"],
                        "workerGeneration":25,
                        "connectionRef":"cr_fixture",
                        "action":{"kind":"testConnection"}
                    }
                }),
            )
            .await;
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc":V2,
                    "id":cancel_id,
                    "result":{"outcome":"accepted"}
                }),
            )
            .await;

            let mut next = [0_u8; 1];
            assert!(
                tokio::time::timeout(Duration::from_millis(50), worker_reader.read(&mut next))
                    .await
                    .is_err(),
                "host must not answer a callback after the terminal or write a later operation"
            );
        });

        host.negotiate(Instant::now() + Duration::from_secs(2))
            .await
            .expect("negotiation succeeds");
        let result = {
            let execution = host.execute_read(
                "cr_fixture".into(),
                json!({"kind":"testConnection"}),
                2_000,
                cancellation,
                |_| Box::pin(async { Ok(test_projection()) }),
            );
            tokio::pin!(execution);
            tokio::select! {
                biased;
                result = &mut execution => panic!("operation ended before cancellation: {result:?}"),
                seen = execute_seen_rx => seen.expect("worker observed operation request"),
            }
            test_cancellation.cancel();
            execution.await.unwrap_err()
        };

        assert_eq!(result, RpcError::InvalidRequest);
        assert!(host.poisoned, "late callback must keep transport poisoned");
        assert_eq!(
            host.execute_read(
                "cr_fixture".into(),
                json!({"kind":"testConnection"}),
                1_000,
                CancellationToken::new(),
                |_| Box::pin(async { Ok(test_projection()) }),
            )
            .await
            .unwrap_err(),
            RpcError::AgentUnavailable
        );
        worker.await.expect("worker fixture completes");
    }

    #[tokio::test]
    async fn cancellation_after_callback_response_is_sent_closes_cancel_handshake() {
        let (host_stream, worker_stream) = tokio::io::duplex(64 * 1024);
        let (host_reader, host_writer) = tokio::io::split(host_stream);
        let (worker_reader, mut worker_writer) = tokio::io::split(worker_stream);
        let mut worker_reader = BufReader::new(worker_reader);
        let mut host = HostTransport::new(host_reader, host_writer, 31);
        let cancellation = CancellationToken::new();
        let test_cancellation = cancellation.clone();
        let (callback_response_seen_tx, callback_response_seen_rx) =
            tokio::sync::oneshot::channel();

        let worker = tokio::spawn(async move {
            let negotiate = read_json_line(&mut worker_reader).await;
            write_json_line(
                &mut worker_writer,
                json!({"jsonrpc":V2,"id":negotiate["id"],"result":{"supportedVersions":[V2]}}),
            )
            .await;
            let execute = read_json_line(&mut worker_reader).await;
            let operation_id = execute["id"].as_str().expect("operation id").to_owned();
            let callback_id = uuid::Uuid::new_v4().to_string();
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc":V2,
                    "id":callback_id,
                    "method":"host.consumeRead",
                    "params":{
                        "operationId":operation_id,
                        "workerGeneration":31,
                        "connectionRef":"cr_fixture",
                        "action":{"kind":"testConnection"}
                    }
                }),
            )
            .await;
            let callback_response = read_json_line(&mut worker_reader).await;
            assert_eq!(callback_response["result"]["rowCount"], 1);
            let _ = callback_response_seen_tx.send(());
            let cancel = read_json_line(&mut worker_reader).await;
            assert_eq!(cancel["method"], "agent.cancel");
            let cancel_id = cancel["id"].as_str().expect("cancel id").to_owned();
            write_json_line(
                &mut worker_writer,
                json!({"jsonrpc":V2,"id":operation_id,"result":{"workerGeneration":31,"status":"cancelled"}}),
            )
            .await;
            write_json_line(
                &mut worker_writer,
                json!({"jsonrpc":V2,"id":cancel_id,"result":{"outcome":"accepted"}}),
            )
            .await;
        });

        host.negotiate(Instant::now() + Duration::from_secs(2))
            .await
            .expect("negotiation succeeds");
        let result = {
            let execution = host.execute_read(
                "cr_fixture".into(),
                json!({"kind":"testConnection"}),
                2_000,
                cancellation,
                |_| Box::pin(async { Ok(test_projection()) }),
            );
            tokio::pin!(execution);
            tokio::select! {
                biased;
                result = &mut execution => panic!("operation ended before cancellation: {result:?}"),
                seen = callback_response_seen_rx => seen.expect("worker observed callback response"),
            }
            test_cancellation.cancel();
            execution.await.unwrap_err()
        };
        assert_eq!(result, RpcError::Cancelled);
        assert!(
            !host.poisoned,
            "a fully closed cancel handshake is reusable"
        );
        worker.await.expect("worker fixture completes");
    }

    #[tokio::test]
    async fn operation_timeout_after_callback_response_sends_cancel_and_waits_for_terminal() {
        let (host_stream, worker_stream) = tokio::io::duplex(64 * 1024);
        let (host_reader, host_writer) = tokio::io::split(host_stream);
        let (worker_reader, mut worker_writer) = tokio::io::split(worker_stream);
        let mut worker_reader = BufReader::new(worker_reader);
        let mut host = HostTransport::new(host_reader, host_writer, 32);
        let (callback_response_seen_tx, callback_response_seen_rx) =
            tokio::sync::oneshot::channel();

        let worker = tokio::spawn(async move {
            let negotiate = read_json_line(&mut worker_reader).await;
            write_json_line(
                &mut worker_writer,
                json!({"jsonrpc":V2,"id":negotiate["id"],"result":{"supportedVersions":[V2]}}),
            )
            .await;
            let execute = read_json_line(&mut worker_reader).await;
            let operation_id = execute["id"].as_str().expect("operation id").to_owned();
            let callback_id = uuid::Uuid::new_v4().to_string();
            write_json_line(
                &mut worker_writer,
                json!({
                    "jsonrpc":V2,
                    "id":callback_id,
                    "method":"host.consumeRead",
                    "params":{
                        "operationId":operation_id,
                        "workerGeneration":32,
                        "connectionRef":"cr_fixture",
                        "action":{"kind":"testConnection"}
                    }
                }),
            )
            .await;
            let callback_response = read_json_line(&mut worker_reader).await;
            assert_eq!(callback_response["result"]["rowCount"], 1);
            let _ = callback_response_seen_tx.send(());
            let cancel = read_json_line(&mut worker_reader).await;
            assert_eq!(cancel["method"], "agent.cancel");
            let cancel_id = cancel["id"].as_str().expect("cancel id").to_owned();
            // Deliberately reverse ACK/terminal order to exercise the dispatcher.
            write_json_line(
                &mut worker_writer,
                json!({"jsonrpc":V2,"id":cancel_id,"result":{"outcome":"accepted"}}),
            )
            .await;
            write_json_line(
                &mut worker_writer,
                json!({"jsonrpc":V2,"id":operation_id,"result":{"workerGeneration":32,"status":"cancelled"}}),
            )
            .await;
        });

        host.negotiate(Instant::now() + Duration::from_secs(2))
            .await
            .expect("negotiation succeeds");
        let result = {
            let execution = host.execute_read(
                "cr_fixture".into(),
                json!({"kind":"testConnection"}),
                80,
                CancellationToken::new(),
                |_| Box::pin(async { Ok(test_projection()) }),
            );
            tokio::pin!(execution);
            tokio::select! {
                biased;
                result = &mut execution => panic!("operation ended before timeout: {result:?}"),
                seen = callback_response_seen_rx => seen.expect("worker observed callback response"),
            }
            execution.await.unwrap_err()
        };
        assert_eq!(result, RpcError::OperationTimeout);
        assert!(
            !host.poisoned,
            "timeout with an acknowledged cancellation and terminal is closed"
        );
        worker.await.expect("worker fixture completes");
    }

    #[tokio::test]
    async fn malformed_response_poisons_transport_and_reuse_is_rejected_before_write() {
        let (host_stream, worker_stream) = tokio::io::duplex(64 * 1024);
        let (host_reader, host_writer) = tokio::io::split(host_stream);
        let (worker_reader, mut worker_writer) = tokio::io::split(worker_stream);
        let mut worker_reader = BufReader::new(worker_reader);
        let mut host = HostTransport::new(host_reader, host_writer, 33);

        let worker = tokio::spawn(async move {
            let negotiate = read_json_line(&mut worker_reader).await;
            write_json_line(
                &mut worker_writer,
                json!({"jsonrpc":V2,"id":negotiate["id"],"result":{"supportedVersions":[V2]}}),
            )
            .await;
            let _first_operation = read_json_line(&mut worker_reader).await;
            worker_writer
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"bad\",\"result\":{}}\n")
                .await
                .expect("fixture writes malformed response");
            let mut next = [0_u8; 1];
            assert!(
                tokio::time::timeout(Duration::from_millis(50), worker_reader.read(&mut next))
                    .await
                    .is_err(),
                "poisoned transport must not send a second operation"
            );
        });

        host.negotiate(Instant::now() + Duration::from_secs(2))
            .await
            .expect("negotiation succeeds");
        assert_eq!(
            host.execute_read(
                "cr_fixture".into(),
                json!({"kind":"testConnection"}),
                1_000,
                CancellationToken::new(),
                |_| Box::pin(async { Ok(test_projection()) }),
            )
            .await
            .unwrap_err(),
            RpcError::InvalidRequest
        );
        assert_eq!(
            host.execute_read(
                "cr_fixture".into(),
                json!({"kind":"testConnection"}),
                1_000,
                CancellationToken::new(),
                |_| Box::pin(async { Ok(test_projection()) }),
            )
            .await
            .unwrap_err(),
            RpcError::AgentUnavailable
        );
        worker.await.expect("worker fixture completes");
    }

    struct PartialStallWriter {
        written_bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        wrote_partial: bool,
    }

    impl AsyncWrite for PartialStallWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buffer: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if !self.wrote_partial {
                self.wrote_partial = true;
                self.written_bytes
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return std::task::Poll::Ready(Ok(buffer.len().min(1)));
            }
            std::task::Poll::Pending
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn partial_write_timeout_poisons_transport_before_second_operation() {
        let (_peer, reader) = tokio::io::duplex(64);
        let written_bytes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let writer = PartialStallWriter {
            written_bytes: written_bytes.clone(),
            wrote_partial: false,
        };
        let mut host = HostTransport::new(reader, writer, 34);
        host.negotiated = true;

        assert_eq!(
            host.execute_read(
                "cr_fixture".into(),
                json!({"kind":"testConnection"}),
                40,
                CancellationToken::new(),
                |_| Box::pin(async { Ok(test_projection()) }),
            )
            .await
            .unwrap_err(),
            RpcError::OperationTimeout
        );
        let bytes_after_partial_write = written_bytes.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(bytes_after_partial_write, 1);
        assert_eq!(
            host.execute_read(
                "cr_fixture".into(),
                json!({"kind":"testConnection"}),
                1_000,
                CancellationToken::new(),
                |_| Box::pin(async { Ok(test_projection()) }),
            )
            .await
            .unwrap_err(),
            RpcError::AgentUnavailable
        );
        assert_eq!(
            written_bytes.load(std::sync::atomic::Ordering::SeqCst),
            bytes_after_partial_write,
            "second operation is rejected before touching the writer"
        );
    }

    #[tokio::test]
    async fn frame_reader_rejects_truncated_eof_and_oversized_frame() {
        let (mut writer, reader) = tokio::io::duplex(MAX_V2_FRAME + 8);
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\"")
            .await
            .expect("fixture writes partial frame");
        drop(writer);
        let mut frame_reader = FrameReader::new(reader);
        assert_eq!(
            frame_reader.read_frame().await.unwrap_err(),
            RpcError::InvalidRequest
        );

        let (mut writer, reader) = tokio::io::duplex(MAX_V2_FRAME + 8);
        writer
            .write_all(&vec![b'x'; MAX_V2_FRAME + 1])
            .await
            .expect("fixture writes oversized frame");
        let mut frame_reader = FrameReader::new(reader);
        assert_eq!(
            frame_reader.read_frame().await.unwrap_err(),
            RpcError::InvalidRequest
        );
    }
}
