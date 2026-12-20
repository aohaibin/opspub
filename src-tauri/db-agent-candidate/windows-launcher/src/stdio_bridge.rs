//! 单次引用回交的受限 stdio 桥接。所有者独立于异步 runtime 保留 Reaper。

use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::io::AsRawHandle,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use tokio::{sync::oneshot, time::timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use windows_sys::Win32::System::IO::CancelSynchronousIo;

use super::{launch, reference_frame::ReferenceFrame, Child, Process, Profile, Reaper};

const POLL: Duration = Duration::from_millis(5);
const WORKER_STOP: Duration = Duration::from_secs(1);
const STOP_WAIT: Duration = Duration::from_secs(15);
const MAX_REF_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub session: Uuid,
    pub transport: Uuid,
}

#[derive(Clone, Copy)]
pub enum StopMode {
    Close,
    Cancel,
}

#[derive(Clone, Copy, Debug)]
pub struct ConfirmedExit {
    pub helper_code: Option<u32>,
    pub joined_io_workers: usize,
}

/// 目录 ACL、摘要来源和目录删除仍由宿主负责，前置条件与 launch 完全一致。
pub struct PreparedLaunch {
    pub profile: Profile,
    pub helper_dir: PathBuf,
    pub expected_sha256: [u8; 32],
    pub work_dir: PathBuf,
}

type StopRequest = (StopMode, oneshot::Sender<io::Result<ConfirmedExit>>);
type FrameResult = io::Result<ReferenceFrame>;
type WriteRequest = (ReferenceFrame, oneshot::Sender<io::Result<()>>);

pub struct Bridge {
    ready: Option<oneshot::Receiver<io::Result<ReferenceChannel>>>,
    commands: SyncSender<StopRequest>,
    pending: Option<oneshot::Receiver<io::Result<ConfirmedExit>>>,
    finished: Option<ConfirmedExit>,
}

impl Bridge {
    /// Profile 在所有者线程内创建，不跨线程转移裸 SID。固定绑定由可信宿主提供。
    pub fn begin(
        binding: Binding,
        prepare: impl FnOnce() -> io::Result<PreparedLaunch> + Send + 'static,
    ) -> io::Result<Self> {
        if binding.session.is_nil() || binding.transport.is_nil() {
            return Err(protocol_error());
        }
        let (ready, starting) = oneshot::channel();
        let (commands, requests) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("opspub-agent-owner".into())
            .spawn(move || {
                let mut owner = Owner::default();
                if !ready.is_closed() {
                    let result = prepare().and_then(|prepared| {
                        if ready.is_closed() {
                            Err(closed())
                        } else {
                            owner.start(binding, prepared)
                        }
                    });
                    let failed = result.is_err();
                    if ready.send(result).is_err() || failed {
                        owner.abort.store(true, Ordering::Release);
                    }
                }
                owner.receive_stops(requests);
            })?;
        Ok(Self {
            ready: Some(starting),
            commands,
            pending: None,
            finished: None,
        })
    }

    /// 取消等待不消耗端点，端点仅能领取一次。
    pub async fn take_channel(&mut self) -> io::Result<ReferenceChannel> {
        let result = self
            .ready
            .as_mut()
            .ok_or_else(closed)?
            .await
            .map_err(|_| closed());
        self.ready = None;
        result?
    }

    /// 取消/超时后继续观察原请求。错误时所有者保留尚未确认的回收资源供重试。
    pub async fn stop(&mut self, mode: StopMode) -> io::Result<ConfirmedExit> {
        self.stop_with_timeout(mode, STOP_WAIT).await
    }

    async fn stop_with_timeout(
        &mut self,
        mode: StopMode,
        wait: Duration,
    ) -> io::Result<ConfirmedExit> {
        self.ready = None;
        if let Some(exit) = self.finished {
            return Ok(exit);
        }
        if self.pending.is_none() {
            let (reply, result) = oneshot::channel();
            self.commands
                .try_send((mode, reply))
                .map_err(|_| closed())?;
            self.pending = Some(result);
        }
        let result = match timeout(wait, self.pending.as_mut().ok_or_else(closed)?).await {
            Err(_) => {
                // 保留原 Receiver。所有者可能仍在终止 Job、等待空 Job 或删除 profile，
                // 下一次 stop 必须继续等待同一回执，不能重新入队第二个 StopRequest。
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "waiting for Agent bridge stop",
                ));
            }
            Ok(result) => {
                self.pending = None;
                result.map_err(|_| closed())
            }
        };
        let exit = result??;
        self.finished = Some(exit);
        Ok(exit)
    }
}

