use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use dashmap::DashMap;
use ssh2::{Channel, Session};
use tauri::{AppHandle, Emitter};

use crate::database::Database;
use crate::error::AppError;
use crate::models::{
    TerminalOpenRequest, TerminalOutputEvent, TerminalSessionInfo, TerminalStatusEvent,
};
use crate::services::server::ServerService;

pub const TERMINAL_OUTPUT_EVENT: &str = "terminal-output";
pub const TERMINAL_STATUS_EVENT: &str = "terminal-status";

enum TerminalControl {
    Input(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Close,
}

/// 交互式 SSH 会话注册表。注册表只保存控制通道，不保存任何认证凭据。
pub struct TerminalManager {
    sessions: Arc<DashMap<String, mpsc::Sender<TerminalControl>>>,
    session_info: Arc<DashMap<String, TerminalSessionInfo>>,
    server_sessions: Arc<DashMap<i64, String>>,
    sequence: AtomicU64,
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self {
            sessions: Arc::new(DashMap::new()),
            session_info: Arc::new(DashMap::new()),
            server_sessions: Arc::new(DashMap::new()),
            sequence: AtomicU64::new(1),
        }
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        // 兜底处理非标准退出路径，正常关闭按钮/托盘退出会提前调用 close_all。
        self.close_all();
    }
}

impl TerminalManager {
    pub fn open(
        &self,
        app: AppHandle,
        db: &Database,
        request: TerminalOpenRequest,
    ) -> Result<TerminalSessionInfo, AppError> {
        // 一个服务器只复用一条终端会话。这样从服务器列表重复点击、或切换菜单回来，
        // 都不会重新握手、重复弹出 SSH 验证框。
        if let Some(existing_id) = self
            .server_sessions
            .get(&request.server_id)
            .map(|id| id.clone())
        {
            if let Some(existing) = self.session_info.get(&existing_id) {
                if existing.status == "connected" || existing.status == "connecting" {
                    return Ok(existing.clone());
                }
            }
            self.server_sessions.remove(&request.server_id);
        }

        let keepalive_seconds = db
            .get_config("ui.terminal_keepalive_seconds")?
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| matches!(value, 0 | 15 | 30 | 60))
            .unwrap_or(15);
        // 沿用 IPC 请求结构，交互式终端只使用按当前路由绑定的认证材料。
        let server_id = request.server_id;
        let session = ServerService::connect_bound_terminal(db, server_id)?;
        let mut channel = session
            .channel_session()
            .map_err(|error| AppError::Custom(format!("创建 SSH 终端通道失败: {error}")))?;
        channel
            .request_pty("xterm-256color", None, Some((120, 32, 0, 0)))
            .map_err(|error| AppError::Custom(format!("申请远程 PTY 失败: {error}")))?;
        channel
            .shell()
            .map_err(|error| AppError::Custom(format!("启动远程 Shell 失败: {error}")))?;
        // 保持空闲 SSH 会话存活，避免服务端空闲超时后用户下一次按键才发现断线。
        // keepalive_send 在工作线程中处理，不阻塞 Tauri IPC。
        session.set_keepalive(keepalive_seconds > 0, keepalive_seconds);
        session.set_blocking(false);

        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let session_id = format!(
            "term-{}-{}-{}",
            server_id,
            chrono::Utc::now().timestamp_millis(),
            sequence
        );
        let info = TerminalSessionInfo {
            session_id: session_id.clone(),
            server_id,
            status: "connected".into(),
            started_at: chrono::Local::now().to_rfc3339(),
            output: String::new(),
            output_sequence: 0,
            message: "SSH 终端已连接".into(),
        };
        let (sender, receiver) = mpsc::channel();
        self.sessions.insert(session_id.clone(), sender);
        self.session_info.insert(session_id.clone(), info.clone());
        self.server_sessions.insert(server_id, session_id.clone());

