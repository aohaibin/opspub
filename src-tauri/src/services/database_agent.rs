//! 可信本地数据库适配进程的宿主生命周期。每次启动使用独立的 stdio 会话。

use std::{ffi::OsString, fs, io, path::PathBuf, sync::Arc, time::Duration};
#[cfg(test)]
use std::{future::Future, process::Stdio};

use tempfile::TempDir;
use tokio::{
    process::Child,
    sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
    time::{timeout, Instant},
};
#[cfg(test)]
use tokio::{process::Command, time::sleep_until};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use crate::database_agent_protocol::Call;
use crate::database_agent_protocol::{Capability, Reply, Request, RpcError, PROTOCOL_VERSION};

pub(crate) mod desktop;
mod helper_install_manifest;
pub(crate) mod host_audit;
mod host_broker;
pub(crate) mod host_cancellation;
pub(crate) mod host_execution;
pub(crate) mod host_handoff;
pub(crate) mod host_policy;
// 合成配置、时钟和驱动不能作为已安装的桌面会话。
#[cfg(test)]
mod host_service;
mod transport;
#[cfg(test)]
use transport::new_request;
use transport::Transport;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_GRACE: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentStatus {
    Stopped,
    Starting,
    Ready(Vec<Capability>),
    Crashed(RpcError),
    CleanupPending,
}

/// 宿主关闭运行时前必须等待 `stop()` 成功。若清理失败，保留宿主对象并重试停止。
/// 析构仅请求后台停止，清理仍依赖运行时继续调度。
pub(crate) struct DatabaseAgent {
    executable: PathBuf,
    arguments: Vec<OsString>,
    session: Option<Session>,
}

struct Session {
    status: watch::Receiver<AgentStatus>,
    stop: CancellationToken,
    cleanup: SessionCleanup,
    work: mpsc::Sender<Work>,
    slot: Arc<Semaphore>,
}

enum SessionCleanup {
    Supervising(JoinHandle<Result<(), Cleanup>>),
    Pending(Cleanup),
    Unconfirmed,
}

struct Cleanup {
    // 进程回收可能失败。保留句柄，按先退出、再删除目录的顺序重试。
    child: Option<Child>,
    workspace: TempDir,
}

impl Cleanup {
    async fn finish(&mut self) -> io::Result<()> {
        if let Some(child) = &mut self.child {
            if child.try_wait()?.is_none() {
                child.kill().await?;
            }
            self.child = None;
        }
        match fs::remove_dir_all(self.workspace.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.workspace.disable_cleanup(true);
        Ok(())
    }
}

struct Work {
    request: Request,
    deadline: Instant,
    timeout_error: RpcError,
    cancel: CancellationToken,
    reply: oneshot::Sender<Result<Reply, RpcError>>,
    // 直到回复完成或取消收尾结束后才允许下一个请求进入进程。
    _slot: OwnedSemaphorePermit,
}

// 普通 stdio 子进程只用于协议夹具。生产构建不能以同权限启动替代受限启动器。
#[cfg(test)]
impl DatabaseAgent {
    /// 路径和参数由宿主自身提供。调用方负责选择受信任的本机可执行文件与固定参数。
    pub(crate) fn for_trusted_executable(executable: PathBuf, arguments: Vec<OsString>) -> Self {
        Self {
            executable,
            arguments,
            session: None,
        }
    }

    pub(crate) fn status(&self) -> AgentStatus {
        let Some(session) = &self.session else {
            return AgentStatus::Stopped;
        };
        let status = session.status.borrow().clone();
        match &session.cleanup {
            SessionCleanup::Pending(_) | SessionCleanup::Unconfirmed => AgentStatus::CleanupPending,
            SessionCleanup::Supervising(worker)
                if worker.is_finished()
                    && matches!(status, AgentStatus::Starting | AgentStatus::Ready(_)) =>
            {
                AgentStatus::Crashed(RpcError::AgentUnavailable)
            }
            SessionCleanup::Supervising(_) => status,
        }
    }

