//! Windows 安装包中的协议候选。构建与桌面主程序分离，只链接协议所需依赖。

use std::{
    collections::BTreeSet,
    env,
    io::{self, BufRead, Read, Write},
    ops::ControlFlow,
    process::ExitCode,
};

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
    Call, CancelOutcome, CancelResult, Capabilities, ConnectionRef, Failure, Identifier,
    NegotiateParams, PageParams, Request, RequestId, RpcError, Success, UncorrelatedError,
};

const MAX_FRAME_BYTES: usize = 4 * 1024;
const MAX_CONSUMED_REFS: usize = 4096;

#[derive(Default)]
struct Session {
    negotiated: bool,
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
        let count = input
            .by_ref()
            .take(MAX_FRAME_BYTES as u64)
            .read_until(b'\n', &mut frame)?;
        if count == 0 {
            return Ok(());
        }
        // 丢失帧边界后结束会话，防止把超长帧的剩余内容当成下一条请求。
        if frame.last() != Some(&b'\n') {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let request = match std::str::from_utf8(&frame) {
            Ok(json) => Request::decode(json),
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
