use crate::database::Database;
use crate::services::database_connection::MinioBrowses;
use crate::services::database_connection::MongoExports;
use crate::services::mcp::McpServerManager;
use crate::services::sftp::SftpManager;
use crate::services::terminal::TerminalManager;
use std::sync::Arc;

use ai_profile::client::Verifier;

/// 应用全局状态，通过 tauri::State 注入到 Command 中
pub struct AppState {
    // 异步适配器在阻塞线程复核同一份已保存连接，不能重新打开另一份 SQLite。
    pub db: Arc<Database>,
    pub minio_browses: MinioBrowses,
    pub mongo_exports: MongoExports,
    pub terminals: TerminalManager,
    pub sftps: SftpManager,
    pub mcp: McpServerManager,
    pub verifier: Verifier,
    pub device_channel: Arc<crate::services::device_channel::DeviceChannelManager>,
}

impl AppState {
    pub fn new(db: Database, verifier: Verifier) -> Self {
        Self {
            db: Arc::new(db),
            minio_browses: MinioBrowses::default(),
            mongo_exports: MongoExports::default(),
            terminals: TerminalManager::default(),
            sftps: SftpManager::default(),
            mcp: McpServerManager::default(),
            verifier,
            device_channel: Arc::new(
                crate::services::device_channel::DeviceChannelManager::default(),
            ),
        }
    }
}
