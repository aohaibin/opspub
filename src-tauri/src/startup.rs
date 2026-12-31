//! 启动阶段不能依赖 WebView，且不能把可能包含数据或路径的底层错误直接展示或写入日志。
use crate::error::AppError;
use std::io::Write;

pub(super) const DATA_DIR: &str = "无法访问应用数据目录，请检查磁盘空间和当前用户的读写权限。";

pub(super) fn database_message(error: &AppError) -> String {
    match error {
        AppError::DatabaseTooNew { .. } => error.to_string(),
        AppError::Database(e) => format!(
            "本机数据库打开或升级失败（{:?}）。请检查磁盘空间、文件占用和读写权限。请勿删除数据。",
            e.sqlite_error_code()
                .unwrap_or(rusqlite::ErrorCode::Unknown)
        ),
        _ => "本机数据库初始化失败，请保留原始数据并联系支持人员。".into(),
    }
}

#[cfg(any(windows, test))]
fn append_log(dir: &std::path::Path, message: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("startup.log"))?;
    writeln!(
        file,
        "{} OpsPub {}: {message}",
        chrono::Utc::now().to_rfc3339(),
        env!("CARGO_PKG_VERSION")
    )?;
    file.sync_data()
}

pub(super) fn fail(message: &str) -> ! {
    log::error!("OpsPub 启动失败：{message}");
    log::logger().flush();
    let _ = writeln!(std::io::stderr(), "OpsPub 启动失败：{message}");
    #[cfg(windows)]
    {
        use windows::core::{w, PCWSTR};
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        // 插件初始化失败时也保留一份独立的启动记录。日志不可写仍要弹窗。
        if let Some(root) = std::env::var_os("LOCALAPPDATA") {
            let dir = std::path::PathBuf::from(root)
                .join("com.opsentr.yunwei")
                .join("logs");
            let _ = append_log(&dir, message);
        }
        let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
        // SAFETY: text 以 NUL 结尾，在同步消息框返回前一直有效。
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                w!("OpsPub 启动失败"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    #[test]
    fn startup_log_omits_raw_error_and_appends() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let message = database_message(&AppError::Custom("private-value".into()));
        append_log(dir.path(), &message).expect("first log");
        append_log(dir.path(), &message).expect("second log");
        let text = std::fs::read_to_string(dir.path().join("startup.log")).expect("read log");
        assert!(!text.contains("private-value"));
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn startup_reopens_current_and_rejects_future_without_modifying_file() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().join("app.db");
        let name = path.to_str().expect("test path");
        drop(Database::init(name).expect("fresh install"));
        drop(Database::init(name).expect("reopen"));
        let conn = rusqlite::Connection::open(&path).expect("fixture");
        let current: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .expect("current");
        assert!(current >= 33);
        conn.execute_batch("PRAGMA journal_mode=DELETE; CREATE TABLE sentinel(id INTEGER); INSERT INTO sentinel VALUES(1);").expect("fixture data");
        conn.pragma_update(None, "user_version", current + 1)
            .expect("future");
        drop(conn);
        let before = std::fs::read(&path).expect("before");
        let error = Database::init(name).err().expect("must reject");
        assert!(
            matches!(error, AppError::DatabaseTooNew {actual,supported} if actual == current+1 && supported == current)
        );
        let message = database_message(&error);
        assert!(
            message.contains(&(current + 1).to_string()) && message.contains(&current.to_string())
        );
        assert!(message.contains("不要删除"));
        assert!(std::fs::read(&path).expect("after") == before);
    }
}
