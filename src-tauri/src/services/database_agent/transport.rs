use serde::Deserialize;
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
