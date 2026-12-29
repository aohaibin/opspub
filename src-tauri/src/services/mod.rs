pub mod alerts;
pub mod app_logo;
pub mod app_update;
// P2b 接入专用保存入口前不注册任何 IPC，也不允许前端构造认证结果。
#[allow(dead_code)]
pub(super) mod approval_identity;
pub(crate) mod approval_policy;
pub mod audit;
pub mod backup;
pub mod batch;
pub mod config;
pub mod copilot;
pub mod copilot_policy;
pub mod copilot_policy_engine;
pub mod credential;
mod credential_payload;
// 第 36–39 项接入前，生命周期服务只供宿主侧隔离验证使用。
#[allow(dead_code)]
pub(crate) mod database_agent;
pub mod database_connection;
#[allow(dead_code)]
pub(crate) mod database_connection_ref;
pub mod database_driver;
pub mod deployment;
pub mod device_channel;
pub mod inspection;
pub mod mcp;
pub mod mobile_companion;
pub(crate) mod mysql_compat;
pub mod model_service;
pub mod policy;
pub mod remote_desktop;
pub mod resource_connection;
pub mod sensitive;
pub mod server;
pub mod server_form;
// 内部契约由后续凭据门禁批调用。
#[allow(dead_code)]
pub(crate) mod server_identity;
pub mod server_import;
pub mod server_transport;
pub mod sftp;
// 42E3 先提供只读门禁，生产消费者随重绑流程接入。
#[allow(dead_code)]
pub(crate) mod ssh_credentials;
pub mod terminal;
pub mod workbench;