        let registry = Arc::clone(&self.sessions);
        let session_info = Arc::clone(&self.session_info);
        let server_sessions = Arc::clone(&self.server_sessions);
        let worker_id = session_id.clone();
        thread::Builder::new()
            .name(format!("ssh-{worker_id}"))
            .spawn(move || {
                run_terminal(
                    app,
                    registry,
                    session_info,
                    server_sessions,
                    worker_id,
                    server_id,
                    session,
                    channel,
                    receiver,
                    keepalive_seconds,
                )
            })
            .map_err(|error| {
                self.sessions.remove(&session_id);
                self.session_info.remove(&session_id);
                self.server_sessions.remove(&server_id);
                AppError::Custom(format!("启动 SSH 终端线程失败: {error}"))
            })?;

        Ok(info)
    }

    pub fn write(&self, session_id: &str, data: String) -> Result<(), AppError> {
        if data.is_empty() {
            return Ok(());
        }
        self.send(session_id, TerminalControl::Input(data.into_bytes()))
    }

    pub fn resize(&self, session_id: &str, cols: u32, rows: u32) -> Result<(), AppError> {
        if !(2..=500).contains(&cols) || !(1..=300).contains(&rows) {
            return Err(AppError::InvalidInput(format!(
                "终端尺寸无效: {cols}x{rows}"
            )));
        }
        self.send(session_id, TerminalControl::Resize { cols, rows })
    }

    pub fn close(&self, session_id: &str) -> Result<(), AppError> {
        // 先把会话标记为 closing 并解除服务器映射，再发送关闭信号。
        // 这样用户关闭后立即重新连接时不会短暂复用旧 PTY；旧线程收尾时
        // 也不会误删随后创建的新会话映射。
        let server_id = self.session_info.get_mut(session_id).and_then(|mut info| {
            if info.status == "closed" || info.status == "error" {
                return None;
            }
            info.status = "closing".into();
            info.message = "正在关闭 SSH 终端".into();
            Some(info.server_id)
        });
        if let Some(server_id) = server_id {
            remove_server_mapping_if_matches(&self.server_sessions, server_id, session_id);
        }

        if let Some(sender) = self.sessions.get(session_id) {
            sender
                .send(TerminalControl::Close)
                .map_err(|_| AppError::Custom("终端会话已经结束".into()))?;
        }
        Ok(())
    }

    /// 返回当前进程仍保持的所有会话及离线期间缓存的输出。
    pub fn list(&self) -> Vec<TerminalSessionInfo> {
        self.session_info
            .iter()
            .map(|item| item.value().clone())
            .collect()
    }

    /// 应用退出前发送关闭信号。即使进程随后立即退出，SSH Session 被丢弃也会主动断开 TCP。
    pub fn close_all(&self) {
        let ids: Vec<String> = self
            .sessions
            .iter()
            .map(|item| item.key().clone())
            .collect();
        for id in ids {
            let _ = self.close(&id);
        }
    }

    fn send(&self, session_id: &str, control: TerminalControl) -> Result<(), AppError> {
        let sender = self
            .sessions
            .get(session_id)
            .ok_or_else(|| AppError::NotFound("终端会话不存在或已经结束".into()))?;
        sender
            .send(control)
            .map_err(|_| AppError::Custom("终端会话已经结束".into()))
    }
}

