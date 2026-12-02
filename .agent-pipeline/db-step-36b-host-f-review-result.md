# 36B-Host-F 独立验收

## 结论

**通过本批隔离组合入口验收，未发现阻断项。** 验收只覆盖 Host-F 组合入口、新增测试及 A-E 本批改动，不代表真实凭据、生产审计、驱动、Agent 进程树或生产入口已验收。生产入口仍应保持关闭，直到第 08 项及后续生产接线门槛完成。

## 范围与基线

读取了 `.agent-pipeline/review-checklist.md` 数据库段、Host-F 任务单与实现报告、Host-A 至 Host-E 实现和最终验收报告、36B Host 合同及相关 Rust 源码。工作区原有多会话未提交改动均保留。本次只新增验收报告，未修改候选源码、未提交。

Host-F 入口及测试位于 `src-tauri/src/services/database_agent/host_service.rs:122` 和 `src-tauri/src/services/database_agent/host_service/tests.rs:139`。A-E 本批对已有 Rust 文件的改动表如下，行号为当前工作树行号。

| 文件 | 本批改动位置 | 核对点 |
| --- | --- | --- |
| `database_agent.rs` | 25 | 私有模块注册，没有增加生产命令或公开入口 |
| `host_audit.rs` | 134、188、200 | 测试连接暴露受 `cfg(test)` 限制；拒绝分类复用 attempt 首写和终写 |
| `host_cancellation.rs` | 332-347、365-367、739 | 组合入口注入同一取消令牌；既有 `start_driver` 调用语义保留；终止触发器内部可复用 |
| `host_execution.rs` | 184-188、297、321、328-347、353、372-379 | 凭据读取计数只用于测试；准入和凭据化执行接口供同级组合入口调用；旧适配器入口仍转发到原逻辑 |
| `host_handoff.rs` | 54-57、434-442 | 冻结范围克隆及丢弃未使用引用，丢弃按原请求关联和传输身份定位 |
| `host_service.rs` | 1-653 | 私有合成入口贯通策略、审计、凭据、传输、取消、清理与分页 |
| `host_service/tests.rs` | 1-480 | 同一入口覆盖 5 项核心行为和 3 项故障/恢复行为 |

## 反例核查

| 检查项 | 结果与证据 |
| --- | --- |
| attempt 审计先于凭据读取和执行 | 通过。`execute` 在 `host_service.rs:194-200` 先调用审计包裹，再由回调进入 `run`；首写故障测试在 `tests.rs:221-244` 断言审计、凭据读取和驱动调用均为零。策略预留发生在 attempt 前，但只做策略校验及宿主内引用预留，没有消费引用、读取凭据或调用适配器。 |
| 终态审计先于结果交付 | 通过。`host_audit.rs:162-179` 顺序执行 attempt 首写、业务回调、终态写入，终态成功后才返回回调结果；终写故障测试在 `tests.rs:247-291` 断言结果未交付、入口关闭，恢复只补审计。 |
| 取消/代次变化没有迟到结果交付 | 通过合成反例。取消与迟到成功、超时、撤销及配置/凭据代次变化覆盖在 `tests.rs:294-373`、`tests.rs:411-442`。`host_service.rs:319-358` 仅在成功终态、清理确认且会话可复用时构造分页结果。 |
| 清理确认前不复用会话 | 通过合成反例。待确认清理使运行时隔离并清空游标，重试返回 `Closed`，见 `host_service.rs:326-337`、`tests.rs:294-373`。重启时存在待清理记录则拒绝新入口，见 `host_service.rs:128-130`；恢复测试在确认旧 ID 清理前验证拒绝新会话，见 `tests.rs:445-480`。 |
| 首写/终写故障关闭且恢复不重放 | 通过隔离 SQLite 反例。首写故障关闭且不进入凭据/执行；终写故障不交付数据并关闭入口。恢复按原 request ID 补终态，不再调用适配器，见 `tests.rs:221-291`、`tests.rs:445-480`。 |
| 敏感标记不进入审计或帧 | 通过合成标记断言。成功帧排除 secret、host、account 和配置/凭据代次字段，审计投影排除原始游标、connection_ref、结果行及敏感标记，见 `tests.rs:139-201`。执行层已有投影测试亦通过。 |

## 非阻断项与未验证

- 非阻断：`cargo check` 和测试有既有未使用代码警告，分别为 `AlertRule` 与 `is_restart_nginx`，本批未引入新警告。
- 未验证：组合入口使用内存合成传输、模拟时钟及隔离 SQLite。真实并发调度、真实驱动取消与进程树退出确认、生产 `AuditService`/Keyring/数据库接线、跨平台沙箱均未在本批触碰或测试。
- 第 08 项三个原始文件当前 `git hash-object --no-filters` 分别为 `353324afa0b81aca87b2d6b605155d2749641fd5`、`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`、`038c6c434b22ac4c6ea3a44587571fb4158b78f7`，与 A-E 实现记录中的原始 SHA 一致。它们相对当前 `HEAD` 显示为已修改，diff 显示为第 08 项数据库事务、SQL 能力分类和解析逻辑改动；这些工作区改动不属于 Host-F，本次未改动。 |

## 实际命令与退出码

以下 Cargo 命令在仓库根目录执行，均设置 `CARGO_TARGET_DIR` 为 `%TEMP%\opspub-db36b-host-b-review-target`，并使用已有缓存、`--offline --locked`。

| 命令 | 结果 | 退出码 |
| --- | --- | ---: |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_service::tests::core_ -- --test-threads=1` | 5 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_service::tests::faults_ -- --test-threads=1` | 3 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_policy::tests -- --test-threads=1` | 9 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_connection_ref::tests -- --test-threads=1` | 8 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_handoff::tests -- --test-threads=1` | 7 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::generations_ -- --test-threads=1` | 4 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::race_ -- --test-threads=1` | 6 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::projections_ -- --test-threads=1` | 1 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_cancellation::tests -- --test-threads=1` | 10 passed，0 failed | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_audit::tests -- --test-threads=1` | 8 passed，0 failed | 0 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 通过，含既有警告 | 0 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent.rs src-tauri/src/services/database_agent/host_audit.rs src-tauri/src/services/database_agent/host_cancellation.rs src-tauri/src/services/database_agent/host_execution.rs src-tauri/src/services/database_agent/host_handoff.rs src-tauri/src/services/database_agent/host_service.rs src-tauri/src/services/database_agent/host_service/tests.rs` | 通过 | 0 |
| `git diff --check -- src-tauri/src/services/database_agent.rs src-tauri/src/services/database_agent/host_audit.rs src-tauri/src/services/database_agent/host_cancellation.rs src-tauri/src/services/database_agent/host_execution.rs src-tauri/src/services/database_agent/host_handoff.rs` | 通过；仅有 Git 行尾转换提示 | 0 |
| `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 与记录的第 08 原始 SHA 一致 | 0 |

已参考技能：`code-patterns`、`test-development`、`bug-detective`。
