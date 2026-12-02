# 36B-Host-D 独立验收报告

## 结论

**建议退回返工，存在 1 项阻断。** 7 项 Host-D 模块全量定向测试和 7 个关键过滤测试均通过，`cargo check`、D 两个 Rust 文件的 `rustfmt`、模块声明差异检查及第 08 三文件哈希复核均通过。静态状态机检查发现，协议/驱动完成回调没有验证 Host-B 在途登记和 `Running` 阶段，能够在准入门禁之前直接写入成功终态并报告交付。这违反本批要求的 Host-B 在途登记/清理门禁，不能仅凭现有合成测试接受。

本轮只审查 `host_cancellation.rs`、`host_cancellation/tests.rs` 以及 `database_agent.rs` 中的 `host_cancellation` 模块声明。未修改候选源码、未接真实驱动、Agent、`AuditService`、数据库入口或生产入口，未提交。

## 阻断项

### B1. 完成回调可绕过 Host-B 在途登记和驱动准入

`register_in_flight` 只允许 `Admitted` 请求登记在途，`start_driver` 也要求 `phase == Admitted` 且 `handoff_registered` 为真（`src-tauri/src/services/database_agent/host_cancellation.rs:305-351`）。但 `protocol_terminal` 和 `driver_finished` 只校验关联 ID，不校验请求阶段、在途登记或驱动已启动（`src-tauri/src/services/database_agent/host_cancellation.rs:505-594`）。因此一个仍处于 `Queued` 或尚未完成 `register_in_flight` 的请求可以直接调用完成回调，写入 `TerminalOutcome::Success` 并返回 `Delivery::Delivered`。`driver_finished` 还会把未启动驱动标记为 `Stopped`，随后可完成清理确认。

这使状态模型可以在零 Host-B 交接、零 `start_driver` 的情况下形成成功 Attempt，绕过“准入前零执行”和在途登记门禁。现有测试只覆盖排队取消和准入后迟到结果，没有覆盖准入前的 `protocol_terminal`、`driver_finished` 或未登记在途时的完成回调（`host_cancellation/tests.rs:96-328`）。完成回调应拒绝非 `Running` 或未登记在途的请求，或使用不可伪造的运行句柄绑定回调。

## 非阻断项

- `register_connect_timeout` 先调用 `register`，再通过第二次加锁设置 `ConnectTimeout`（`host_cancellation.rs:268-283`）。若超时扫描恰好插入两次加锁之间，终因可能先按默认的 `OperationTimeout` 固化。该问题影响错误分类，不改变单一终态和清理门禁，建议合并为一次原子登记并补竞争测试。
- `database_agent.rs` 仅新增 `pub(crate) mod host_cancellation;`，模块声明位置和可见性与同级宿主模块一致，没有发现声明问题（`src-tauri/src/services/database_agent.rs:21`）。

## 状态机核对

- 单一终态通过 `set_terminal_locked` 的已有终态保护实现，迟到协议结果在已有终态后返回 `DroppedLate`，不会追加第二个 `Attempt`。
- 取消、超时、代次失效和会话撤销均在同一互斥区调用 `trigger_locked`。先锁定终态的事件胜出，后续触发不会覆盖终因。ACK 与原请求终态乱序时，只有两者均确认、驱动停止且 Host-B 在途登记清除后才会发出 `CleanupConfirmed`。
- 缺 ACK 或驱动停止确认时，清理宽限到期会把会话置为 `Isolated`。清理完成前 `can_reuse_session` 和 `resume_session` 均阻止复用。请求 ID 保留在账本中，重复登记被拒绝，无自动重放。
- Attempt 投影类型只含 `RequestCorrelation`、固定 `TerminalOutcome` 和 `CleanupStatus`，没有引用、凭据、游标或结果行。该结论只针对内存 `AuditSink` 投影，未推断为生产审计落库保证。

## 实际验证与退出码

工作区根目录执行，Cargo 复用 `C:\Users\ao\AppData\Local\Temp\opspub-db36b-host-b-review-target`，所有 Cargo 命令带 `--offline --locked`。

| 命令 | 实测结果 | 退出码 |
| --- | --- | ---: |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests -- --test-threads=1` | 7 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::queued_cancel_has_one_terminal_and_zero_driver_entry -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::timeout_and_generation_change_revoke_before_admission -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::admitted_cancel_notifies_driver_and_blocks_until_cleanup -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::missing_ack_or_driver_stop_isolates_session_and_prevents_reuse -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::cancel_ack_and_original_terminal_are_order_independent -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::generation_change_after_admission_cancels_and_late_success_is_dropped -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::request_id_cannot_be_reused_and_no_replay_happens_before_handoff_clear -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 通过。既有 `AlertRule`、`is_restart_nginx` 未使用警告 | 0 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent/host_cancellation.rs src-tauri/src/services/database_agent/host_cancellation/tests.rs` | 通过 | 0 |
| `git diff --check -- src-tauri/src/services/database_agent.rs` | 通过，Git 仅提示 LF/CRLF 转换 | 0 |
| `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | `353324afa0b81aca87b2d6b605155d2749641fd5`、`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`、`038c6c434b22ac4c6ea3a44587571fb4158b78f7`，与 Host-B/C/E 基线一致 | 0 |

## 未验证

- 本轮没有启动真实 Agent、驱动、数据库、网络或桌面入口，未访问凭据，也未接入生产 `AuditService`。
- Host-B 在途登记和清理目前只通过协调器显式方法模拟，尚未接入 `HostExecution`/实际传输入口。真实取消 ACK、驱动停止确认、进程树回收、退出/重启竞争和跨平台行为未验证。
- 超时由调用方显式调用 `timeout_now()` 扫描。未验证生产调度是否能保证在 `admit`/`start_driver` 前及时触发扫描，或是否还需要在准入点复核单调时钟截止时间。
- Host-E 已有的共享 SQLite 缓存所有者阻断属于其模块范围，本轮未重审。第 08 项继续挂起，生产入口继续关闭。

已参考技能：`check`、`rust-fundamentals`、`test-development`。本报告是本轮唯一新增文件。
