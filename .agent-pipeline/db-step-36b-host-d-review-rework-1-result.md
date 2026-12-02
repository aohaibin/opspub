# 36B-Host-D 返工 1 独立复验

## 结论

**本次返工通过，未发现阻断项。** 首次报告指出的准入前完成回调问题已由状态锁内的门禁关闭。Host-D 模块全量测试和新增三项回归测试均通过，`cargo check`、目标文件 `rustfmt`、模块声明 `diff --check` 及第 08 三文件哈希核对均通过。

本轮范围仅为 `host_cancellation.rs`、`host_cancellation/tests.rs` 和 `database_agent.rs` 的模块声明。本报告是本轮唯一新增文件。未修改候选代码、未暂存或提交，未接入生产 Agent、驱动、审计或数据库入口，也未访问生产资源。

## 复验结果

### 首次阻断已关闭

- `protocol_terminal` 在持有协调器状态锁时检查 `Phase::Running` 和 `handoff_registered`。`Phase::Running` 仅由 `start_driver` 设置，因此拒绝仍在 `Queued` 或 `Admitted`、未开始驱动的回调。锁保护检查与终态变更，准入前回调不会写成功终态。
- `driver_finished` 在同一状态锁内检查 `Phase::Running`、`handoff_registered`，并要求驱动状态为 `Running` 或 `StopRequested`。未启动的驱动不能伪造停止结果。
- 新增 Queued 与 Admitted 未登记在途两项测试均验证两类完成回调返回 `InvalidState`，没有终态、Attempt 或 `CleanupConfirmed`。
- 新增 Running 合法完成测试验证协议成功只形成一个终态，后续驱动成功回调作为迟到结果丢弃；清除 Host-B 在途登记之前不确认清理，清理后仅产生一个 `CleanupConfirmed`。

### 状态语义核对

- `set_terminal_locked` 拒绝覆盖既有终态；迟到成功返回 `DroppedLate`，不再产生 Attempt，也不改写原结果。
- 取消后 ACK 与原请求终态可乱序到达。清理确认仍要求驱动停止、Host-B 在途登记已清除，并且取消场景的 ACK 与原请求终态均已确认。缺失确认由已有测试验证会隔离会话并阻止复用。
- 协议完成回调在 `Running` 阶段接受原请求终态，以支持驱动已停止后的迟到协议收尾；若已有取消/失败终态，结果仅记为迟到收尾，不会变成成功交付。
- `database_agent.rs` 只增加 `pub(crate) mod host_cancellation;`，声明与同级内部模块一致。

## 阻断项

无。

## 非阻断项

- `register_connect_timeout` 仍先调用 `register`，再获取第二次锁设置超时分类。并发超时扫描若落在两次加锁之间，可能将连接超时记录为 `OperationTimeout`。这是既有分类竞态，不影响本次完成回调门禁、唯一终态或清理确认条件，沿用首次报告的非阻断分类，本轮不扩修。
- `cargo check` 有既有未使用警告：`AlertRule`、`is_restart_nginx`。未见本模块新增编译警告。

## 命令与退出码

Cargo 使用已有缓存 `C:\Users\ao\AppData\Local\Temp\opspub-db36b-host-b-review-target`，所有 Cargo 命令均带 `--offline --locked`。

| 命令 | 结果 | 退出码 |
| --- | --- | ---: |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests -- --test-threads=1` | 10 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::completion_callbacks_reject_queued_requests_without_terminal_or_cleanup -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::completion_callbacks_reject_admitted_request_without_handoff_registration -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests::running_completion_requires_registered_started_driver_and_keeps_one_terminal -- --exact --test-threads=1` | 1 passed | 0 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 通过，只有既有未使用警告 | 0 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent/host_cancellation.rs src-tauri/src/services/database_agent/host_cancellation/tests.rs` | 通过 | 0 |
| `git diff --check -- src-tauri/src/services/database_agent.rs` | 通过，Git 提示该文件下次触碰时 LF 将转为 CRLF | 0 |
| `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 三项哈希与 Host-B/C/E 基线一致 | 0 |

第 08 文件哈希依次为：

- `database/mod.rs`：`353324afa0b81aca87b2d6b605155d2749641fd5`
- `database_connection.rs`：`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`
- `resource_connection.rs`：`038c6c434b22ac4c6ea3a44587571fb4158b78f7`

## 未验证

- 本轮没有接入实际 `HostExecution`/驱动入口。Host-B 在途登记和清理仍由协调器显式接口合成，真实驱动启动、取消 ACK、驱动停止确认及进程树回收未验证。
- 真实 Agent、桌面退出/重启竞争、生产 `AuditService` 持久化、数据库、网络、凭据和跨平台行为均未验证。没有据合成测试推断生产接线已经完成。
- 超时通过调用方显式扫描触发。生产调度能否保证在准入和启动前及时扫描截止时间，未验证。
- 第 08 项仍挂起，生产入口及真实驱动保持关闭。

已参考技能：`check`、`bug-detective`、`rust-fundamentals`、`test-development`、`code-patterns`。
