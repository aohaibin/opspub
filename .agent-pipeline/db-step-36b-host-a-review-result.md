# 36B-Host-A 独立验收

**结论：通过本批候选范围审查，建议接受宿主纯策略与结构化只读参数校验部分。** 本结论不启用生产入口，不解除第 08 项挂起，也不构成真实连接、凭据或 Agent 执行链路验收。

## 审查范围

仅审查新增的 `src-tauri/src/services/database_agent/host_policy.rs`、`src-tauri/src/services/database_agent/host_policy/tests.rs`，`database_agent.rs` 中的模块声明，以及 `database_connection_ref.rs` 的本批 diff。`database_connection.rs`、`resource_connection.rs` 和 `database/mod.rs` 属第 08 项旧改动，本次未审查其行为、未修改。未修改或提交候选文件。

已读取 `.agent-pipeline/review-checklist.md` 数据库段、36B-Host-A 实现 JSON 与实现结果，以及 36B 宿主契约评审记录。测试只使用候选内的合成身份、策略、连接快照、能力、游标及注入时间，没有创建 `TrustedAuthorization`、签发连接引用、启动 Agent、访问真实凭据、数据库或网络。

## 检查结果

### 阻断项

无。

### 非阻断项

- `database_connection_ref.rs` 的目标校验、范围包含判断和授权签发/消费既有行为保持兼容。新增 `validate_for`、`contains_namespace`、`contains_object` 与 `restrict_to` 均为 `pub(crate)`，没有扩大外部 API。`contains_*` 保持精确字符串比较。`restrict_to` 将授权收窄到单一动作及请求目标，并对集合排序去重，使续页绑定不受策略条目顺序影响。
- `ObjectGrant` 增加 `PartialOrd`/`Ord` 仅用于确定性排序，不改变已有相等语义。目标直接构造时，宿主策略会复用协议 `Identifier` 的非空、长度和控制字符校验。
- `database_agent.rs` 只新增 crate 内 `host_policy` 模块声明。搜索确认候选当前未接入生产调用路径，符合本批边界。
- 编译输出有既存 `dead_code` 警告，涉及 `AlertRule` 和 `is_restart_nginx`。Git 检查报告 LF/CRLF 转换提示。这些均未导致检查失败。

### 实测命令与退出码

以下命令均从仓库根目录在 PowerShell 执行。Cargo 使用离线锁定依赖；测试目标目录为 `%TEMP%\opspub-db36a-target`。

| 命令 | 退出码 | 结果 |
| --- | ---: | --- |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_policy::tests::target_requires_the_exact_shape_and_object_grant -- --exact --test-threads=1` | 0 | 1 passed |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_policy::tests::target_preserves_literal_identifiers_and_rejects_malformed_values -- --exact --test-threads=1` | 0 | 1 passed |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_policy::tests::page_requires_shape_and_enforces_wire_and_host_bounds -- --exact --test-threads=1` | 0 | 1 passed |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_policy::tests::page_requires_matching_internal_cursor_and_uses_its_expiry -- --exact --test-threads=1` | 0 | 1 passed |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_policy::tests::page_rejects_cross_subject_connection_generation_action_target_and_scope -- --exact --test-threads=1` | 0 | 1 passed |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_connection_ref::tests -- --test-threads=1` | 0 | 8 passed |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0 | lib 编译通过 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent.rs src-tauri/src/services/database_connection_ref.rs src-tauri/src/services/database_agent/host_policy.rs src-tauri/src/services/database_agent/host_policy/tests.rs` | 0 | 格式检查通过 |
| `git diff --check -- src-tauri/src/services/database_agent.rs src-tauri/src/services/database_connection_ref.rs` | 0 | 无空白错误，仅有 LF/CRLF 提示 |

测试执行前设置了 `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36a-target'`。六条 `cargo test` 命令合计退出码均为 `0`，其中五个此前未运行的 `target_`/`page_` 用例全部通过，36A 引用模块的 8 个兼容测试全部通过。

### 未验证

- 未验证生产入口接线、宿主认证结果的真实来源、配置与凭据代次快照的生产构造，亦未验证 `VerifiedCursorContext` 如何由生产链路安全地产生。
- 未签发或消费授权引用，未启动 Agent，未测试真实驱动、真实数据库、凭据库、审计落库、网络行为或生产数据。
- 未执行 `pnpm build`、Windows 桌面打包、全量 `cargo test` 或非 Windows 目标检查。本批定向 Rust 测试和 `cargo check --lib` 通过不能替代这些验收。
- 第 08 项文件行为未纳入本次审查，维持挂起；生产入口继续禁用。

## 最终处置

36B-Host-A 候选范围内未发现阻断问题，可将本批纯策略与结构化参数校验作为独立实现结果接受。后续接入 B 阶段请求 ID/会话交接、授权签发消费、真实适配器或生产入口前，仍需单独评审和验证。生产入口和第 08 项保持禁用/挂起状态。