/// 一条物理管道只交换一次。成功也必须等待 EOF，任何尾随字节均不能流入下一次请求。
pub struct ReferenceChannel {
    binding: Binding,
    writes: SyncSender<WriteRequest>,
    reads: Receiver<FrameResult>,
    abort: Arc<AtomicBool>,
    used: bool,
}

impl ReferenceChannel {
    pub fn binding(&self) -> Binding {
        self.binding
    }

    pub fn exchange(
        &mut self,
        binding: Binding,
        offer: &[u8],
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> io::Result<[u8; ReferenceFrame::SIZE]> {
        let result = self.exchange_once(binding, offer, deadline, cancel);
        if result.is_err() {
            self.abort.store(true, Ordering::Release);
        }
        result
    }

    fn exchange_once(
        &mut self,
        binding: Binding,
        offer: &[u8],
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> io::Result<[u8; ReferenceFrame::SIZE]> {
        if self.used {
            return Err(protocol_error());
        }
        // 在任何发送前标记耗尽，超时、取消、重绑或参数错误不能继续使用同一端点。
        self.used = true;
        if binding != self.binding {
            return Err(protocol_error());
        }
        let frame = ReferenceFrame::decode(offer)?;
        let now = Instant::now();
        if deadline.saturating_duration_since(now) > MAX_REF_TTL {
            return Err(protocol_error());
        }
        self.check(deadline, cancel)?;
        let (reply, mut written) = oneshot::channel();
        self.writes.try_send((frame, reply)).map_err(|_| closed())?;
        loop {
            self.check(deadline, cancel)?;
            match written.try_recv() {
                Ok(result) => {
                    result?;
                    break;
                }
                Err(oneshot::error::TryRecvError::Closed) => return Err(closed()),
                Err(oneshot::error::TryRecvError::Empty) => thread::sleep(POLL),
            }
        }
        loop {
            self.check(deadline, cancel)?;
            match self.reads.recv_timeout(POLL) {
                Ok(result) => {
                    let response = result?;
                    self.check(deadline, cancel)?;
                    return if response == frame {
                        Ok(response.encode())
                    } else {
                        Err(protocol_error())
                    };
                }
                Err(RecvTimeoutError::Timeout) => (),
                Err(RecvTimeoutError::Disconnected) => return Err(closed()),
            }
        }
    }

    fn check(&self, deadline: Instant, cancel: &CancellationToken) -> io::Result<()> {
        if self.abort.load(Ordering::Acquire) || cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Agent reference cancelled",
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Agent reference expired",
            ));
        }
        Ok(())
    }
}

impl Drop for ReferenceChannel {
    fn drop(&mut self) {
        self.abort.store(true, Ordering::Release);
    }
}

#[derive(Default)]
struct Owner {
    process: Option<Reaper<Process>>,
    workers: Workers,
    abort: Arc<AtomicBool>,
}

impl Owner {
    fn start(
        &mut self,
        binding: Binding,
        prepared: PreparedLaunch,
    ) -> io::Result<ReferenceChannel> {
        let Child {
            process,
            stdin,
            stdout,
            stderr,
            ..
        } = launch(
            prepared.profile,
            &prepared.helper_dir,
            prepared.expected_sha256,
            &prepared.work_dir,
        )?;
        self.process = Some(process);
        let stdin = stdin.ok_or_else(closed)?;
        let (writes, requests) = mpsc::sync_channel(1);
        let (chunks, reads) = mpsc::sync_channel(1);
        self.workers.spawn("opspub-agent-stdin", move |stop| {
            write_pipe(stdin, requests, stop)
        })?;
        self.workers.spawn("opspub-agent-stdout", move |_stop| {
            let _ = chunks.try_send(read_frame(stdout));
        })?;
        self.workers
            .spawn("opspub-agent-stderr", move |stop| drain(stderr, stop))?;
        Ok(ReferenceChannel {
            binding,
            writes,
            reads,
            abort: self.abort.clone(),
            used: false,
        })
    }

