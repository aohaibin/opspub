use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum RemoteDatabaseFailure {
    #[error("远程数据库拒绝认证")]
    Authentication,
    #[error("远程数据库 SSH 连接已中断")]
    Interrupted,
    #[error("远程数据库 SSH 操作超时")]
    Timeout,
    #[error("远程数据库客户端执行失败，原因未确定")]
    UnknownCliExit,
    #[error("远端 redis-cli 不支持 --json。请升级到支持该选项的版本后重新搜索。")]
    RedisJsonUnsupported,
    #[error("远程数据库 SSH 通道操作失败，原因未确定")]
    UnknownTransport,
}

impl RemoteDatabaseFailure {
    pub fn code(self) -> &'static str {
        match self {
            Self::Authentication => "RESOURCE_AUTH_REQUIRED",
            Self::Interrupted => "RESOURCE_CONNECTION_INTERRUPTED",
            Self::Timeout => "RESOURCE_CONNECT_TIMEOUT",
            Self::UnknownCliExit => "RESOURCE_CLI_UNKNOWN",
            Self::RedisJsonUnsupported => "DRIVER_MISSING",
            Self::UnknownTransport => "RESOURCE_SSH_UNKNOWN",
        }
    }
}

/// 应用统一错误类型（内部使用）
#[derive(Debug, Error)]
pub enum AppError {
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("数据库错误: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("本机数据库版本为 {actual}，此版本最多支持 {supported}。请安装支持该数据库的新版本，不要删除或降级数据。")]
    DatabaseTooNew { actual: i32, supported: i32 },

    #[error("JSON 解析错误: {0}")]
    Json(#[from] serde_json::Error),

    #[error("未找到: {0}")]
    NotFound(String),

    #[error("参数无效: {0}")]
    InvalidInput(String),

    #[error("{0}")]
    ResourceUnsupported(String),

    #[error("{0}")]
    ResourceInvalidConfig(String),

    #[error("{0}")]
    ResourceAuthRequired(String),

    #[error("等待读取本地保存的数据库连接超时")]
    SavedConnectionReadTimeout,

    #[error(transparent)]
    RemoteDatabase(#[from] RemoteDatabaseFailure),

    #[error("SSH 凭据需重新绑定")]
    SshCredentialRebindRequired,

    #[error("远程上传目标已存在：{0}")]
    SftpUploadConflict(String),

    #[error("{0}")]
    Custom(String),
}

/// 结构化错误响应（传递给前端）
///
/// 前端可通过 `code` 字段做精细错误处理：
/// ```typescript
/// try { await invoke("get_config", { key }); }
/// catch (e) {
///   const err = JSON.parse(e as string);
///   if (err.code === "NOT_FOUND") { /* 特定处理 */ }
/// }
/// ```
#[derive(Debug, Serialize)]
pub struct CommandError {
    /// 错误码（大写蛇形：IO_ERROR, DATABASE_ERROR, NOT_FOUND, INVALID_INPUT, INTERNAL）
    pub code: String,
    /// 用户友好的错误信息
    pub message: String,
}

impl From<AppError> for CommandError {
    fn from(err: AppError) -> Self {
        let code = match &err {
            AppError::Io(_) => "IO_ERROR",
            AppError::Database(_) => "DATABASE_ERROR",
            AppError::DatabaseTooNew { .. } => "DATABASE_TOO_NEW",
            AppError::Json(_) => "JSON_ERROR",
            AppError::NotFound(_) => "NOT_FOUND",
            AppError::InvalidInput(_) => "INVALID_INPUT",
            AppError::ResourceUnsupported(_) => "RESOURCE_UNSUPPORTED",
            AppError::ResourceInvalidConfig(_) => "RESOURCE_INVALID_CONFIG",
            AppError::ResourceAuthRequired(_) => "RESOURCE_AUTH_REQUIRED",
            AppError::SavedConnectionReadTimeout => "RESOURCE_CONNECT_TIMEOUT",
            AppError::RemoteDatabase(failure) => failure.code(),
            AppError::SshCredentialRebindRequired => "SSH_CREDENTIAL_REBIND_REQUIRED",
            AppError::SftpUploadConflict(_) => "SFTP_UPLOAD_CONFLICT",
            AppError::Custom(_) => "INTERNAL",
        };
        CommandError {
            code: code.to_string(),
            message: err.to_string(),
        }
    }
}

/// 让 Tauri Command 能直接使用 CommandError 作为错误类型
/// Tauri 要求错误类型实现 Into<InvokeError>，序列化为 JSON 字符串传递给前端
impl From<CommandError> for String {
    fn from(err: CommandError) -> String {
        // 用 unwrap_or 而非 unwrap_or_else：兜底值是已有字段、不是惰性计算，
        // 包一层闭包对性能无益，反而触发 clippy::unnecessary_lazy_evaluations
        serde_json::to_string(&err).unwrap_or(err.message)
    }
}

/// 保留 AppError -> String 的转换（向后兼容）
impl From<AppError> for String {
    fn from(err: AppError) -> String {
        let cmd_err: CommandError = err.into();
        cmd_err.into()
    }
}