    pub(crate) async fn start(&mut self) -> Result<(), RpcError> {
        if self.session.is_some() {
            return Err(RpcError::AgentUnavailable);
        }
        let (status, mut ready) = watch::channel(AgentStatus::Starting);
        let (work, jobs) = mpsc::channel(1);
        let stop = CancellationToken::new();
        let stop_on_drop = stop.clone().drop_guard();
        let worker = tokio::spawn(supervise(
            self.executable.clone(),
            self.arguments.clone(),
            jobs,
            status,
            stop.clone(),
        ));
        self.session = Some(Session {
            status: ready.clone(),
            stop,
            cleanup: SessionCleanup::Supervising(worker),
            work,
            slot: Arc::new(Semaphore::new(1)),
        });

        let result = ready
            .wait_for(|status| *status != AgentStatus::Starting)
            .await
            .map_err(|_| RpcError::AgentUnavailable)
            .and_then(|status| match &*status {
                AgentStatus::Ready(_) => Ok(()),
                AgentStatus::Crashed(reason) => Err(*reason),
                _ => Err(RpcError::AgentUnavailable),
            });
        stop_on_drop.disarm();
        result
    }

    /// 等待子进程退出并回收工作目录。只有两者都完成后，宿主才能关闭运行时。
    /// 清理失败时可再次调用。取消此等待时，监督任务继续清理。
    pub(crate) async fn stop(&mut self) -> Result<(), RpcError> {
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        if let SessionCleanup::Supervising(worker) = &mut session.cleanup {
            // 后台已报告清理失败时，本次停止应使用取回的资源立即重试。
            let retry_pending = *session.status.borrow() == AgentStatus::CleanupPending;
            session.stop.cancel();
            match worker.await {
                Ok(Ok(())) => {
                    self.session = None;
                    return Ok(());
                }
                Ok(Err(cleanup)) => {
                    session.cleanup = SessionCleanup::Pending(cleanup);
                    if !retry_pending {
                        return Err(RpcError::AgentUnavailable);
                    }
                }
                Err(_) => {
                    session.cleanup = SessionCleanup::Unconfirmed;
                    return Err(RpcError::AgentUnavailable);
                }
            }
        }

        let SessionCleanup::Pending(cleanup) = &mut session.cleanup else {
            return Err(RpcError::AgentUnavailable);
        };
        cleanup
            .finish()
            .await
            .map_err(|_| RpcError::AgentUnavailable)?;
        log::info!(target: "database_agent", "数据库 Agent 已停止");
        self.session = None;
        Ok(())
    }

    /// 宿主显式重启。每次重新协商，且从不重放原请求。
    pub(crate) async fn restart(&mut self) -> Result<(), RpcError> {
        self.stop().await?;
        self.start().await
    }