    fn receive_stops(mut self, requests: Receiver<StopRequest>) {
        let mut finished = None;
        loop {
            match requests.recv_timeout(POLL) {
                Ok((mode, reply)) => {
                    let result = match finished {
                        Some(exit) => Ok(exit),
                        None => self.finish(mode),
                    };
                    if result.is_ok() {
                        // 资源在回执之前释放，回执代表 Job 已空且全部 I/O 线程已收齐。
                        drop(self);
                        let _ = reply.send(result);
                        return;
                    }
                    let _ = reply.send(result);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = self.finish(StopMode::Close);
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.abort.load(Ordering::Acquire) && finished.is_none() {
                        finished = self.finish(StopMode::Cancel).ok();
                    }
                }
            }
        }
    }

    fn finish(&mut self, mode: StopMode) -> io::Result<ConfirmedExit> {
        self.abort.store(true, Ordering::Release);
        let workers = self.workers.stop();
        // 工作线程超时也必须尝试关闭 Job，沿用现有 Reaper 的退出/空 Job/profile 顺序。
        let helper = self
            .process
            .as_mut()
            .map(|process| match mode {
                StopMode::Close => process.close(),
                StopMode::Cancel => process.cancel(),
            })
            .transpose();
        let helper_code = helper?;
        workers?;
        Ok(ConfirmedExit {
            helper_code,
            joined_io_workers: self.workers.joined,
        })
    }
}

#[derive(Default)]
struct Workers {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    joined: usize,
    failed: bool,
}

impl Workers {
    fn spawn(
        &mut self,
        name: &str,
        run: impl FnOnce(&AtomicBool) + Send + 'static,
    ) -> io::Result<()> {
        let stop = self.stop.clone();
        self.threads.push(
            thread::Builder::new()
                .name(name.into())
                .spawn(move || run(&stop))?,
        );
        Ok(())
    }

    fn stop(&mut self) -> io::Result<()> {
        self.stop.store(true, Ordering::Release);
        let deadline = Instant::now() + WORKER_STOP;
        while !self.threads.is_empty() {
            let mut index = 0;
            while index < self.threads.len() {
                if self.threads[index].is_finished() {
                    self.failed |= self.threads.swap_remove(index).join().is_err();
                    self.joined += 1;
                } else {
                    // SAFETY: 仅取消本所有者创建的专用同步管道线程，句柄由 JoinHandle 持有。
                    unsafe { CancelSynchronousIo(self.threads[index].as_raw_handle()) };
                    index += 1;
                }
            }
            if self.threads.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Agent pipe worker still active",
                ));
            }
            thread::sleep(POLL);
        }
        if self.failed {
            Err(io::Error::other("Agent pipe worker failed"))
        } else {
            Ok(())
        }
    }
}

