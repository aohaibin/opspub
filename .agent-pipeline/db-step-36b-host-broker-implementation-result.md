# 36B-Host-Architecture 实施结果

Rust 宿主 Broker 合成契约已实现。最终定向测试 95 项通过，其中 12 项为新增 Broker 测试，53 项为 Host-A 至 Host-F 回归。库编译和本批 Rust 文件格式检查通过。

## 契约与实现选择

- Broker 只接受最多 4 KiB 的 JSON 请求，字段限定为 `connection_ref`、五种只读动作之一、结构化目标及可选页大小。宿主使用 Host-A 冻结的授权签发引用，通过 Host-B 的会话、传输、请求 ID 和一次性消费边界执行。跨连接、错目标、错动作和错页大小在读取凭据前拒绝。正确认领后即使认证、执行或投影失败，原引用也无法重放。
- 在 Host-C 的宿主锁内注入 `CredentialProvider`，分别检查配置代次和凭据代次，再读取预期代次的材料。`ConnectionAdapter` 只在宿主内借用材料，并接收已核验的冻结读范围。结果交付前复核会话、预算及代次。凭据轮换或预算耗尽发生在回调期间时，丢弃结果。Host-F 继续调用原有合成执行入口。
- Agent 结果采用保守投影。列表仅返回授权范围内的计数，行仅返回列数、空值和遮盖标记。敏感标记出现在结果、列或单元格时拒绝整份结果，目标、动作或行列形状错配也拒绝。限制为请求页大小及宿主上限、32 列、每个文本单元格 1 KiB、每页原始行正文 64 KiB、紧凑 JSON 成功响应 16 KiB。错误仅含稳定代码及可取得的宿主请求 ID。已回收的引用与不存在或已使用的引用共用 `reference_unavailable`。
- 本批 Broker 处理首屏。续页沿用 Host-F 的宿主游标流程，其合成回归已通过。Broker 接口为内部合成入口。

## 实际命令和退出码

在仓库根目录执行。Cargo 缓存使用 `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'`。

| 命令 | 退出码 | 实测结果 |
| --- | ---: | --- |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_broker::tests -- --test-threads=1` | 0 | 初轮 11 项通过。此轮两个新增可见性警告已在最终源码消除。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_ -- --test-threads=1` | 0 | 最终 65 项通过，包括 Broker 12 项及 Host-A 至 Host-F 53 项。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_connection_ref::tests -- --test-threads=1` | 0 | 第 36A 项引用管理 8 项通过。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib database_agent_protocol::tests -- --test-threads=1` | 0 | 第 34 项协议 10 项通过。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::tests -- --test-threads=1` | 0 | 第 35 项合成进程及传输 12 项通过。 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0 | 仅报告既有 `AlertRule` 和 `is_restart_nginx` 未使用警告。 |
| `rustfmt --edition 2021 --config skip_children=true @brokerRustFiles` | 0 | 格式化下列六个 Rust 文件。 |
| `rustfmt --edition 2021 --config skip_children=true --check @brokerRustFiles` | 0 | 六个 Rust 文件通过。 |
| `git diff --check -- src-tauri/src/services/database_agent.rs src-tauri/src/services/database_agent/host_execution.rs src-tauri/src/services/database_agent/host_execution/tests.rs src-tauri/src/services/database_agent/host_handoff.rs` | 0 | 已跟踪源码通过，Git 提示行尾转换。 |
| `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 0 | 三个第 08 项候选的原始内容哈希与实施前一致。 |

`@brokerRustFiles` 展开为 `src-tauri/src/services/database_agent.rs` 和同目录 `database_agent/` 下的 `host_broker.rs`、`host_broker/tests.rs`、`host_execution.rs`、`host_execution/tests.rs`、`host_handoff.rs`。

第 08 项原始 Git blob 哈希依次为 `353324afa0b81aca87b2d6b605155d2749641fd5`、`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`、`038c6c434b22ac4c6ea3a44587571fb4158b78f7`。

## 未验证项

Broker 用例使用注入式合成凭据和内存适配器。既有 Host-E/F 回归使用隔离 SQLite 夹具，第 35 项回归使用本地合成对端。真实 keyring、生产数据库、网络、驱动、`AuditService`、实际 Agent 进程接线、安装态隔离、Tauri 打包、跨平台行为和全量测试均未验证。独立验收待总控调度。

参考技能为 `architecture-design`、`rust-fundamentals`、`security-permissions`、`error-handler`、`json-serialization`、`test-development` 和 `git-workflow`。
