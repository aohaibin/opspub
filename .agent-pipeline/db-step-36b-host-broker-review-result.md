# 36B-Host-Architecture 独立验收

**结论：通过，无阻断项。** 本报告仅验收提交 `e413b23` 的 Host Broker、执行准入和交接代码。未修改实现代码，未提交。

已参考技能：`check`、`bug-detective`。

## 阻断项

无。对本次指定检查范围，未找到可复现的授权绕过、凭据代次混用、一次性引用并发重放、跨连接读取、敏感结果泄漏、预算绕过或核心首屏读取不可用问题。

## 非阻断项

- Broker 仅接受首屏请求，`issue` 在带游标时返回 `invalid_parameters`。[host_broker.rs:207](../src-tauri/src/services/database_agent/host_broker.rs#L207) Host-F 的通用请求构造仍会把已验证游标交给宿主请求帧。[host_handoff.rs:488](../src-tauri/src/services/database_agent/host_handoff.rs#L488) 这符合实现日志声明的边界，但本次没有端到端验证 Broker 与 Host-F 多页查询的组合。
- 凭据提供器、数据库适配器和真实 Agent 传输仍是合成注入，本次未验证真实 keyring、生产驱动、AuditService 或安装态运行。[host_broker.rs:153](../src-tauri/src/services/database_agent/host_broker.rs#L153)

## 检查与反例

- `HostBroker::claim` 在目标、动作和页大小与签发记录不符时返回 `scope_denied`，正确匹配时在凭据读取前从 Broker 映射移除引用。[host_broker.rs:293](../src-tauri/src/services/database_agent/host_broker.rs#L293) 并发同引用仅一方通过，执行后重放得到 `reference_unavailable`。复现由 `concurrent_claim_executes_once_and_replay_fails` 覆盖。
- 跨连接目标、不同对象、动作和页大小被逐项篡改时均在凭据读取前拒绝，且原请求仍可成功执行，说明错误请求不会借用错误目标，也不会误消费有效授权。复现由 `rejects_cross_resource_target_operation_and_page_without_reading_credentials` 覆盖。
- Host-C 消费期间校验冻结的连接配置代次和凭据代次，读取预期代次凭据；适配器回调后再次校验会话、预算和连接版本，轮换或超时则不交付迟到结果。[host_execution.rs:306](../src-tauri/src/services/database_agent/host_execution.rs#L306) [host_execution.rs:418](../src-tauri/src/services/database_agent/host_execution.rs#L418) 对应代次轮换、过期、关闭和并发消费测试通过。
- 结果投影核对目标、动作、行列形状、敏感标记及行列、单元格、原始文本和最终 JSON 上限。行文本只返回遮盖标记，敏感列或单元格拒绝整份响应。[host_broker.rs:318](../src-tauri/src/services/database_agent/host_broker.rs#L318) [host_broker.rs:385](../src-tauri/src/services/database_agent/host_broker.rs#L385) 测试覆盖显式敏感标记、错误形状和结果上限。
- 错误响应只携带稳定代码及已认领请求的关联 ID。Host Broker 将引用过期、预算到期、会话撤销、代次失效、认证失败和适配器失败分别映射；成功认领后的凭据和适配器错误均已消耗引用。[host_broker.rs:243](../src-tauri/src/services/database_agent/host_broker.rs#L243) [host_broker.rs:64](../src-tauri/src/services/database_agent/host_broker.rs#L64)

## 实际验证

已阅读 `.agent-pipeline/review-checklist.md` 和实现方记录的完整命令、退出码及未验证项 `.agent-pipeline/db-step-36b-host-broker-implementation-result.md`。实现方记录 Host 相关测试 65 项通过，本次另行重跑：

| 命令 | 结果 |
| --- | --- |
| `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'; cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_broker::tests -- --test-threads=1` | 退出码 0，12 项通过 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_execution::tests -- --test-threads=1` | 退出码 0，11 项通过 |

构建输出只有既有 `AlertRule` 未使用警告。未运行全量测试、真实驱动/Agent 集成测试或 Tauri 打包验证。
