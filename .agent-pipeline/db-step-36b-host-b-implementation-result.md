# 36B-Host-B 实施结果

**候选已完成合成验证，建议进入独立验收。** 新增 7 项用例，34、35、36A、36B-Host-A 共 39 项定向兼容用例，均通过。Rust 库编译检查通过。工作树候选未暂存、提交或推送。

## 交付文件

- [host_handoff.rs](../src-tauri/src/services/database_agent/host_handoff.rs) 接收 A 的冻结范围。监督器绑定会话代次、会话 UUID、传输身份及协商能力，预分配请求 ID 后签发引用。引用、v1 协议帧和内部关联共用该 ID。消费与在途登记原子完成。取帧时再次核对传输、接单状态和剩余预算，每次交接只能取帧一次。
- [host_handoff/tests.rs](../src-tauri/src/services/database_agent/host_handoff/tests.rs) 使用合成主体、冻结范围、单调时钟、监督器和传输，覆盖五种 v1 请求形状、重复签发与交接、传输错配、超时、撤销竞争、关闭后拒绝、重启和容量回收。
- [database_agent.rs](../src-tauri/src/services/database_agent.rs) 声明内部宿主模块。[transport.rs](../src-tauri/src/services/database_agent/transport.rs) 提取并复用原 UUID 请求 ID 分配逻辑。第 35 项的普通请求、握手和取消仍由既有入口构造。
- [database_connection_ref.rs](../src-tauri/src/services/database_connection_ref.rs) 提供内部时钟注入和过期待用引用清理。保留 36A 的签发、消费、取消、撤销和重复请求检查语义。
- [本报告](db-step-36b-host-b-implementation-result.md) 记录范围、实测和待裁决项。

## 交接与回收边界

- 签发、消费、在途登记、取帧和关闭按同一把宿主锁排序。关闭先取得锁时拒绝后续操作并撤销待用引用。交接先取得锁时，关闭能看到在途登记，登记释放后才允许退役。关闭先于取帧时，即使已经登记也拒绝取帧。
- 每个监督器只持有一个会话。引用 TTL 取剩余预算和 30 秒的较小值，A 的冻结截止时间已包含授权和游标期限。待用引用在签发时清理，也可以由监督器主动清理。每代次最多成功签发 1,024 个请求 ID。已用 ID 在活跃代次内保留到退役，避免过期、消费或清理后重用。退役销毁该代次的引用存储、请求账本及撤销记录，只保留监督器的代次计数。新会话使用新 UUID 和传输身份。旧代次在访问存储之前即被拒绝。
- 冻结主体与配置、凭据代次留在宿主内存。取帧仅提供第 34 项允许的结构化字段和已消费的 `connection_ref`。第 08 项的三个文件本轮前后 Git 内容哈希一致，依次为 `353324afa0b81aca87b2d6b605155d2749641fd5`、`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`、`038c6c434b22ac4c6ea3a44587571fb4158b78f7`。

## 分批实测

在仓库根目录用 PowerShell 设置 `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36a-target'`。下列各批均在最终候选源码上执行。第 35 项回归启动本地合成对端，其余新增交接用例只使用内存传输和执行回调。

| 命令 | 退出码 | 测试输出摘要 |
| --- | ---: | --- |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_handoff::tests::binding_ -- --test-threads=1` | 0 | 2 passed，统一 ID、五种 v1 帧形状、就绪态、协商能力、会话和传输绑定、重复取帧 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_handoff::tests::timeout_ -- --test-threads=1` | 0 | 1 passed，预算和授权过期、30 秒 TTL、排队后取帧超时 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_handoff::tests::race_ -- --test-threads=1` | 0 | 3 passed，并发交接只有一次准入和一次回调、撤销和在途登记竞争、关闭后拒绝 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_handoff::tests::reclaim_ -- --test-threads=1` | 0 | 1 passed，有界清理、耗尽拒绝、16 次代次更替、旧代次持续拒绝 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib database_agent_protocol::tests -- --test-threads=1` | 0 | 10 passed，第 34 项协议回归 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::tests -- --test-threads=1` | 0 | 12 passed，第 35 项合成对端生命周期和传输回归 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_connection_ref::tests -- --test-threads=1` | 0 | 8 passed，36A 引用回归 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_policy::tests -- --test-threads=1` | 0 | 9 passed，36B-Host-A 冻结范围、分页和只读授权回归 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0 | `Finished dev profile`，库编译通过 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent.rs src-tauri/src/services/database_agent/transport.rs src-tauri/src/services/database_connection_ref.rs src-tauri/src/services/database_agent/host_handoff.rs src-tauri/src/services/database_agent/host_handoff/tests.rs` | 0 | 五份候选源码格式通过 |
| `git diff --check -- src-tauri/src/services/database_agent.rs src-tauri/src/services/database_agent/transport.rs src-tauri/src/services/database_connection_ref.rs` | 0 | 已跟踪候选无空白错误，仅 LF/CRLF 提示 |
| `git hash-object src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 0 | 第 08 项候选内容哈希与开工前一致 |
| `git diff --cached --name-only` | 0 | 输出为空 |

各批测试均报告 `0 failed`。非阻断输出为既有 `AlertRule` 和 `is_restart_nginx` 的 `dead_code` 警告，以及 Git 的换行转换提示。

## 未验证与需决策

- 新的会话和传输身份绑定仅在合成监督器与传输上实测。真实进程及管道的身份来源、收到进程退出后的自动关闸和清理、实际发帧与关闭的同步、真实驱动的取消和终态仍待后续批次。配置或凭据代次的权威来源、同引用轮换、真实认证、持久审计和游标生命周期也未验证。
- 桌面应用未启动。全量测试、前端构建、桌面打包、非 Windows 构建、第 37 项及 Windows 隔离复验本轮未执行。第 08 项生产路径及真实驱动、凭据库、数据库和生产入口未接入。
- 1,024 是本批选定的每代次签发上限。建议独立验收先保留该值。实际监督器接入前须裁定达到上限后的容量与退役策略，建议关闭接单、等待在途清理确认后换代，由调用方显式发起新请求。建议在后续审查中确认实际管道的身份来源，以及由谁持有在途登记至终态。

参考技能为 `rust-fundamentals` 和 `test-development`。
