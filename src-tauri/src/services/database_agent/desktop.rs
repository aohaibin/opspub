//! 桌面入口只接受保存的连接 ID 和结构化只读意图。会话、授权、请求 ID 和引用均留在宿主。

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    host_broker::BrokerReply,
    host_handoff::{HostHandoff, SessionIdentity, TransportIdentity},
    host_policy::ReadRequest,
};
use crate::{
    database::Database,
    database_agent_protocol::{Identifier, PageLimit, PageParams, TimeoutMs},
    services::{
        audit::AuditService,
        database_connection_ref::{ReadOperation, ReadTarget},
    },
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DesktopRead {
    connection_id: i64,
    timeout_ms: TimeoutMs,
    action: ReadAction,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum ReadAction {
    TestConnection {},
    ListNamespaces {
        limit: PageLimit,
    },
    ListObjects {
        namespace: Identifier,
        limit: PageLimit,
    },
    InspectObject {
        namespace: Identifier,
        name: Identifier,
        limit: PageLimit,
    },
    ReadRows {
        namespace: Identifier,
        name: Identifier,
        limit: PageLimit,
    },
}

impl ReadAction {
    fn audit_target(&self) -> String {
        // 标识符也可能含 SQL 或秘密。仅写本进程可关联的定长代号，密钥不持久化。
        fn tag(field: &str, value: &Identifier) -> String {
            use ring::{hmac, rand::SystemRandom};
            static KEY: OnceLock<Option<hmac::Key>> = OnceLock::new();
            let Some(key) = KEY
                .get_or_init(|| hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new()).ok())
            else {
                return "redacted".into();
            };
            let mut context = hmac::Context::with_key(key);
            context.update(field.as_bytes());
            context.update(String::from(value.clone()).as_bytes());
            context.sign().as_ref()[..12]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        }
        match self {
            Self::TestConnection {} => "action=testConnection target=connection".into(),
            Self::ListNamespaces { .. } => "action=listNamespaces target=connection".into(),
            Self::ListObjects { namespace, .. } => format!(
                "action=listObjects target=namespace namespace={}",
                tag("namespace", namespace)
            ),
            Self::InspectObject {
                namespace, name, ..
            }
            | Self::ReadRows {
                namespace, name, ..
            } => {
                let action = if matches!(self, Self::ReadRows { .. }) {
                    "readRows"
                } else {
                    "inspectObject"
                };
                format!(
                    "action={action} target=object namespace={} object={}",
                    tag("namespace", namespace),
                    tag("object", name)
                )
            }
        }
    }
}

impl DesktopRead {
    fn into_request(self, started_at: Instant) -> Result<ReadRequest, DesktopError> {
        if self.connection_id <= 0 {
            return Err(DesktopError::InvalidConnection);
        }
        let object = |namespace: Identifier, name: Identifier| ReadTarget::Object {
            namespace: namespace.into(),
            name: name.into(),
        };
        let (operation, target, limit) = match self.action {
            ReadAction::TestConnection {} => {
                (ReadOperation::TestConnection, ReadTarget::Connection, None)
            }
            ReadAction::ListNamespaces { limit } => (
                ReadOperation::ListNamespaces,
                ReadTarget::Connection,
                Some(limit),
            ),
            ReadAction::ListObjects { namespace, limit } => (
                ReadOperation::ListObjects,
                ReadTarget::Namespace(namespace.into()),
                Some(limit),
            ),
            ReadAction::InspectObject {
                namespace,
                name,
                limit,
            } => (
                ReadOperation::InspectObject,
                object(namespace, name),
                Some(limit),
            ),
            ReadAction::ReadRows {
                namespace,
                name,
                limit,
            } => (
                ReadOperation::ReadRows,
                object(namespace, name),
                Some(limit),
            ),
        };
        Ok(ReadRequest {
            connection_id: self.connection_id,
            operation,
            target,
            // 首批只开放单次请求，不允许外部提交续页或引用。
            page: limit.map(|limit| PageParams {
                limit,
                cursor: None,
            }),
            budget: self.timeout_ms,
            started_at,
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub(crate) struct DesktopReply(BrokerReply);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopError {
    WindowDenied,
    InvalidInput,
    InvalidConnection,
    AuditUnavailable,
    Busy,
    Timeout,
    CleanupPending,
    HelperUnavailable,
    Denied,
    Closed,
    Unavailable,
}

/// 只由宿主持有。实现必须绑定已核验的受限进程和管道，在宿主完成授权、审计和结果投影。
pub(super) trait RestrictedSession: Send {
    fn binding(&self) -> (&HostHandoff, SessionIdentity, TransportIdentity);
    fn read(
        &mut self,
        request: ReadRequest,
        stop: &CancellationToken,
    ) -> Result<BrokerReply, DesktopError>;
    /// 仅当驱动、受限进程和 IPC 都已停止且资源已回收时返回成功。失败后允许重试。
    fn stop(&mut self) -> Result<(), DesktopError>;
}

const STOP_BUDGET: Duration = Duration::from_millis(500);

type ReadResult = Result<BrokerReply, DesktopError>;
enum Job {
    Read(ReadRequest, mpsc::Sender<ReadResult>),
    Stop(mpsc::Sender<Result<(), DesktopError>>),
}

/// 工作线程独占会话。读取、停止和回收都不在桌面调用者持锁期间执行。
struct Worker {
    jobs: mpsc::SyncSender<Job>,
    busy: AtomicBool,
    stopped: Arc<AtomicBool>,
}

impl Worker {
    fn start(
        session: Box<dyn RestrictedSession>,
        closing: CancellationToken,
    ) -> Result<Self, DesktopError> {
        let (jobs, queue) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let confirmed = stopped.clone();
        std::thread::Builder::new()
            .name("db-agent-owner".into())
            .spawn(move || {
                let mut session = session;
                while let Ok(job) = queue.recv() {
                    match job {
                        Job::Read(request, reply) => {
                            let result = if closing.is_cancelled() {
                                Err(DesktopError::Closed)
                            } else if request.started_at.elapsed()
                                >= Duration::from_millis(u32::from(request.budget).into())
                            {
                                Err(DesktopError::Timeout)
                            } else {
                                session.read(request, &closing)
                            };
                            let _ = reply.send(result);
                        }
                        Job::Stop(reply) => {
                            if Self::cleanup(session.as_mut()).is_err() {
                                let _ = reply.send(Err(DesktopError::CleanupPending));
                                continue;
                            }
                            drop(session);
                            confirmed.store(true, Ordering::Release);
                            let _ = reply.send(Ok(()));
                            return;
                        }
                    }
                }
                // 宿主意外丢弃时尽力撤销，只有宿主可以确认审计终态并清标。
                let _ = Self::cleanup(session.as_mut());
            })
            .map_err(|_| DesktopError::Unavailable)?;
        Ok(Self {
            jobs,
            busy: AtomicBool::new(false),
            stopped,
        })
    }

    fn cleanup(session: &mut dyn RestrictedSession) -> Result<(), DesktopError> {
        let (handoff, identity, transport) = session.binding();
        let closed = handoff.close(identity, transport);
        session.stop()?;
        closed.map_err(|_| DesktopError::CleanupPending)?;
        session
            .binding()
            .0
            .retire(identity, transport)
            .map_err(|_| DesktopError::CleanupPending)
    }

    fn read(&self, request: ReadRequest, closing: &CancellationToken) -> ReadResult {
        let started = request.started_at;
        let budget = Duration::from_millis(u32::from(request.budget).into());
        let (reply, result) = mpsc::channel();
        if closing.is_cancelled() {
            return Err(DesktopError::Closed);
        }
        if started.elapsed() >= budget {
            return Err(DesktopError::Timeout);
        }
        self.jobs
            .try_send(Job::Read(request, reply))
            .map_err(|_| DesktopError::Unavailable)?;
        loop {
            if closing.is_cancelled() {
                return Err(DesktopError::Closed);
            }
            let remaining = budget.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                // 无法确认驱动停止，不允许排入下一条请求。
                closing.cancel();
                return Err(DesktopError::Timeout);
            }
            match result.recv_timeout(remaining.min(Duration::from_millis(20))) {
                Ok(_) if closing.is_cancelled() => return Err(DesktopError::Closed),
                Ok(_) if started.elapsed() >= budget => return Err(DesktopError::Timeout),
                Ok(value) => return value,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err(DesktopError::Unavailable),
            }
        }
    }

    fn stop(&self, budget: Duration) -> Result<(), DesktopError> {
        if self.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        let (reply, result) = mpsc::channel();
        self.jobs
            .try_send(Job::Stop(reply))
            .map_err(|_| DesktopError::CleanupPending)?;
        result
            .recv_timeout(budget)
            .map_err(|_| DesktopError::CleanupPending)?
    }
}

pub(crate) struct DesktopHost {
    #[cfg(test)]
    after_attempt: Option<Arc<dyn Fn() + Send + Sync>>,
    worker: Option<Worker>,
    closing: CancellationToken,
    pending_recovery: bool,
    gate: Arc<FlightGate>,
    marker: PathBuf,
    marker_created: OnceLock<Result<(), DesktopError>>,
    cleaned: AtomicBool,
}

// 独占准入持续到终态审计完成。它不阻挡退出线程发送取消或停止。
struct Admission<'a>(&'a AtomicBool);

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

// 每个已接收的 Command（含拒绝路径）都占一个名额，和单会话执行槽分开。
// 门闩只保护计数和故障状态，不跨越审计、IPC、进程停止或文件操作。
#[derive(Default)]
struct FlightState {
    closed: bool,
    active: usize,
    audit_failed: bool,
}

#[derive(Default)]
struct FlightGate {
    state: Mutex<FlightState>,
    drained: Condvar,
}

pub(crate) struct CommandPermit {
    gate: Arc<FlightGate>,
    closing: CancellationToken,
    marker: Result<(), DesktopError>,
    terminal_written: bool,
}

impl Drop for CommandPermit {
    fn drop(&mut self) {
        if !self.terminal_written {
            self.closing.cancel();
        }
        if let Ok(mut state) = self.gate.state.lock() {
            // 调度失败、异常中断和审计失败均不能被后来的成功请求覆盖。
            if !self.terminal_written {
                state.audit_failed = true;
            }
            state.active -= 1;
            if state.active == 0 {
                self.gate.drained.notify_all();
            }
        }
    }
}

impl DesktopHost {
    pub(crate) fn new(marker: &Path) -> Self {
        // 正式构建仍缺可信安装清单、受限启动器和真实宿主认证会话。
        let pending_recovery = marker.try_exists().unwrap_or(true);
        if pending_recovery {
            log::error!(target: "database_agent", "存在未确认的助手清理记录，数据库助手保持关闭");
        }
        Self {
            #[cfg(test)]
            after_attempt: None,
            worker: None,
            closing: CancellationToken::new(),
            pending_recovery,
            gate: Arc::default(),
            marker: marker.to_owned(),
            marker_created: OnceLock::new(),
            cleaned: AtomicBool::new(false),
        }
    }

    // 无助手时拒绝审计仍需保护。只创建本次运行的空标记，绝不接管上次残留。
    fn ensure_marker(&self) -> Result<(), DesktopError> {
        if self.pending_recovery {
            return Ok(());
        }
        *self.marker_created.get_or_init(|| {
            fs::File::create_new(&self.marker)
                .and_then(|file| file.sync_all())
                .map_err(|_| DesktopError::CleanupPending)
        })
    }

    #[cfg(test)]
    pub(super) fn with_fixture(marker: &Path, session: impl RestrictedSession + 'static) -> Self {
        let mut host = Self::new(marker);
        assert!(!host.pending_recovery);
        host.ensure_marker().expect("登记会话");
        host.worker =
            Some(Worker::start(Box::new(session), host.closing.clone()).expect("合成会话"));
        host
    }

    pub(crate) fn admit(&self) -> Result<CommandPermit, DesktopError> {
        let mut state = self
            .gate
            .state
            .lock()
            .map_err(|_| DesktopError::Unavailable)?;
        if state.closed {
            return Err(DesktopError::Closed);
        }
        state.active += 1;
        let mut permit = CommandPermit {
            gate: self.gate.clone(),
            closing: self.closing.clone(),
            marker: Err(DesktopError::CleanupPending),
            terminal_written: false,
        };
        drop(state);
        // 在后台任务排队前就保护本次尝试。创建失败仍需记录拒绝，绝不派发。
        permit.marker = self.ensure_marker();
        Ok(permit)
    }

    #[cfg(test)]
    pub(crate) fn read(
        &self,
        db: &Database,
        request_id: Uuid,
        main_window: bool,
        input: Option<DesktopRead>,
        started_at: Instant,
    ) -> Result<DesktopReply, DesktopError> {
        self.read_admitted(
            self.admit()?,
            db,
            request_id,
            main_window,
            input,
            started_at,
        )
    }

    pub(crate) fn read_admitted(
        &self,
        mut permit: CommandPermit,
        db: &Database,
        request_id: Uuid,
        main_window: bool,
        input: Option<DesktopRead>,
        started_at: Instant,
    ) -> Result<DesktopReply, DesktopError> {
        if !Arc::ptr_eq(&permit.gate, &self.gate) {
            return Err(DesktopError::Denied);
        }
        let connection = input.as_ref().map(|r| r.connection_id).filter(|id| *id > 0);
        let action = input.as_ref().map_or_else(
            || "action=invalid target=unknown".to_owned(),
            |r| r.action.audit_target(),
        );
        let command = format!(
            "read_database_agent request_id={request_id} connection_id={} {action}",
            connection.unwrap_or_default()
        );
        let audit = |status: &str| {
            AuditService::add_log(db, "本机", &command, "desktop", status).map_err(|_| {
                self.closing.cancel();
                DesktopError::AuditUnavailable
            })
        };
        audit("attempt")?;
        #[cfg(test)]
        if let Some(pause) = &self.after_attempt {
            pause();
        }
        let mut admission = None;
        let result = (|| {
            permit.marker?;
            if !main_window {
                return Err(DesktopError::WindowDenied);
            }
            let request = input
                .ok_or(DesktopError::InvalidInput)?
                .into_request(started_at)?;
            if self.closing.is_cancelled() {
                return Err(DesktopError::Closed);
            }
            if self.pending_recovery {
                return Err(DesktopError::CleanupPending);
            }
            let worker = self
                .worker
                .as_ref()
                .ok_or(DesktopError::HelperUnavailable)?;
            if worker.busy.swap(true, Ordering::AcqRel) {
                return Err(DesktopError::Busy);
            }
            admission = Some(Admission(&worker.busy));
            worker.read(request, &self.closing)
        })();
        match &result {
            Ok(reply) => audit(&format!(
                "success host_request_id={}",
                String::from(reply.request_id)
            ))?,
            Err(reason) => audit(&format!("denied {reason:?}"))?,
        };
        if result.is_ok() && self.closing.is_cancelled() {
            // 底层已成功，但写审计期间发生了撤销，另记交付拒绝并丢弃数据。
            audit("denied Closed")?;
            permit.terminal_written = true;
            return Err(DesktopError::Closed);
        }
        permit.terminal_written = true;
        drop(admission);
        result.map(DesktopReply)
    }

    pub(crate) fn shutdown(&self) -> Result<(), DesktopError> {
        self.shutdown_with_budget(STOP_BUDGET)
    }

    fn shutdown_with_budget(&self, budget: Duration) -> Result<(), DesktopError> {
        let started = Instant::now();
        {
            let mut state = self
                .gate
                .state
                .lock()
                .map_err(|_| DesktopError::CleanupPending)?;
            state.closed = true;
        }
        self.closing.cancel();
        let remaining = || budget.saturating_sub(started.elapsed());
        // 先通知工作线程收尾。即使它迟到才完成，也无权删除宿主的审计标记。
        let stopped = self
            .worker
            .as_ref()
            .map_or(Ok(()), |worker| worker.stop(remaining()));
        let state = self
            .gate
            .state
            .lock()
            .map_err(|_| DesktopError::CleanupPending)?;
        let (state, wait) = self
            .gate
            .drained
            .wait_timeout_while(state, remaining(), |state| state.active != 0)
            .map_err(|_| DesktopError::CleanupPending)?;
        if wait.timed_out() || state.active != 0 || remaining().is_zero() {
            return Err(DesktopError::CleanupPending);
        }
        if state.audit_failed {
            return Err(DesktopError::AuditUnavailable);
        }
        drop(state);
        stopped?;
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.busy.load(Ordering::Acquire))
        {
            return Err(DesktopError::CleanupPending);
        }
        // 接单已永久关闭，所有读和拒绝已审计，且停止已确认。删除失败可再次退出重试。
        if let Some(created) = self.marker_created.get() {
            (*created)?;
            if !self.cleaned.load(Ordering::Acquire) {
                fs::remove_file(&self.marker).map_err(|_| DesktopError::CleanupPending)?;
                self.cleaned.store(true, Ordering::Release);
            }
        }
        Ok(())
    }
}

impl Drop for DesktopHost {
    fn drop(&mut self) {
        self.closing.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    struct Probe {
        handoff: HostHandoff,
        identity: SessionIdentity,
        transport: TransportIdentity,
        reads: Arc<AtomicUsize>,
        reading: mpsc::Sender<CancellationToken>,
        release_read: mpsc::Receiver<()>,
        stopping: mpsc::Sender<()>,
        release_stop: mpsc::Receiver<()>,
    }

    impl RestrictedSession for Probe {
        fn binding(&self) -> (&HostHandoff, SessionIdentity, TransportIdentity) {
            (&self.handoff, self.identity, self.transport)
        }

        fn read(&mut self, _: ReadRequest, stop: &CancellationToken) -> ReadResult {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.reading.send(stop.clone()).expect("通知已进入读取");
            // 模拟暂不响应取消的 IPC。测试本身也必须有界。
            self.release_read
                .recv_timeout(Duration::from_secs(5))
                .expect("结束读取");
            Err(DesktopError::Denied)
        }

        fn stop(&mut self) -> Result<(), DesktopError> {
            self.stopping.send(()).expect("开始回收");
            self.release_stop
                .recv_timeout(Duration::from_secs(5))
                .expect("允许回收");
            Ok(())
        }
    }

    struct Control {
        reads: Arc<AtomicUsize>,
        reading: mpsc::Receiver<CancellationToken>,
        resume: mpsc::Sender<()>,
        stopping: mpsc::Receiver<()>,
        finish: mpsc::Sender<()>,
    }

    fn probe(marker: &Path) -> (DesktopHost, Control) {
        let handoff = HostHandoff::new(Instant::now);
        let (identity, transport) = handoff.begin().expect("探针会话");
        let (reading, started) = mpsc::channel();
        let (resume, release_read) = mpsc::channel();
        let (stopping, stop_started) = mpsc::channel();
        let (finish, release_stop) = mpsc::channel();
        let reads = Arc::new(AtomicUsize::new(0));
        let session = Probe {
            handoff,
            identity,
            transport,
            reads: reads.clone(),
            reading,
            release_read,
            stopping,
            release_stop,
        };
        (
            DesktopHost::with_fixture(marker, session),
            Control {
                reads,
                reading: started,
                resume,
                stopping: stop_started,
                finish,
            },
        )
    }

    fn read(host: &DesktopHost, db: &Database, id: Uuid) -> Result<DesktopReply, DesktopError> {
        let input = serde_json::from_value(json!({
            "connectionId": 42, "timeoutMs": 10000, "action": {"kind":"testConnection"}
        }))
        .expect("结构化请求");
        host.read(db, id, true, Some(input), Instant::now())
    }

    #[test]
    fn shutdown_waits_for_denial_between_attempt_and_terminal() {
        let dir = tempfile::tempdir().expect("目录");
        let marker = dir.path().join("cleanup");
        let db = Database::init(":memory:").expect("审计");
        let mut host = DesktopHost::new(&marker);
        let (entered, paused) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let release = std::sync::Mutex::new(release);
        host.after_attempt = Some(Arc::new(move || {
            entered.send(()).expect("首写完成");
            release
                .lock()
                .expect("测试同步")
                .recv_timeout(Duration::from_secs(5))
                .expect("继续终写");
        }));
        let id = Uuid::new_v4();
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| read(&host, &db, id));
            paused
                .recv_timeout(Duration::from_secs(3))
                .expect("暂停在终写前");
            let logs = db.get_audit_logs(5).expect("首写");
            assert_eq!(logs.len(), 1);
            assert_eq!(logs[0].result, "attempt");
            let outcome = host.shutdown_with_budget(Duration::from_millis(40));
            let retained = marker.exists();
            resume.send(()).expect("继续终写");
            assert_eq!(
                reader.join().expect("返回").expect_err("退出中"),
                DesktopError::Closed
            );
            assert_eq!(outcome, Err(DesktopError::CleanupPending));
            assert!(retained && marker.exists());
        });
        let logs = db.get_audit_logs(5).expect("完整终态");
        assert_eq!(logs.len(), 2);
        assert!(logs.iter().all(|row| row.command.contains(&id.to_string())));
        assert!(logs.iter().any(|row| row.result == "denied Closed"));
        host.shutdown().expect("终写确认后退出");
        assert!(!marker.exists());
    }

    #[test]
    fn stopped_worker_cannot_clear_marker_while_rejection_audit_is_pending() {
        let dir = tempfile::tempdir().expect("目录");
        let marker = dir.path().join("cleanup");
        let db = Database::init(":memory:").expect("审计");
        let (mut host, control) = probe(&marker);
        control.finish.send(()).expect("允许立即停止");
        let (entered, paused) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let release = Mutex::new(release);
        host.after_attempt = Some(Arc::new(move || {
            entered.send(()).expect("首写完成");
            release
                .lock()
                .expect("测试同步")
                .recv_timeout(Duration::from_secs(5))
                .expect("继续终写");
        }));
        std::thread::scope(|scope| {
            let reader =
                scope.spawn(|| host.read(&db, Uuid::new_v4(), false, None, Instant::now()));
            paused.recv_timeout(Duration::from_secs(3)).expect("已首写");
            let outcome = host.shutdown_with_budget(Duration::from_millis(100));
            assert_eq!(outcome, Err(DesktopError::CleanupPending));
            assert!(host
                .worker
                .as_ref()
                .expect("探针")
                .stopped
                .load(Ordering::Acquire));
            assert!(marker.exists());
            resume.send(()).expect("继续");
            assert_eq!(
                reader.join().expect("返回").expect_err("拒绝"),
                DesktopError::WindowDenied
            );
        });
        assert_eq!(control.reads.load(Ordering::Relaxed), 0);
        assert!(marker.exists());
        host.shutdown().expect("终写后重试");
        assert!(!marker.exists());
    }

    #[test]
    fn audit_actions_and_targets_are_structured_bounded_and_secret_free() {
        let dir = tempfile::tempdir().expect("目录");
        let db = Database::init(":memory:").expect("审计");
        let host = DesktopHost::new(&dir.path().join("cleanup"));
        for (kind, action) in [
            ("testConnection", json!({"kind":"testConnection"})),
            (
                "readRows",
                json!({"kind":"readRows","namespace":"postgres://private-marker",
                "name":"SELECT secret_marker FROM fixture", "limit":1}),
            ),
        ] {
            let id = Uuid::new_v4();
            let input = serde_json::from_value(json!({
                "connectionId": 42, "timeoutMs": 500, "action":action
            }))
            .expect("结构化动作");
            assert_eq!(
                host.read(&db, id, true, Some(input), Instant::now())
                    .expect_err("无助手"),
                DesktopError::HelperUnavailable
            );
            let rows = db.get_audit_logs(10).expect("存储原文");
            let matches: Vec<_> = rows
                .iter()
                .filter(|row| row.command.contains(&id.to_string()))
                .collect();
            assert_eq!(matches.len(), 2);
            for row in matches {
                assert!(row.command.contains(&format!("action={kind} ")));
                assert!(row.command.len() <= 256);
                assert_eq!(row.command.contains("namespace="), kind == "readRows");
                assert_eq!(row.command.contains("object="), kind == "readRows");
                for marker in [
                    "postgres:",
                    "private-marker",
                    "SELECT",
                    "secret_marker",
                    "fixture",
                ] {
                    assert!(!row.command.contains(marker) && !row.result.contains(marker));
                }
            }
        }
        host.shutdown().expect("退出");
    }

    #[test]
    fn first_audit_failure_makes_zero_calls_and_closes_admission() {
        let dir = tempfile::tempdir().expect("目录");
        let path = dir.path().join("audit.db");
        let db = Database::init(path.to_str().expect("路径")).expect("测试库");
        let fault = rusqlite::Connection::open(path).expect("注入审计故障");
        fault
            .execute_batch(
                "CREATE TRIGGER fail_first BEFORE INSERT ON audit_logs
            BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
            )
            .expect("故障");
        let (host, control) = probe(&dir.path().join("cleanup"));
        assert_eq!(
            read(&host, &db, Uuid::new_v4()).expect_err("审计失败"),
            DesktopError::AuditUnavailable
        );
        fault
            .execute_batch("DROP TRIGGER fail_first")
            .expect("恢复审计");
        assert_eq!(
            read(&host, &db, Uuid::new_v4()).expect_err("仍关闭"),
            DesktopError::Closed
        );
        assert_eq!(control.reads.load(Ordering::Relaxed), 0);
        control.finish.send(()).expect("允许回收");
        assert_eq!(host.shutdown(), Err(DesktopError::AuditUnavailable));
        assert!(dir.path().join("cleanup").exists());
    }

    #[test]
    fn terminal_audit_failure_closes_entry_before_another_request() {
        let dir = tempfile::tempdir().expect("目录");
        let path = dir.path().join("audit.db");
        let db = Database::init(path.to_str().expect("路径")).expect("测试库");
        let fault = rusqlite::Connection::open(path).expect("注入审计故障");
        fault
            .execute_batch(
                "CREATE TRIGGER fail_terminal BEFORE INSERT ON audit_logs
            WHEN NEW.result <> 'attempt' BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
            )
            .expect("故障");
        let (host, control) = probe(&dir.path().join("cleanup"));
        control.resume.send(()).expect("允许读返回");
        let id = Uuid::new_v4();
        assert_eq!(
            read(&host, &db, id).expect_err("终写失败"),
            DesktopError::AuditUnavailable
        );
        let logs = db.get_audit_logs(3).expect("未结尝试");
        assert_eq!(logs.len(), 1);
        assert!(logs[0].command.contains(&id.to_string()));
        assert_eq!(logs[0].result, "attempt");
        fault
            .execute_batch("DROP TRIGGER fail_terminal")
            .expect("恢复审计");
        assert_eq!(
            read(&host, &db, Uuid::new_v4()).expect_err("禁止复用"),
            DesktopError::Closed
        );
        assert_eq!(control.reads.load(Ordering::Relaxed), 1);
        control.finish.send(()).expect("允许回收");
        assert_eq!(host.shutdown(), Err(DesktopError::AuditUnavailable));
        assert!(dir.path().join("cleanup").exists());
    }

    #[test]
    fn blocked_read_and_stop_have_bounded_exit_and_no_session_reuse() {
        let dir = tempfile::tempdir().expect("目录");
        let marker = dir.path().join("cleanup");
        let db = Database::init(":memory:").expect("审计");
        let (host, control) = probe(&marker);
        let budget = Duration::from_millis(40);
        let limit = Duration::from_secs(2);
        let busy = Uuid::new_v4();
        let in_flight = Uuid::new_v4();
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| read(&host, &db, in_flight));
            let token = control.reading.recv_timeout(limit).expect("读取开始");
            assert_eq!(
                read(&host, &db, busy).expect_err("排队被拒"),
                DesktopError::Busy
            );
            let start = Instant::now();
            assert_eq!(
                host.shutdown_with_budget(budget),
                Err(DesktopError::CleanupPending)
            );
            assert!(start.elapsed() < limit && token.is_cancelled());
            assert_eq!(
                reader.join().expect("返回").expect_err("撤销"),
                DesktopError::Closed
            );
            assert_eq!(control.reads.load(Ordering::Relaxed), 1);
            assert!(marker.exists());
            let recovered = DesktopHost::new(&marker);
            assert_eq!(
                read(&recovered, &db, Uuid::new_v4()).expect_err("禁止恢复接单"),
                DesktopError::CleanupPending
            );
            control.resume.send(()).expect("释放迟到读");
            control.stopping.recv_timeout(limit).expect("进入阻塞停止");
            let start = Instant::now();
            assert_eq!(
                host.shutdown_with_budget(budget),
                Err(DesktopError::CleanupPending)
            );
            assert!(start.elapsed() < limit && marker.exists());
            control.finish.send(()).expect("完成停止");
        });
        let until = Instant::now() + limit;
        while host.shutdown_with_budget(budget).is_err() {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        assert!(!marker.exists());
        let logs = AuditService::get_logs(&db, 20).expect("审计记录");
        for (id, status) in [(busy, "denied Busy"), (in_flight, "denied Closed")] {
            assert!(logs
                .iter()
                .any(|row| row.command.contains(&id.to_string()) && row.result == status));
        }
        assert!(!logs.iter().any(|row| row.result.starts_with("success")));
    }
}