    /// 仅发送数据库请求。返回的 future 不借用宿主，因而停止可与在途请求并发。
    pub(crate) fn execute(
        &self,
        call: Call,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<Reply, RpcError>> + Send + 'static {
        let session = match (&self.session, self.status()) {
            (Some(session), AgentStatus::Ready(capabilities)) => {
                Some((session.work.clone(), session.slot.clone(), capabilities))
            }
            _ => None,
        };
        async move {
            let (work, slot, capabilities) = session.ok_or(RpcError::AgentUnavailable)?;
            let (required, params, timeout_error) = match &call {
                Call::TestConnection(params) => {
                    (Capability::TestConnection, params, RpcError::ConnectTimeout)
                }
                Call::ListNamespaces(params) => (
                    Capability::ListNamespaces,
                    &params.connection,
                    RpcError::OperationTimeout,
                ),
                Call::ListObjects(params) => (
                    Capability::ListObjects,
                    &params.connection,
                    RpcError::OperationTimeout,
                ),
                Call::InspectObject(params) => (
                    Capability::InspectObject,
                    &params.connection,
                    RpcError::OperationTimeout,
                ),
                Call::ReadRows(params) => (
                    Capability::ReadRows,
                    &params.connection,
                    RpcError::OperationTimeout,
                ),
                _ => return Err(RpcError::InvalidParams),
            };
            if !capabilities.contains(&required) {
                return Err(RpcError::Unsupported);
            }
            let deadline =
                Instant::now() + Duration::from_millis(u64::from(u32::from(params.timeout_ms)));
            let permit = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(RpcError::Cancelled),
                _ = sleep_until(deadline) => return Err(timeout_error),
                _ = work.closed() => return Err(RpcError::AgentUnavailable),
                permit = slot.acquire_owned() => permit.map_err(|_| RpcError::AgentUnavailable)?,
            };
            let (reply, result) = oneshot::channel();
            work.try_send(Work {
                request: new_request(call)?,
                deadline,
                timeout_error,
                cancel,
                reply,
                _slot: permit,
            })
            .map_err(|_| RpcError::AgentUnavailable)?;
            result.await.map_err(|_| RpcError::AgentUnavailable)?
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[cfg(test)]
async fn supervise(
    executable: PathBuf,
    arguments: Vec<OsString>,
    mut jobs: mpsc::Receiver<Work>,
    status: watch::Sender<AgentStatus>,
    stop: CancellationToken,
) -> Result<(), Cleanup> {
    if stop.is_cancelled() {
        status.send_replace(AgentStatus::Stopped);
        return Ok(());
    }
    let (mut command, workspace) = match prepare_launch(executable, arguments) {
        Ok(prepared) => prepared,
        Err(reason) => {
            publish_exit(&status, Err(reason));
            return Ok(());
        }
    };
    let mut cleanup = Cleanup {
        child: command.spawn().ok(),
        workspace,
    };
    let exit = match &mut cleanup.child {
        Some(child) => match Transport::new(child) {
            Ok(mut transport) => {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => Ok(()),
                    result = serve(&mut transport, &mut jobs, &status) => result,
                    _ = child.wait() => Err(RpcError::AgentUnavailable),
                }
            }
            Err(reason) => Err(reason),
        },
        None => Err(RpcError::AgentUnavailable),
    };

    // 先关闭请求队列和管道，再等待直接子进程退出，释放本会话的工作目录。
    drop(jobs);
    if cleanup.finish().await.is_err() {
        status.send_replace(AgentStatus::CleanupPending);
        log::warn!(target: "database_agent", "数据库 Agent 清理待重试 (AgentUnavailable)");
        return Err(cleanup);
    }
    publish_exit(&status, exit);
    Ok(())
}

fn publish_exit(status: &watch::Sender<AgentStatus>, exit: Result<(), RpcError>) {
    // 固定事件和枚举之外的进程数据都留在协议层，避免日志包含引用或行数据。
    match exit {
        Ok(()) => {
            status.send_replace(AgentStatus::Stopped);
            log::info!(target: "database_agent", "数据库 Agent 已停止");
        }
        Err(reason) => {
            status.send_replace(AgentStatus::Crashed(reason));
            log::warn!(target: "database_agent", "数据库 Agent 会话结束 ({reason:?})");
        }
    }
}

#[cfg(test)]
fn prepare_launch(
    executable: PathBuf,
    arguments: Vec<OsString>,
) -> Result<(Command, TempDir), RpcError> {
    if !executable.is_absolute() {
        return Err(RpcError::InvalidParams);
    }
    let executable = executable
        .canonicalize()
        .map_err(|_| RpcError::AgentUnavailable)?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let local_exe = matches!(
            executable.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        ) && executable
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
        if !local_exe {
            return Err(RpcError::InvalidParams);
        }
    }
    if !executable.is_file() {
        return Err(RpcError::AgentUnavailable);
    }
    let workspace = tempfile::Builder::new()
        .prefix("opspub-database-agent-")
        .tempdir()
        .map_err(|_| RpcError::AgentUnavailable)?;

    let mut command = Command::new(executable);
    command
        .args(arguments)
        .env_clear()
        .env("TMPDIR", workspace.path())
        .env("TMP", workspace.path())
        .env("TEMP", workspace.path())
        .current_dir(workspace.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    Ok((command, workspace))
}

async fn serve(
    transport: &mut Transport,
    jobs: &mut mpsc::Receiver<Work>,
    status: &watch::Sender<AgentStatus>,
) -> Result<(), RpcError> {
    let capabilities = timeout(HANDSHAKE_TIMEOUT, transport.handshake())
        .await
        .map_err(|_| RpcError::ConnectTimeout)??;
    status.send_replace(AgentStatus::Ready(capabilities));
    log::info!(target: "database_agent", "数据库 Agent 已就绪 (v{PROTOCOL_VERSION})");

    loop {
        tokio::select! {
            job = jobs.recv() => match job {
                Some(job) => transport.execute(job).await?,
                None => return Ok(()),
            },
            // 空闲时也检查 stdout。没有请求时收到帧或 EOF 都结束当前会话。
            _ = transport.read_frame() => return Err(RpcError::AgentUnavailable),
        }
    }
}

#[cfg(test)]
mod tests;
