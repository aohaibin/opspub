# 36B-Host-C 独立验收

**结论：通过本批独立验收。** 未发现本批范围内的阻断缺陷。源码检查及复用已编译 Cargo 缓存后的定向测试、Host-B 兼容测试、`cargo check` 和 `rustfmt` 均通过。该结论仅覆盖本批合成宿主候选，不表示生产入口或真实凭据/数据库链路已验收。

## 审查范围

仅审查 `src-tauri/src/services/database_agent/host_execution.rs`、`src-tauri/src/services/database_agent/host_execution/tests.rs`、`src-tauri/src/services/database_agent.rs` 的模块声明，以及 `src-tauri/src/services/database_agent/host_handoff.rs` 本批 diff。已读取数据库验收清单、数据库扩展任务单、36B-Host-C 实现报告、宿主契约复验、Host-A/B/E 报告和 Host-B 基线记录。未修改候选源码，未提交。

## 阻断项

无已确认阻断项。

## 非阻断项

- `credentials_ref` 不变时，`replace_credential` 仍分配独立的凭据代次。`ExecutionState::entries` 同时核对冻结的配置代次和凭据代次，因此旧引用不会因秘密轮换而复用新秘密。
- 配置和凭据来源分别使用独立的进程内单调代次。消费前、凭据读取前和读取后进入最终准入前均有复核，失败路径不调用适配器。
- `handoff_checked` 在 Host-B 会话锁内消费引用并登记在途请求，`take_request_with` 在同一会话锁内再次检查会话、能力和截止时间。关闭接单与最终取帧使用同一会话状态，关闭先行时不会发帧，准入先行时在途登记阻止提前退役。
- 秘密通过 `Arc<Secret>` 在单次执行中借用。准入复核失败、凭据读取失败或适配器回调返回后，执行持有会被释放。测试代码使用 `Weak::strong_count` 检查了这些生命周期路径。
- 请求帧只由既有协议 `Request` 生成，未把配置代次、凭据代次或 `credentials_ref` 写入帧。固定错误、日志和 Host-E 的 `Completion`/`AuditError` 投影只携带固定类别，源码测试扫描了原始和轮换秘密标记。
- `database_agent.rs` 仅新增 `pub(crate) mod host_execution;`。Host-B 交接新增的检查回调仍限定在宿主内部，未发现扩大到生产入口的接线。

## 实际命令与退出码

首次尝试使用 `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-c-independent-target'`，首次依赖编译耗时较长，按收束指令中断。随后确认 `$env:TEMP\opspub-db36b-host-b-review-target\debug\deps` 存在 2716 个依赖产物及 `tauri_lib-176175725e7c4726.exe`，复用该完整 target 独立执行以下命令。所有命令均从仓库根目录在 PowerShell 执行。

| 命令 | 退出码 | 结果 |
|---|---:|---|
| 初次 `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::generations_ -- --test-threads=1` | 1 | 独立 target 首次依赖编译中断，未进入测试。该次结果不作为测试结论 |
| 复跑 `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::generations_ -- --test-threads=1` | 0 | 4 passed，0 failed |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::race_ -- --test-threads=1` | 0 | 6 passed，0 failed |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::projections_ -- --test-threads=1` | 0 | 1 passed，0 failed，包含隔离日志子进程检查 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_handoff::tests -- --test-threads=1` | 0 | Host-B 兼容 7 passed，0 failed |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0 | 通过，有既有 `AlertRule`、`is_restart_nginx` 未使用警告 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent.rs src-tauri/src/services/database_agent/host_handoff.rs src-tauri/src/services/database_agent/host_execution.rs src-tauri/src/services/database_agent/host_execution/tests.rs` | 0 | 格式检查通过 |

本表结果来自本轮独立执行。实现方报告仅作范围和预期用例数对照，不作为本轮测试证据。

## 第08三文件与 Host-B 基线

本轮执行 `git hash-object --no-filters` 得到以下 SHA-1，与 Host-B 报告及 Host-C 实现报告记录一致：

| 文件 | Git blob SHA-1 |
|---|---|
| `src-tauri/src/database/mod.rs` | `353324afa0b81aca87b2d6b605155d2749641fd5` |
| `src-tauri/src/services/database_connection.rs` | `a5c111a17fc7e9790307d6e4ff5900dbf4abd61c` |
| `src-tauri/src/services/resource_connection.rs` | `038c6c434b22ac4c6ea3a44587571fb4158b78f7` |

这些文件仍存在工作区既有未提交改动，本报告不把其与当前 `HEAD` 等同。Host-B 基线中的三项哈希和本轮结果一致。

## 未验证与边界

- 本轮测试限定为 Host-C 定向用例、Host-B handoff 兼容用例、lib 编译检查和指定 Rust 文件格式检查。未执行全量 `cargo test`、桌面打包或跨平台构建。
- 未接触真实 keyring、`AuditService`、数据库、驱动、网络、Agent 进程、生产入口或 WebView。
- 未验证真实配置/凭据代次来源、生产内存清除、Host-D 取消编排及 Host-E 审计持久化组合。
- Host-E 报告中的共享 SQLite 缓存所有者问题属于其模块范围，本轮不重复审查。

## 建议

本批候选可按独立验收通过处理。生产入口和第08项继续保持挂起，真实配置/凭据代次来源及生产集成仍需后续单独验收。
