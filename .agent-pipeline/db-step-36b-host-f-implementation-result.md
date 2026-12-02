# 36B-Host-F 实现报告

## 交付与裁决建议

合成组合入口 `HostService::execute` 已实现。核心批 5 项、补充故障批 3 项通过，建议进入独立验收。第 08 项继续挂起，生产入口关闭，工作树交付待验收。依据为 36B 契约、A–E 最终验收记录、Host-F 实施清单和数据库验收清单。[宿主契约](db-step-36b-host-contract-result.md) · [实施清单](db-step-36b-host-f-implementation.json) · [组合入口](../src-tauri/src/services/database_agent/host_service.rs#L181)

入口串行持有合成会话和 Host-E 隔离 SQLite。Host-A 冻结结构化读范围，Host-B 绑定会话、传输和宿主请求 ID。Host-E 提交 attempt 后才进入签发、消费与凭据读取。Host-C 复核配置及凭据代次，并在登记后调用内存假适配器。Host-D 与准入登记共享取消令牌，分别接收原请求终态、ACK 和停止确认。C 释放 Host-B 在途登记后，F 才通知 Host-D 清除登记。成功页和游标在 Host-E 终态写入成功后交付。审计故障关闭入口并隔离本会话，补写只恢复审计记录。重开时有待清理记录则拒绝建立新会话，由合成恢复方确认旧任务释放后才能启动新会话。

F 采用单连接、单会话和固定两行的 `ReadRows` 夹具。首屏最多生成一个宿主游标，续页重新授权、预分配新请求 ID 和签发新引用。审计故障后的原会话永久隔离，即使同一进程补写成功，后续执行也需要新会话。

## 修改文件

以下行号为本次工作树的 diff 行号。

| 文件和行号 | 改动 |
| --- | --- |
| `database_agent/host_service.rs`（新增） | 私有合成入口、故障脚本、审计编排、清理隔离和固定分页。 |
| `database_agent/host_service/tests.rs`（新增） | 同一入口的 8 项核心与故障测试。 |
| `database_agent.rs:25` | 注册私有 Host-F 模块。 |
| `database_agent/host_handoff.rs:54–57` | 允许 F 持有同一冻结范围用于游标绑定。 |
| `database_agent/host_handoff.rs:434–442` | 增加按原会话和传输丢弃待用引用的入口。 |
| `database_agent/host_execution.rs:184–188` | 测试读取凭据调用计数。 |
| `database_agent/host_execution.rs:297,321` | 向同级组合模块开放读取与准入之间的阶段，支持注入轮换。 |
| `database_agent/host_execution.rs:328–347,353,372–379` | 复用原准入逻辑，供 F 传入共享取消令牌和观测关联帧。原 `SyntheticAdapter` 调用由同一实现转发。 |
| `database_agent/host_cancellation.rs:332–347,365–367` | 在现有启动状态锁内登记 Host-C 的令牌。原 `start_driver` 保持原调用语义。 |
| `database_agent/host_cancellation.rs:739` | 向同级组合模块开放已有固定终因入口，用于记录准入前失败。 |
| `database_agent/host_audit.rs:134–138` | 向测试模块暴露隔离 SQLite 连接，用于读审计行和注入写入错误。 |
| `database_agent/host_audit.rs:188–195,200` | 复用首写与终写边界，允许 F 写入绑定前固定失败类别。现有拒绝仍写 `denied`。 |
| 本报告（新增） | 记录组合实测、改动行和生产门槛。 |

## 实测结果

| 用例 | 观察结果 |
| --- | --- |
| 正常成功和续页 | 两次凭据读取、两次假适配器回调、两条 `success/confirmed`。两次帧与审计行的请求 ID 各自一致，且使用不同引用。审计行和帧的敏感标记断言通过，会话可复用。 |
| 权限拒绝 | 一条 `denied/not_required`，无会话代次，凭据读取、驱动回调和发帧均为零。 |
| attempt 首写失败 | `Unavailable` 后入口返回 `Closed`，审计行、凭据读取和适配器回调均为零。 |
| 终态失败 | 一次凭据读取和一次回调，返回 `Unavailable`，未交付结果或签出游标。隔离后按旧 ID 补记一次 `success/confirmed`，再次恢复仍只有一行且回调仍为一次。 |
| 取消、超时和撤销 | 排队取消零回调。运行中取消、超时和撤销各一次回调，迟到成功无数据交付。ACK、原请求终态、驱动停止三种确认分别缺失时，原终因不变，均为 `pending` 且禁止会话复用。 |
| 凭据缺失和合成失败 | 缺失凭据一次读取、零驱动回调，记 `authentication_failed/not_required`。合成失败协议终态一次回调，记 `driver_failure/confirmed`。 |
| 代次失效 | 同引用凭据轮换分别发生在消费前、读取前和读取后，配置替换发生在读取后。四种均零驱动回调并隔离会话，读取计数依次为 0、0、1、1。运行中轮换有一次回调，随后取消收尾并隔离。 |
| 重启中断 | 用回调内受控 unwind 留下单条已提交 attempt，释放实例后重开临时文件库，记录变为 `interrupted/pending`。按旧 ID 确认清理后建立不同身份的新会话，回调为零，显式新请求才执行。 |

## 命令与退出码

以下命令均从仓库根目录运行。Cargo 使用 `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'`，复用了已存在的离线构建缓存。

| 批次 | 命令 | 退出码与结果 |
| --- | --- | --- |
| 初次编译 | `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0。有一个随后移除的 F 未使用导入警告。 |
| 核心第 1 次 | `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_service::tests::core_ -- --test-threads=1` | 1。测试对未实现 Debug 的协议错误调用 `expect`，修正测试后重跑。 |
| 核心第 2 次 | 同一 `core_` 命令 | 101。4 通过、1 失败。测试读错 `connection_ref` 的 JSON 层级，修正到 `params.connection.connection_ref`。 |
| 核心第 3 次 | 同一 `core_` 命令 | 0。5 通过、0 失败。 |
| 补充故障 | `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_service::tests::faults_ -- --test-threads=1` | 0。3 通过、0 失败。 |
| 最终编译 | `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0。仅既有 `AlertRule`、`is_restart_nginx` 未使用警告。 |
| 格式 | `rustfmt --edition 2021 --config skip_children=true --check @hostFRustFiles` | 0。覆盖修改表中的七个 Rust 文件。 |
| 空白检查 | `git diff --check -- @hostFRustFiles` | 0。Git 提示后续换行转换。 |
| 新文件空白检查 | 对两项新增 Rust 分别执行 `git diff --no-index --check -- /dev/null <文件>` | 各为 1，表示文件有差异。仅有换行转换提示，未输出空白错误。 |
| 第 08 项原始哈希 | `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 0。三项均匹配 A–E 基线。另用 `Get-FileHash -Algorithm SHA256` 在修改前后复核。 |

| 第 08 项文件 | 原始 Git blob SHA-1 | SHA-256 |
| --- | --- | --- |
| `src-tauri/src/database/mod.rs` | `353324afa0b81aca87b2d6b605155d2749641fd5` | `C11B3796B3CD5CD89FBBAB7261AC0628A5DD15343EC9B29A225D9C26FC9EB44A` |
| `src-tauri/src/services/database_connection.rs` | `a5c111a17fc7e9790307d6e4ff5900dbf4abd61c` | `571B910F3999A7B1A98C3F69B3423237DA75714EF3FC02299D07B5D8BD80CE2E` |
| `src-tauri/src/services/resource_connection.rs` | `038c6c434b22ac4c6ea3a44587571fb4158b78f7` | `51EE031A60E19AE752F96CAEF855F3AA9E476FBBE5D9D0606D08AFA1F5398341` |

## 已知缺口与生产门槛

- F 使用确定顺序和假时钟模拟取消、超时与失效，驱动故障通过合成协议失败终态注入。适配器回调直接返回故障的组合反例、真实并发调度、强杀和掉电未验证。重启证据来自受控 unwind 后重开临时 SQLite。A–E 原模块及全量 Rust 测试未在本轮重跑。
- 生产接入前须先处理第 08 项阻断，再验证生产授权快照、配置与凭据代次权威来源、真实只读执行权限、代次和准入的同步边界、真实驱动取消及停止确认、受控进程树和最小句柄继承、生产审计持久恢复与脱敏、平台边界。真实 keyring、数据库、驱动、网络、AuditService、WebView 和 MCP 均未接入或访问。
- 本轮未暂存、未提交、未推送。

已参考技能 `architecture-design`、`database-ops`、`rust-fundamentals`、`test-development`。