fn write_pipe(mut pipe: File, requests: Receiver<WriteRequest>, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        match requests.recv_timeout(POLL) {
            Ok((frame, reply)) => {
                let result = pipe
                    .write_all(&frame.encode())
                    .and_then(|()| pipe.write_all(b"\n"));
                // 关闭输入让 helper 明确结束单次会话，之后才报告写入完成。
                drop(pipe);
                let _ = reply.send(result);
                return;
            }
            Err(RecvTimeoutError::Timeout) => (),
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn read_frame(mut pipe: File) -> FrameResult {
    let mut bytes = [0; ReferenceFrame::SIZE + 1];
    pipe.read_exact(&mut bytes).map_err(|_| protocol_error())?;
    if bytes[ReferenceFrame::SIZE] != b'\n' {
        return Err(protocol_error());
    }
    let frame = ReferenceFrame::decode(&bytes[..ReferenceFrame::SIZE])?;
    // 有界缓冲区只额外读取一个字节。即使是第二个合法帧也不能作为下一轮响应。
    let mut tail = [0];
    match pipe.read(&mut tail) {
        Ok(0) => Ok(frame),
        Err(error)
            if error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE as i32) =>
        {
            Ok(frame)
        }
        _ => Err(protocol_error()),
    }
}

fn drain(mut pipe: File, stop: &AtomicBool) {
    let mut bytes = [0; 8192];
    while !stop.load(Ordering::Acquire) {
        match pipe.read(&mut bytes) {
            Ok(0) | Err(_) => return,
            Ok(_) => (),
        }
    }
}

fn protocol_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid Agent reference exchange",
    )
}
fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "Agent reference bridge closed")
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_stop_wait_reuses_the_exact_pending_receipt() -> io::Result<()> {
        let (commands, requests) = mpsc::sync_channel(1);
        let mut bridge = Bridge {
            ready: None,
            commands,
            pending: None,
            finished: None,
        };
        let mut waiting = Box::pin(bridge.stop(StopMode::Cancel));
        use std::future::Future;
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        // 回执由测试持有，调度再慢也不会让第一次 poll 提前完成。
        assert!(waiting.as_mut().poll(&mut context).is_pending());
        drop(waiting);
        let (mode, reply) = requests.recv_timeout(POLL).map_err(|_| closed())?;
        assert!(matches!(mode, StopMode::Cancel));
        assert!(bridge.pending.is_some());
        let receipt = ConfirmedExit {
            helper_code: Some(42),
            joined_io_workers: 3,
        };
        assert!(reply.send(Ok(receipt)).is_ok());
        assert_eq!(bridge.stop(StopMode::Close).await?.helper_code, Some(42));
        assert!(
            requests.try_recv().is_err(),
            "retry enqueued a second stop request"
        );
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn fifteen_second_stop_timeout_keeps_the_pending_receipt_for_retry() -> io::Result<()> {
        tokio::time::pause();
        let (commands, requests) = mpsc::sync_channel(1);
        let mut bridge = Bridge {
            ready: None,
            commands,
            pending: None,
            finished: None,
        };
        let mut waiting = Box::pin(bridge.stop_with_timeout(StopMode::Cancel, STOP_WAIT));
        use std::future::Future;
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        assert!(waiting.as_mut().poll(&mut context).is_pending());
        tokio::task::yield_now().await;
        tokio::time::advance(STOP_WAIT + Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        let result = waiting.as_mut().poll(&mut context);
        assert!(
            matches!(result, std::task::Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::TimedOut)
        );
        drop(waiting);
        assert!(bridge.pending.is_some());

        let (mode, reply) = requests.recv_timeout(POLL).map_err(|_| closed())?;
        assert!(matches!(mode, StopMode::Cancel));
        assert!(bridge.pending.is_some());
        let receipt = ConfirmedExit {
            helper_code: Some(42),
            joined_io_workers: 3,
        };
        assert!(reply.send(Ok(receipt)).is_ok());
        assert_eq!(bridge.stop(StopMode::Close).await?.helper_code, Some(42));
        assert!(
            requests.try_recv().is_err(),
            "15s timeout enqueued a second stop request"
        );
        Ok(())
    }

    #[test]
    fn blocked_sync_read_and_write_workers_are_cancelled_and_joined() -> io::Result<()> {
        for writing in [false, true] {
            let (read, write) = crate::pipe()?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let observed = cancelled.clone();
            let mut workers = Workers::default();
            // 保留对端，确保 EOF 或关闭读端不能代替 CancelSynchronousIo 让测试通过。
            let peer: File;
            if writing {
                peer = File::from(read);
                let mut pipe = File::from(write);
                workers.spawn("opspub-fixture-blocked-write", move |_| {
                    observed.store(pipe.write_all(&[0; 128 * 1024]).is_err(), Ordering::Release);
                })?;
            } else {
                peer = File::from(write);
                let mut pipe = File::from(read);
                workers.spawn("opspub-fixture-blocked-read", move |_| {
                    observed.store(pipe.read_exact(&mut [0]).is_err(), Ordering::Release);
                })?;
            }
            thread::sleep(Duration::from_millis(30));
            let before = Instant::now();
            workers.stop()?;
            assert_eq!(workers.joined, 1);
            assert!(cancelled.load(Ordering::Acquire));
            assert!(before.elapsed() < Duration::from_secs(2));
            println!(
                "writing={writing} cancelled=true joined=1 stop_ms={}",
                before.elapsed().as_millis()
            );
            drop(peer);
        }
        Ok(())
    }

    #[test]
    fn joined_worker_failure_is_not_forgotten_by_stop_retry() -> io::Result<()> {
        let mut workers = Workers::default();
        workers.spawn("opspub-fixture-panicked-worker", |_| {
            panic!("synthetic worker failure")
        })?;
        assert!(workers.stop().is_err());
        assert!(workers.stop().is_err());
        assert_eq!(workers.joined, 1);
        assert!(workers.threads.is_empty());
        Ok(())
    }
}
