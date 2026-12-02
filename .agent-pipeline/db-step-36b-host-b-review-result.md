# 36B-Host-B 独立验收报告

## 结论

本批候选在本批范围内通过，未发现阻断项，建议接受 Host-B 的内部交接实现。生产入口、真实凭据、真实数据库和真实网络仍保持未启用。

验收范围仅包括新增或本批差异中的以下文件：

- `src-tauri/src/services/database_agent/host_handoff.rs`
- `src-tauri/src/services/database_agent/host_handoff/tests.rs`
- `src-tauri/src/services/database_agent.rs`
- `src-tauri/src/services/database_agent/transport.rs`
- `src-tauri/src/services/database_connection_ref.rs`

依据包括 `.agent-pipeline/review-checklist.md` 数据库段、36B-Host-B 实现记录、36A 复验报告及 Host-B 既有候选结果。未修改候选代码，未提交变更。

## 实际验证

所有命令均在仓库根目录执行，使用隔离目标目录 `C:\Users\ao\AppData\Local\Temp\opspub-db36b-host-b-review-target`，并带 `--offline --locked`。

| 命令 | 结果 | 退出码 |
| --- | --- | ---: |
| `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'; cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_handoff::tests -- --nocapture --test-threads=1` | 7 passed，0 failed | 0 |
| `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'; cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_connection_ref::tests -- --nocapture --test-threads=1` | 8 passed，0 failed | 0 |
| `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'; cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::tests -- --nocapture --test-threads=1` | 12 passed，0 failed | 0 |
| `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'; cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 编译检查完成，只有既有 `dead_code` 警告 | 0 |
| `git hash-object src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | `353324afa0b81aca87b2d6b605155d2749641fd5`、`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`、`038c6c434b22ac4c6ea3a44587571fb4158b78f7`，与 36B 实现记录一致 | 0 |

## 合成边界复查

- 统一请求 ID：预留请求的 `RequestCorrelation.request_id` 被复用于引用签发、引用消费和 JSON-RPC 请求帧。五种 v1 请求形状均通过，重签发同一预留请求被拒绝。
- 会话与传输绑定：会话 UUID、会话代次和 `TransportIdentity` 均在预留、签发、交接和取帧阶段核对。错误会话或错误传输均拒绝。
- 过期：宿主预算和授权截止时间均在签发、交接、取帧阶段重新核对。连接引用 TTL 受 30 秒上限约束，迟到签发、交接和取帧均未调用传输。
- 并发一次准入：双线程交接只有一个成功，只有一个合成传输回调，另一方得到重放错误。
- 撤销与交接竞争：关闭和交接共用宿主状态锁。交接先赢时会登记在途任务，关闭返回在途数量并阻止取帧。关闭先赢时交接被拒绝，关闭后不再接受新预留或新签发。
- 关闭后拒绝：关闭会撤销待用引用并将会话置为 `Closed`。重复关闭仅返回当前在途数量，不能恢复接单。
- 重启旧代次：退役后新会话得到新的 UUID、传输身份和递增代次。旧会话的预留、引用和交接均被拒绝。
- 有界回收：单代次成功签发数量上限为 1024，过期引用可主动回收，回收不释放已使用的请求 ID。达到上限后，即使引用过期也不会重新启用旧请求 ID。

## 阻断项

无。

## 非阻断项

- `cargo test` 和 `cargo check` 输出了既有 `AlertRule`、`is_restart_nginx` 未使用警告，不影响本批行为。
- Host-B 仍是宿主内部交接模块，当前验证没有证明它已经接入生产数据库入口或真实 Agent 执行链。按本批范围这属于未验证边界，不构成候选内部交接逻辑的阻断。

## 未验证

- 未启动桌面应用或生产入口。
- 未访问真实凭据、数据库、驱动、远程主机或网络。
- 未验证真实 Agent 进程退出、子进程树回收、管道身份来源、配置/凭据轮换和审计落库。
- 未执行全量 `cargo test`、前端 `pnpm build`、Windows 打包或非 Windows 构建。
- 未验证 Host-Handoff 与实际 Agent 生命周期的生产组合接线。现有测试仅使用合成监督器、合成时钟、合成传输和内存状态。

## 文件与工作区说明

本报告是本轮唯一新增交付文件。候选文件未修改，未执行提交。工作区中其他会话已有改动未触碰。
