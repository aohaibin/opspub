use sha2::{Digest, Sha256};
use std::mem::{size_of, size_of_val};
use tauri::{AppHandle, Manager};
use tokio::sync::{oneshot, Semaphore};
use windows::{
    core::{factory, Owned, HRESULT, HSTRING, PCWSTR, PWSTR},
    Security::Credentials::UI::{UserConsentVerificationResult as Consent, UserConsentVerifier},
    Win32::{
        Foundation::{ERROR_CANCELLED, E_ABORT, HANDLE, HWND},
        Security::{
            EqualSid, GetTokenInformation, LookupAccountNameW, SidTypeUser, TokenUser, PSID,
            SECURITY_MAX_SID_SIZE, SID_NAME_USE, TOKEN_QUERY, TOKEN_USER,
        },
        System::{
            RemoteDesktop::{
                ProcessIdToSessionId, WTSActive, WTSClientProtocolType, WTSFreeMemory,
                WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSSessionInfoEx,
                WTSINFOEXW, WTSINFOEX_LEVEL1_W, WTS_SESSIONSTATE_UNLOCK,
            },
            Threading::{GetCurrentProcess, OpenProcessToken},
            WinRT::IUserConsentVerifierInterop,
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    },
};
use windows_future::IAsyncOperation;

use super::{monitor, IdentityError, Instant, Session, WindowStamp};
use IdentityError::{NotInteractive, Unavailable};

// 避免两张同一主窗口的认证提示重叠；并发请求立即失败，不排队补弹。
static PROMPT: Semaphore = Semaphore::const_new(1);

pub(super) async fn verify(
    app: &AppHandle,
    message: String,
    deadline: Instant,
) -> Result<(Session, Instant, Session), IdentityError> {
    let _permit = PROMPT.try_acquire().map_err(|_| IdentityError::Busy)?;
    // 先订阅再取快照；从第一次读取到事务消费都使用同一代次。
    let stamp = observe(app, true).await?;
    let (before, _) = session(app.clone(), stamp).await?;
    let (send, receive) = oneshot::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let start = || {
            let window = main_window(&handle)?;
            let verifier = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()
                .map_err(|_| Unavailable)?;
            stamp.check(monitor::on_main_thread(window, false))?;
            if unsafe { GetForegroundWindow() } != window {
                return Err(NotInteractive);
            }
            if send.is_closed() || Instant::now() >= deadline {
                return Err(IdentityError::Timeout);
            }
            // 只在窗口所属 UI 线程发起请求；不能使用没有 HWND 的 UWP 接口。
            unsafe { verifier.RequestVerificationForWindowAsync(window, &HSTRING::from(message)) }
                .map(Prompt)
                .map_err(prompt_error)
        };
        let result = start();
        let _ = send.send(result);
    })
    .map_err(|_| NotInteractive)?;
    let prompt = receive.await.map_err(|_| Unavailable)??;
    let result = prompt.0.clone().await.map_err(prompt_error)?;
    verify_result(result)?;
    let verified_at = Instant::now();
    let (after, _) = session(app.clone(), stamp).await?;
    Ok((before, verified_at, after))
}

struct Prompt(IAsyncOperation<Consent>);

fn prompt_error(error: windows::core::Error) -> IdentityError {
    if error.code() == E_ABORT || error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
        IdentityError::Canceled
    } else {
        Unavailable
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        // 超时、上层取消、结果通道关闭均丢弃返回路径。系统即使不支持取消，
        // 延迟返回的 Verified 也没有消费者，更不会被下一个请求复用。
        let _ = self.0.Cancel();
    }
}

pub(super) fn verify_result(result: Consent) -> Result<(), IdentityError> {
    match result {
        Consent::Verified => Ok(()),
        Consent::Canceled => Err(IdentityError::Canceled),
        Consent::DeviceBusy => Err(IdentityError::Busy),
        Consent::RetriesExhausted => Err(IdentityError::Rejected),
        _ => Err(Unavailable),
    }
}

fn main_window(app: &AppHandle) -> Result<HWND, IdentityError> {
    let hwnd = app
        .get_webview_window("main")
        .ok_or(NotInteractive)?
        .hwnd()
        .map_err(|_| NotInteractive)?;
    let mut pid = 0;
    if hwnd.0.is_null()
        || unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) } == 0
        || pid != std::process::id()
    {
        return Err(NotInteractive);
    }
    Ok(hwnd)
}

async fn observe(app: &AppHandle, install: bool) -> Result<WindowStamp, IdentityError> {
    let (send, receive) = oneshot::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        if !send.is_closed() {
            let result =
                main_window(&handle).and_then(|window| monitor::on_main_thread(window, install));
            let _ = send.send(result);
        }
    })
    .map_err(|_| NotInteractive)?;
    receive.await.map_err(|_| NotInteractive)?
}

pub(super) async fn session(
    app: AppHandle,
    stamp: WindowStamp,
) -> Result<(Session, Instant), IdentityError> {
    // 域账号解析有可能等待域控。工作线程只取快照，超时后不能自行弹窗或签发证明。
    let snapshot = tokio::task::spawn_blocking(move || {
        let mut console = 0;
        unsafe { ProcessIdToSessionId(std::process::id(), &mut console) }
            .map_err(|_| NotInteractive)?;
        let active = active_console(console)?;
        let subject = verified_subject(&active)?;
        // 防止在域查询等待期间，用户切换或当前交互会话失效。
        let checked_at = Instant::now();
        let current = active_console(console)?;
        if current.LogonTime != active.LogonTime
            || current.UserName != active.UserName
            || current.DomainName != active.DomainName
        {
            return Err(IdentityError::Changed);
        }
        Ok((
            Session {
                stamp,
                console,
                logon_time: current.LogonTime,
                subject,
            },
            checked_at,
        ))
    })
    .await
    .map_err(|_| Unavailable)??;
    stamp.check(observe(&app, false).await)?;
    Ok(snapshot)
}

