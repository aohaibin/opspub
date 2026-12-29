//! 主窗口上的进程内失效标记。通知只撤销，不会凭消息创建任何授权。
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::RemoteDesktop::{
        WTSGetActiveConsoleSessionId, WTSRegisterSessionNotification,
        WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    },
    UI::{
        Shell::{DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
            SIZE_MINIMIZED, WM_CLOSE, WM_DESTROY, WM_NCDESTROY, WM_POWERBROADCAST, WM_SHOWWINDOW,
            WM_SIZE, WM_WTSSESSION_CHANGE,
        },
    },
};

use super::{IdentityError, Session, WindowStamp};

// 只允许 Tauri 主窗口所属线程安装和摘除。无需把回调指针指向任何请求对象，
// 即使调用者已经取消或窗口关闭，通知也不会访问已释放的内存。
static WATCH: Observer = Observer::new();
const HOOK: usize = 1;

pub(super) struct Observer {
    owner: AtomicUsize,
    generation: AtomicU64,
}

impl Observer {
    pub(super) const fn new() -> Self {
        Self {
            owner: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
        }
    }

    pub(super) fn arm(&self, window: usize) {
        self.generation.fetch_add(1, SeqCst);
        self.owner.store(window, SeqCst);
    }

    pub(super) fn note(&self, message: u32, param: usize) {
        match message {
            WM_DESTROY | WM_NCDESTROY => self.owner.store(0, SeqCst),
            WM_SHOWWINDOW if param != 0 => return,
            WM_SIZE if param != SIZE_MINIMIZED as usize => return,
            WM_WTSSESSION_CHANGE | WM_SHOWWINDOW | WM_SIZE | WM_POWERBROADCAST | WM_CLOSE => {}
            _ => return,
        }
        self.generation.fetch_add(1, SeqCst);
    }

    pub(super) fn stamp(&self, window: usize) -> Result<WindowStamp, IdentityError> {
        if window == 0 || self.owner.load(SeqCst) != window {
            return Err(IdentityError::Unavailable);
        }
        Ok(WindowStamp {
            window,
            generation: self.generation.load(SeqCst),
        })
    }
}

unsafe extern "system" fn observe(
    window: HWND,
    message: u32,
    param: WPARAM,
    value: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    WATCH.note(message, param.0);
    if message == WM_NCDESTROY {
        let _ = unsafe { WTSUnRegisterSessionNotification(window) };
        let _ = unsafe { RemoveWindowSubclass(window, Some(observe), HOOK) };
    }
    unsafe { DefSubclassProc(window, message, param, value) }
}

/// 只在窗口所属线程调用。中途丢失监听不能自动重新安装来延续原证明。
pub(super) fn on_main_thread(window: HWND, install: bool) -> Result<WindowStamp, IdentityError> {
    let owner = window.0 as usize;
    if !unsafe { GetWindowSubclass(window, Some(observe), HOOK, None) }.as_bool() {
        if !install || WATCH.owner.load(SeqCst) != 0 {
            WATCH.note(WM_DESTROY, 0);
            return Err(IdentityError::Unavailable);
        }
        unsafe { WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) }
            .map_err(|_| IdentityError::Unavailable)?;
        if !unsafe { SetWindowSubclass(window, Some(observe), HOOK, 0) }.as_bool() {
            let _ = unsafe { WTSUnRegisterSessionNotification(window) };
            return Err(IdentityError::Unavailable);
        }
        WATCH.arm(owner);
    }
    WATCH.stamp(owner)
}

/// 消费时只做本地即时检查；耗时的 WTS 查询、域账号解析和 UI 消息往返均在事务外。
pub(super) fn current(session: &Session) -> Result<WindowStamp, IdentityError> {
    let window = HWND(session.stamp.window as *mut _);
    let mut owner = 0;
    if unsafe { WTSGetActiveConsoleSessionId() } != session.console
        || unsafe { GetForegroundWindow() } != window
        || unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) } == 0
        || owner != std::process::id()
        || !unsafe { IsWindowVisible(window) }.as_bool()
        || unsafe { IsIconic(window) }.as_bool()
    {
        return Err(IdentityError::NotInteractive);
    }
    WATCH.stamp(session.stamp.window)
}
