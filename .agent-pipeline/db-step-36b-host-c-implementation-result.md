# 36B-Host-C 实施结果

**候选通过定向验证，建议进入独立验收。** 第 08 项的三个原始文件哈希均匹配实施前及 Host-B/E 验收基线。生产入口继续关闭。

实施依据为 Host-C 任务单、宿主契约及其独立复验、Host-A/B/E 验收记录和数据库段验收清单。参考 `architecture-design`、`rust-fundamentals` 和 `test-development`。[任务单](db-step-36b-host-c-implementation.json) · [契约](db-step-36b-host-contract-result.md) · [契约复验](db-step-36b-host-contract-review-rework-1.md) · [Host-A 验收](db-step-36b-host-a-review-result.md) · [Host-B 验收](db-step-36b-host-b-review-result.md) · [Host-E 复验](db-step-36b-host-e-review-rework-1-result.md) · [验收清单](review-checklist.md#数据库与中间件扩展通用验收)

## 实现边界

- Host-A 冻结连接 ID、配置与凭据代次、授权范围、动作、目标、分页和截止时间。Host-C 在 Host-B 消费引用前复核两种代次，复核失败即撤销这条待用引用。成功消费后，Host-C 持有 Host-B 的在途登记。[消费入口](../src-tauri/src/services/database_agent/host_execution.rs#L236)
- 合成配置按连接 ID 存储，合成凭据按 `credentials_ref` 存储。两个来源分别分配进程内不复用的代次，覆盖同值替换和删除重建。同引用轮换只推进凭据代次。构造冻结快照仅查询代次元数据。[配置与凭据来源](../src-tauri/src/services/database_agent/host_execution.rs)
- 读取时复核会话、截止时间和两种代次，只取得预期代次的秘密。读取以后再复核并登记适配器任务，登记时已生成与请求关联的取消句柄。代次更新获取来源锁，消费、读取和准入先取来源锁再取会话锁，关闭接单获取会话锁。适配器回调在释放两把锁以后执行。[读取与驱动准入](../src-tauri/src/services/database_agent/host_execution.rs#L288) · [Host-B 交接](../src-tauri/src/services/database_agent/host_handoff.rs)
- 缺失、损坏、锁定、不可用和空凭据均收敛为固定认证失败。已读取秘密由单次执行借用，拒绝或回调结束时释放该次持有。适配器返回固定形状，错误只向 Host-E 提供固定类别。[固定错误投影](../src-tauri/src/services/database_agent/host_execution.rs)

## 分批实测

| 批次 | 观察结果 |
| --- | --- |
| 代次与认证 | 稳定版本读取一次、回调一次。主机、端口、账户、命名空间、TLS 改动及配置重建更新配置代次。凭据重建和重建来源均无法使旧快照重新有效。五种认证故障均触发零次回调。 |
| 消费前轮换 | 同引用轮换后，旧请求得到凭据代次失效，待用引用撤销，读取与回调均为零。新冻结请求取得新秘密，仅回调一次。 |
| 消费后、读取前轮换 | 旧请求在读取前失败，读取与回调均为零，未登记取消句柄。 |
| 读取后、准入前变更 | 凭据轮换和配置改动分别使旧任务失败，已完成一次读取，回调为零。通过 `Weak::strong_count` 核对执行引用释放，轮换后旧秘密的持有数归零。 |
| 会话与一次性执行 | 双线程争用同一引用仅有一个读取、登记和回调。关闭接单或预算耗尽先于读取或准入时，回调为零。准入先行时，回调开始即可查询取消句柄，Host-B 在途登记阻止会话提前退役，回调结束后释放登记。 |
| 敏感投影 | 序列化真实 v1 请求并复核请求 ID。扫描原秘密与轮换秘密在帧、固定错误、进程日志、标准输出和标准错误，以及 Host-E 的 `Completion` 和 `AuditError::Operation` 固定投影中均无匹配。隔离日志捕获子进程确实执行一个用例，临时工作目录保持为空。 |

## 命令与退出码

命令从仓库根目录在 PowerShell 执行。Cargo 使用既有隔离缓存，设置为 `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'`。

| 命令 | 退出码 | 结果 |
| --- | ---: | --- |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::generations_ -- --test-threads=1` | 101 | 首次编译发现测试断言依赖协议类型未实现的比较或调试 trait。已改用现有转换和固定断言。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::generations_ -- --test-threads=1` | 0 | 修正后通过 4 项，随后对最终源码重跑通过 4 项。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::race_ -- --test-threads=1` | 0 | 通过 6 项。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests::projections_ -- --test-threads=1` | 0 | 通过 1 项，隔离子进程也通过 1 项。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_handoff::tests -- --test-threads=1` | 0 | 通过 7 项兼容测试。 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0 | 仅有既有 `AlertRule`、`is_restart_nginx` 未使用警告。 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent.rs src-tauri/src/services/database_agent/host_handoff.rs src-tauri/src/services/database_agent/host_execution.rs src-tauri/src/services/database_agent/host_execution/tests.rs` | 0 | 四个 Rust 文件格式通过。 |
| `git diff --check -- src-tauri/src/services/database_agent.rs src-tauri/src/services/database_agent/host_handoff.rs` | 0 | 无空白错误。Git 输出既有 LF 转 CRLF 提示。 |
| `git -c core.autocrlf=false diff --no-index --check -- /dev/null src-tauri/src/services/database_agent/host_execution.rs` | 1 | 新文件与空文件有差异，无空白错误输出。 |
| `git -c core.autocrlf=false diff --no-index --check -- /dev/null src-tauri/src/services/database_agent/host_execution/tests.rs` | 1 | 新文件与空文件有差异，无空白错误输出。 |
| `git hash-object --no-filters` 逐项核对下表所列文件 | 0 | 第 08 项的实施前后哈希一致。 |

## 原始文件哈希

| 路径 | Git blob SHA-1 |
| --- | --- |
| `src-tauri/src/database/mod.rs` | `353324afa0b81aca87b2d6b605155d2749641fd5` |
| `src-tauri/src/services/database_connection.rs` | `a5c111a17fc7e9790307d6e4ff5900dbf4abd61c` |
| `src-tauri/src/services/resource_connection.rs` | `038c6c434b22ac4c6ea3a44587571fb4158b78f7` |
| `src-tauri/src/services/database_agent.rs` | `34a46903434a7504d2c796e25d64014a4dbb2a8a` |
| `src-tauri/src/services/database_agent/host_handoff.rs` | `4799f5f3d11c415aa3969873322c8b4f56e27d39` |
| `src-tauri/src/services/database_agent/host_execution.rs` | `e7bae79156ba58abf509e9321f26ca176a5d5d94` |
| `src-tauri/src/services/database_agent/host_execution/tests.rs` | `f11be8ba4e55be2188b66f326e2f128f0f329267` |

## 未验证与需决策

- 本轮只运行内存合成链路及 Host-B 兼容测试。生产入口、真实 Agent、keyring、`AuditService`、审计持久化、数据库、驱动和网络均未运行。秘密释放证据来自合成缓冲的引用计数。生产内存清除、全量测试、桌面打包和跨平台构建待验证。
- Host-D 的变更后撤销、自动取消、迟到结果丢弃和停止确认留待其批次验收。当前可取出的取消句柄仅用于验证在途登记和句柄生命周期。
- 第 08 项裁决时，建议分别明确生产配置和凭据的代次权威来源。凭据来源应提供同一引用下轮换仍可观察的代次以及按预期代次读取的语义，并证明两种代次变更、会话关闭和驱动准入可以确定先后。

交付为四个 Rust 文件及本报告。HEAD 为 `e32f8eb2ab6eaf07a4db9e648f888c4ffa3cc10b`，暂存区为空。