fn active_console(console: u32) -> Result<WTSINFOEX_LEVEL1_W, IdentityError> {
    if console == 0 || console == u32::MAX || unsafe { WTSGetActiveConsoleSessionId() } != console {
        return Err(NotInteractive);
    }
    // WTSClientProtocolType 为 0 才是本机控制台，不能仅因会话已连接而接受 RDP。
    let mut protocol = PWSTR::null();
    let mut size = 0;
    unsafe {
        WTSQuerySessionInformationW(
            None,
            console,
            WTSClientProtocolType,
            &mut protocol,
            &mut size,
        )
    }
    .map_err(|_| NotInteractive)?;
    if protocol.is_null() {
        return Err(NotInteractive);
    }
    let local = size as usize == size_of::<u16>() && unsafe { protocol.0.read_unaligned() } == 0;
    unsafe { WTSFreeMemory(protocol.0.cast()) };
    if !local {
        return Err(NotInteractive);
    }
    let mut buffer = PWSTR::null();
    let mut length = 0;
    unsafe {
        WTSQuerySessionInformationW(None, console, WTSSessionInfoEx, &mut buffer, &mut length)
    }
    .map_err(|_| NotInteractive)?;
    if buffer.is_null() {
        return Err(NotInteractive);
    }
    // WTSSessionInfoEx 返回独立分配的结构体，不是以零结尾的字符串。
    let info = (length as usize >= size_of::<WTSINFOEXW>())
        .then(|| unsafe { buffer.0.cast::<WTSINFOEXW>().read_unaligned() });
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    let info = info.filter(|info| info.Level == 1).ok_or(NotInteractive)?;
    let active = unsafe { info.Data.WTSInfoExLevel1 };
    validate_console(console, active)
}

pub(super) fn validate_console(
    console: u32,
    active: WTSINFOEX_LEVEL1_W,
) -> Result<WTSINFOEX_LEVEL1_W, IdentityError> {
    if active.SessionId != console
        || active.SessionState != WTSActive
        || active.SessionFlags != WTS_SESSIONSTATE_UNLOCK as i32
        || active.LogonTime <= 0
    {
        return Err(NotInteractive);
    }
    Ok(active)
}

pub(super) fn account_field(field: &[u16]) -> Result<String, IdentityError> {
    let end = field.iter().position(|&c| c == 0).ok_or(NotInteractive)?;
    // WTS 定长字段恰好装满时不能确认未被截断，不得按前缀匹配本机账户。
    if end == 0 || end + 1 == field.len() {
        return Err(NotInteractive);
    }
    let name = String::from_utf16(&field[..end]).map_err(|_| NotInteractive)?;
    if name.contains('\\') {
        return Err(NotInteractive);
    }
    Ok(name)
}

fn verified_subject(active: &WTSINFOEX_LEVEL1_W) -> Result<String, IdentityError> {
    let domain = account_field(&active.DomainName)?;
    let user = account_field(&active.UserName)?;
    let account = HSTRING::from(format!("{domain}\\{user}"));
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / 4];
    let mut bytes = size_of_val(&sid) as u32;
    let mut reference_domain = [0u16; 256];
    let mut chars = reference_domain.len() as u32;
    let mut kind = SID_NAME_USE::default();
    let interactive = PSID(sid.as_mut_ptr().cast());
    // 两个 SID 均由 Windows 写入有足够长度和对齐的本地缓冲区。只在其
    // 生命周期内比较，进程以其他账户 RunAs 时不得借用控制台用户的验证。
    unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            &account,
            Some(interactive),
            &mut bytes,
            Some(PWSTR(reference_domain.as_mut_ptr())),
            &mut chars,
            &mut kind,
        )
        .map_err(|_| NotInteractive)?;
        if kind != SidTypeUser || bytes == 0 || bytes > SECURITY_MAX_SID_SIZE {
            return Err(NotInteractive);
        }
        let mut token = Owned::<HANDLE>::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut *token)
            .map_err(|_| NotInteractive)?;
        #[repr(C)]
        struct TokenBuffer {
            info: TOKEN_USER,
            storage: [u8; SECURITY_MAX_SID_SIZE as usize],
        }
        let mut data = TokenBuffer {
            info: TOKEN_USER::default(),
            storage: [0; SECURITY_MAX_SID_SIZE as usize],
        };
        let mut size = 0;
        GetTokenInformation(
            *token,
            TokenUser,
            Some(std::ptr::addr_of_mut!(data).cast()),
            size_of_val(&data) as u32,
            &mut size,
        )
        .map_err(|_| NotInteractive)?;
        EqualSid(interactive, data.info.User.Sid).map_err(|_| NotInteractive)?;
        let sid_bytes = std::slice::from_raw_parts(interactive.0.cast::<u8>(), bytes as usize);
        let digest = Sha256::new()
            .chain_update(b"opspub:windows-user:v1:")
            .chain_update(sid_bytes)
            .finalize();
        Ok(format!("windows:{digest:x}"))
    }
}