fn run_terminal(
    app: AppHandle,
    registry: Arc<DashMap<String, mpsc::Sender<TerminalControl>>>,
    session_info: Arc<DashMap<String, TerminalSessionInfo>>,
    server_sessions: Arc<DashMap<i64, String>>,
    session_id: String,
    server_id: i64,
    session: Session,
    mut channel: Channel,
    receiver: mpsc::Receiver<TerminalControl>,
    keepalive_seconds: u32,
) {
    emit_status(&app, &session_id, "connected", "SSH 终端已连接");
    let mut pending = VecDeque::<u8>::new();
    // libssh2 在非阻塞模式下返回 EAGAIN 时，下一次 write 必须收到完全相同
    // 的 buffer 指针和长度。把正在重试的数据从 pending 中移出，避免高频
    // Backspace 输入导致 VecDeque 扩容/整理后改变指针，进而触发 transport read。
    let mut pending_write: Option<Vec<u8>> = None;
    let mut stdout = [0_u8; 8192];
    let mut stderr = [0_u8; 4096];
    let mut stderr_stream = channel.stderr();
    // 非阻塞 SSH 会话在网络暂时不可写/不可读时会返回 EAGAIN 或 socket
    // timeout。尺寸变化也不能丢弃，否则下一次按键期间可能把临时状态误判为断线。
    let mut pending_resize: Option<(u32, u32)> = None;
    let mut close_requested = false;
    let mut failure_message = None;
    let mut last_keepalive = std::time::Instant::now();
    let keepalive_interval = Duration::from_secs(u64::from(keepalive_seconds));
    // libssh2 在非阻塞模式下写入前会主动读取窗口更新。Windows 的 socket
    // 暂时超时会被包装成 "Failure while draining incoming flow"，这不是断线，
    // 不能因为一次按键恰好撞上该窗口就结束整个会话。
    let mut transient_io_failures = 0_u16;

    while !close_requested {
        loop {
            match receiver.try_recv() {
                Ok(TerminalControl::Input(data)) => pending.extend(data),
                Ok(TerminalControl::Resize { cols, rows }) => {
                    // ResizeObserver 可能在一次布局变化中连续发出多次事件，
                    // 只保留最新尺寸，等 SSH 通道可写时再提交。
                    pending_resize = Some((cols, rows));
                }
                Ok(TerminalControl::Close) | Err(mpsc::TryRecvError::Disconnected) => {
                    close_requested = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }

        if pending_write.is_none() && !pending.is_empty() {
            pending_write = Some(pending.drain(..).collect());
        }

        // 必须优先完成上一次 EAGAIN 的 write。期间不调用会产生其他 SSH
        // 出站数据的 resize/keepalive，也不调用 flush（flush 会丢弃尚未
        // 读取的远端输出），保证 libssh2 的同一 buffer 合同不被破坏。
        let mut write_blocked = false;
        if let Some(buffer) = pending_write.as_mut() {
            match channel.write(buffer.as_slice()) {
                Ok(0) => write_blocked = true,
                Ok(written) => {
                    transient_io_failures = 0;
                    buffer.drain(..written);
                    if buffer.is_empty() {
                        pending_write = None;
                    }
                }
                Err(error) if is_retryable_io(&error) => {
                    // 短暂的入站窗口排空失败稍后重试；连续多次都失败才认为
                    // 连接确实不可用，避免真实断线时工作线程永久空转。
                    transient_io_failures = transient_io_failures.saturating_add(1);
                    write_blocked = true;
                    if transient_io_failures >= 250 {
                        failure_message = Some(format!("写入 SSH 终端持续失败: {error}"));
                        break;
                    }
                }
                Err(error) => {
                    failure_message = Some(format!("写入 SSH 终端失败: {error}"));
                    break;
                }
            }
        }
        if !write_blocked && pending_write.is_none() {
            if let Some((cols, rows)) = pending_resize {
                match channel.request_pty_size(cols, rows, None, None) {
                    Ok(()) => pending_resize = None,
                    Err(error) if is_retryable_ssh_error(&error) => {}
                    Err(error) => {
                        // 部分 SSH 服务端不支持运行时调整 PTY 尺寸；这是显示能力
                        // 降级，不是会话故障，不能因为它关闭用户正在使用的终端。
                        log::warn!("调整 SSH 终端尺寸失败，保持当前会话: {error}");
                        pending_resize = None;
                    }
                }
            }

            if keepalive_seconds > 0 && last_keepalive.elapsed() >= keepalive_interval {
                match session.keepalive_send() {
                    Ok(_) => last_keepalive = std::time::Instant::now(),
                    // 非阻塞模式下 keepalive 也可能返回 EAGAIN。更新时间戳后
                    // 再等待下一周期，避免在 socket 暂不可写时忙循环占满线程。
                    Err(error) if is_retryable_ssh_error(&error) => {
                        last_keepalive = std::time::Instant::now();
                    }
                    Err(error) => {
                        failure_message = Some(format!("SSH 终端保活失败: {error}"));
                        break;
                    }
                }
            }
        }

        let mut received_output = false;
        match channel.read(&mut stdout) {
            Ok(0) => {}
            Ok(size) => {
                received_output = true;
                publish_output(&app, &session_info, &session_id, &stdout[..size]);
            }
            Err(error) if is_retryable_io(&error) => {}
            Err(error) => {
                failure_message = Some(format!("读取 SSH 终端输出失败: {error}"));
                break;
            }
        }

        match stderr_stream.read(&mut stderr) {
            Ok(0) => {}
            Ok(size) => {
                received_output = true;
                publish_output(&app, &session_info, &session_id, &stderr[..size]);
            }
            Err(error) if is_retryable_io(&error) => {}
            Err(error) => {
                failure_message = Some(format!("读取 SSH 终端错误输出失败: {error}"));
                break;
            }
        }

        if channel.eof() {
            break;
        }
        if !received_output {
            thread::sleep(Duration::from_millis(
                if pending.is_empty() && pending_write.is_none() && pending_resize.is_none() {
                    12
                } else {
                    4
                },
            ));
        }
    }

    session.set_blocking(true);
    session.set_timeout(1_000);
    let _ = channel.send_eof();
    let _ = channel.close();
    let _ = channel.wait_close();
    registry.remove(&session_id);
    remove_server_mapping_if_matches(&server_sessions, server_id, &session_id);

    if let Some(message) = failure_message {
        update_session(&session_info, &session_id, "error", &message);
        emit_status(&app, &session_id, "error", &message);
    } else {
        update_session(
            &session_info,
            &session_id,
            "closed",
            "SSH 终端已断开",
        );
        emit_status(&app, &session_id, "closed", "SSH 终端已断开");
    }
    session_info.remove(&session_id);
}

fn remove_server_mapping_if_matches(
    server_sessions: &DashMap<i64, String>,
    server_id: i64,
    session_id: &str,
) {
    server_sessions.remove_if(&server_id, |_server_id, mapped| mapped == session_id);
}

fn append_output(info: &mut TerminalSessionInfo, data: &str) -> u64 {
    // 文本与序号在同一条会话记录的写锁内更新，快照不会读到不一致的覆盖边界。
    info.output.push_str(data);
    if info.output.len() > 750_000 {
        let mut start = info.output.len() - 600_000;
        while !info.output.is_char_boundary(start) {
            start += 1;
        }
        info.output.drain(..start);
    }
    info.output_sequence += 1;
    info.output_sequence
}

fn update_session(
    info: &DashMap<String, TerminalSessionInfo>,
    session_id: &str,
    status: &str,
    message: &str,
) {
    if let Some(mut item) = info.get_mut(session_id) {
        item.status = status.to_string();
        item.message = message.to_string();
    }
}

fn is_retryable_io(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    ) {
        return true;
    }

    let message = error.to_string().to_ascii_lowercase();
    message.contains("would block")
        || message.contains("eagain")
        || message.contains("timeout")
        || message.contains("timed out")
        || message.contains("window full")
        || message.contains("window exceeded")
        || message.contains("failure while draining incoming flow")
}

fn is_retryable_ssh_error(error: &ssh2::Error) -> bool {
    let message = error.message().to_ascii_lowercase();
    message.contains("would block")
        || message.contains("eagain")
        || message.contains("timeout")
        || message.contains("timed out")
        || message.contains("window full")
        || message.contains("window exceeded")
}

fn publish_output(
    app: &AppHandle,
    sessions: &DashMap<String, TerminalSessionInfo>,
    session_id: &str,
    bytes: &[u8],
) {
    let data = String::from_utf8_lossy(bytes);
    let Some(sequence) = sessions
        .get_mut(session_id)
        .map(|mut info| append_output(&mut info, &data))
    else {
        return;
    };
    let payload = TerminalOutputEvent {
        session_id: session_id.to_string(),
        data: data.into_owned(),
        sequence,
    };
    if let Err(error) = app.emit(TERMINAL_OUTPUT_EVENT, payload) {
        log::warn!("推送终端输出失败 (session={}): {}", session_id, error);
    }
}

fn emit_status(app: &AppHandle, session_id: &str, status: &str, message: &str) {
    let payload = TerminalStatusEvent {
        session_id: session_id.to_string(),
        status: status.to_string(),
        message: message.to_string(),
    };
    if let Err(error) = app.emit(TERMINAL_STATUS_EVENT, payload) {
        log::warn!("推送终端状态失败 (session={}): {}", session_id, error);
    }
}

#[cfg(test)]
mod tests {
    use super::{append_output, is_retryable_io, is_retryable_ssh_error};
    use crate::models::{TerminalOutputEvent, TerminalSessionInfo};
    use ssh2::{Error, ErrorCode};
    use std::io::{Error as IoError, ErrorKind};

    #[test]
    fn output_snapshot_keeps_its_sequence_after_history_is_trimmed() -> Result<(), serde_json::Error> {
        let mut session = TerminalSessionInfo {
            session_id: "term-test".into(),
            server_id: 101,
            status: "connected".into(),
            started_at: String::new(),
            output: String::new(),
            output_sequence: 0,
            message: String::new(),
        };
        assert_eq!(append_output(&mut session, &"h".repeat(700_000)), 1);
        assert_eq!(append_output(&mut session, &"界".repeat(30_000)), 2);
        assert!(session.output.len() <= 600_000);
        assert!(session.output.ends_with('界'));
        let sequence = append_output(&mut session, "new");
        let event = TerminalOutputEvent {
            session_id: session.session_id.clone(),
            data: "new".into(),
            sequence,
        };
        let snapshot_json = serde_json::to_value(&session)?;
        let event_json = serde_json::to_value(&event)?;
        assert_eq!(snapshot_json["outputSequence"], 3);
        assert_eq!(event_json["sequence"], snapshot_json["outputSequence"]);
        assert!(session.output.ends_with("new"));
        Ok(())
    }

    #[test]
    fn socket_timeout_is_retryable_for_nonblocking_pty() {
        assert!(is_retryable_io(&IoError::new(
            ErrorKind::Other,
            "socket timeout"
        )));
        assert!(is_retryable_io(&IoError::new(
            ErrorKind::TimedOut,
            "timed out"
        )));
    }

    #[test]
    fn eagain_is_retryable_for_resize_requests() {
        let error = Error::new(ErrorCode::Session(-37), "operation would block");
        assert!(is_retryable_ssh_error(&error));
    }

    #[test]
    fn connection_errors_are_not_hidden_as_transient() {
        assert!(!is_retryable_io(&IoError::new(
            ErrorKind::BrokenPipe,
            "socket disconnected",
        )));
        assert!(!is_retryable_io(&IoError::new(
            ErrorKind::Other,
            "transport read",
        )));
    }

    #[test]
    fn libssh2_incoming_flow_timeout_is_retried() {
        // libssh2-sys reports a temporary non-blocking socket timeout with this
        // wrapper text when channel.write drains pending window updates.
        assert!(is_retryable_io(&IoError::new(
            ErrorKind::Other,
            "Failure while draining incoming flow",
        )));
    }
}
