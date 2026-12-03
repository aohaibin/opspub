use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
};

use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;

pub(super) trait Store {
    fn create(&mut self) -> io::Result<()>;
    fn delete(&mut self) -> u32;
    fn read(&mut self) -> u32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Attempt {
    pub(super) delete_code: u32,
    pub(super) read_code: u32,
}

pub(super) fn with_credential(
    store: impl Store,
    recovery: &Path,
    target: &str,
    observe: impl FnOnce() -> io::Result<()>,
    report: impl FnOnce(&[Attempt]) -> io::Result<()>,
) -> io::Result<()> {
    // 先持久化仅含本轮目标的记录。记录独立于 stdout 和后续卸载的临时安装目录。
    let mut record = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(recovery)?;
    let prepared = writeln!(
        record,
        "target={target}\ncredential_type=generic\npersist=session"
    )
    .and_then(|()| record.sync_all());
    drop(record);
    if let Err(error) = prepared {
        fs::remove_file(recovery)?;
        return Err(error);
    }

    let mut pending = Pending {
        store,
        recovery,
        armed: false,
    };
    if let Err(error) = pending.store.create() {
        fs::remove_file(recovery)?;
        return Err(error);
    }
    // 创建成功后立即接管清理责任，中间没有可失败的输出或探针调用。
    pending.armed = true;
    let observed = observe();
    let attempts = pending.clean_up();
    let cleanup = pending.confirm(&attempts);
    let logged = report(&attempts);
    cleanup.and(observed).and(logged)
}

struct Pending<'a, S: Store> {
    store: S,
    recovery: &'a Path,
    armed: bool,
}

impl<S: Store> Pending<'_, S> {
    fn clean_up(&mut self) -> Vec<Attempt> {
        let mut attempts = Vec::with_capacity(2);
        for _ in 0..2 {
            let delete_code = self.store.delete();
            // 任何删除结果都要复读，包括删除 API 返回成功或目标不存在。
            let read_code = self.store.read();
            attempts.push(Attempt {
                delete_code,
                read_code,
            });
            if read_code == ERROR_NOT_FOUND {
                break;
            }
        }
        self.armed = false;
        attempts
    }

    fn confirm(&self, attempts: &[Attempt]) -> io::Result<()> {
        if attempts
            .last()
            .is_some_and(|attempt| attempt.read_code == ERROR_NOT_FOUND)
        {
            fs::remove_file(self.recovery)
        } else {
            Err(io::Error::other(format!(
                "exact credential cleanup unconfirmed, recovery record {:?}, attempts {attempts:?}",
                self.recovery
            )))
        }
    }
}

impl<S: Store> Drop for Pending<'_, S> {
    fn drop(&mut self) {
        if self.armed {
            let attempts = self.clean_up();
            let _ = self.confirm(&attempts);
        }
    }
}

#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
