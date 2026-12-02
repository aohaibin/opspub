# 36B-Host-D 实施结果

**Host-D 首次返工的 B1 已修复，建议进入独立复验。** 完成回调现在只能由已登记在途且已启动的运行请求提交。准入前回调被拒绝，不产生 Attempt 或清理确认。本批仍只修改内部状态模型和测试，未接生产 Agent、真实驱动、`AuditService`、数据库入口或 WebView。按要求交付后停止，未暂存、提交或推送。

## 修改文件

- `src-tauri/src/services/database_agent/host_cancellation.rs` 新增基于 Host-B `RequestCorrelation`/`SessionIdentity`、Host-C `ConnectionVersion` 和 Host-E 固定终态投影的内部协调器。它维护排队、准入、运行状态，使用注入单调时钟判断预算和清理宽限期，且用一个互斥区仲裁取消、超时、代次失效、协议响应和驱动完成。
- `src-tauri/src/services/database_agent/host_cancellation.rs` 的 `protocol_terminal` 和 `driver_finished` 在同一状态锁内校验 `Phase::Running` 与 Host-B 在途登记。`driver_finished` 还要求驱动处于 `Running` 或取消后的 `StopRequested`，不能伪造未启动驱动的停止结果。
- `src-tauri/src/services/database_agent/host_cancellation/tests.rs` 现有七个测试外新增三项 B1 用例，使用 Host-B 会话身份、原子假时钟、Tokio 取消令牌和内存审计事件回调。
- `src-tauri/src/services/database_agent.rs` 仅声明 `host_cancellation` crate 内模块。

## 状态语义

- 排队取消、排队超时和准入前配置/凭据代次失效会先锁定唯一终态，后续准入被拒，适配器不会启动。
- 准入后在途登记和驱动句柄先可见，再允许假驱动进入运行态。取消、超时、会话撤销或代次变化会设置一个固定终态并通知取消令牌。取消后的协议 ACK 与原请求终态可以乱序到达，缺少任一 ACK、原终态、驱动停止确认或 Host-B 在途清理时均保留清理待确认状态。
- 请求终态确定后到达的成功结果返回 `DroppedLate`，不会形成第二个审计 attempt 或覆盖原终态。清理确认使用单独的内存事件，不改写请求终态。
- 清理宽限时间到期仍未完成收尾时，会话进入 `Isolated`。会话未隔离前也要求终态、Host-B 在途登记清除及清理确认完成，才允许恢复接单。请求 ID 在当前会话账本中保留，重复登记被拒，不进行自动重放。
- `Attempt` 投影仅含请求关联、固定结果类别和清理状态。它是传给内存回调的合成模型，不会读写 Host-E SQLite 或生产审计服务。

## 分批验证与退出码

所有成功的 Cargo 命令使用现有隔离缓存 `$env:TEMP\opspub-db36b-host-b-review-target`，并带 `--offline --locked`。

| 批次 | 命令/检查 | 退出码 | 结果 |
| --- | --- | ---: | --- |
| 核心 1 | `cargo test ... host_cancellation::tests::queued_cancel_has_one_terminal_and_zero_driver_entry -- --exact --test-threads=1` | 0 | 排队取消、单一终态、取消后拒绝准入通过。 |
| 核心 2 | `cargo test ... host_cancellation::tests::timeout_and_generation_change_revoke_before_admission -- --exact --test-threads=1` | 0 | 假时钟截止、配置代次变更撤销、准入前零执行通过。 |
| 核心 3 | `cargo test ... host_cancellation::tests::admitted_cancel_notifies_driver_and_blocks_until_cleanup -- --exact --test-threads=1` | 0 | 准入后取消通知、迟到成功丢弃、清理前禁止复用通过。 |
| 核心 4 | `cargo test ... host_cancellation::tests::missing_ack_or_driver_stop_isolates_session_and_prevents_reuse -- --exact --test-threads=1` | 0 | 分别缺少取消 ACK 或驱动停止确认时隔离会话通过。 |
| D 回归 | `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests -- --test-threads=1` | 0 | 10 passed，0 failed，覆盖 B1 回调门禁、ACK 与原终态两种顺序、代次变更取消、请求 ID 防复用及清理门禁。 |
| B1-Queued | `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::completion_callbacks_reject_queued_requests_without_terminal_or_cleanup -- --exact --test-threads=1` | 0 | 两类完成回调均拒绝，零 Attempt、零清理确认。 |
| B1-Admitted | `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::completion_callbacks_reject_admitted_request_without_handoff_registration -- --exact --test-threads=1` | 0 | 未登记在途时两类完成回调均拒绝，零 Attempt、零清理确认。 |
| B1-Running | `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::running_completion_requires_registered_started_driver_and_keeps_one_terminal -- --exact --test-threads=1` | 0 | 合法运行完成一次交付，重复驱动完成丢弃，清理等待 Host-B 登记清除后确认。 |
| 编译 | `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0 | 通过。输出只有既有 `AlertRule` 和 `is_restart_nginx` 未使用警告。 |
| 格式 | `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent/host_cancellation.rs src-tauri/src/services/database_agent/host_cancellation/tests.rs` | 0 | D 两个 Rust 文件通过。 |
| 第 08 文件核对 | `git hash-object --no-filters` 对 `database/mod.rs`、`database_connection.rs`、`resource_connection.rs` | 0 | 哈希依次为 `353324afa0b81aca87b2d6b605155d2749641fd5`、`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`、`038c6c434b22ac4c6ea3a44587571fb4158b78f7`，与 Host-B/C/E 基线一致。 |

初次使用新建 `opspub-db36b-host-d-target` 时依赖编译耗时较长，按用户要求停止并切换到已有 Host-B 缓存。返工测试首轮发现合法 Running 完成后需要显式清除 Host-B 在途登记才能确认清理，补齐测试后通过。最终 Host-D 模块 10 项测试全部通过。首次全仓 `cargo fmt --check` 返回非零，因为仓库中多个既有文件存在格式差异；未运行全仓格式化，D 文件单独格式检查通过。定向 `git diff --check` 对新未跟踪文件不适用，已跟踪模块声明文件无空白错误。

## 未验证与限制

- 本批只有合成协调器测试。未执行完整 `cargo test`，未实测真实驱动的停止语义、真实 Agent 进程树/管道 ACK、半帧恢复、桌面退出钩子、真实生产审计事务或跨平台行为。
- Host-B 在途登记由状态机中的显式 `register_in_flight`/`clear_in_flight` 调用模拟，本批没有把它接入 `HostExecution` 的运行入口。生产代次权威、游标撤销和并发来源锁也未验证。
- 本状态机的超时和取消通过显式协调器事件触发。真实任务调度、ACK 等待实现及终态审计持久化属于后续组合接线，不可由合成通过推断为已完成。
- `register_connect_timeout` 当前仍采用登记后第二次加锁设置 `ConnectTimeout`。该竞态可能使并发超时扫描先固化为 `OperationTimeout`，属于验收报告列出的非阻断分类问题，本轮按任务要求未扩修。
- 第 08 项继续挂起，生产 Agent 和真实驱动入口保持关闭。生产审计没有接入 `AuditService`。

参考技能：`architecture-design`、`rust-fundamentals`、`test-development`、`error-handler`。
