# 36B-Host-E 返工 1 独立复验回执

## 结论

本轮目标反例通过，未发现新的阻断项。验收范围仍未完全闭合，因为按收束要求未运行 Host-E 模块全量测试、`cargo check` 和格式检查，首写/终写失败及恢复回归仅做源码核对，未在本轮重新执行。

## 已执行

| 命令 | 结果 | 退出码 |
| --- | --- | ---: |
| `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-e-rework-1-review-target'; cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_audit::tests::recovery_shared_cache_cannot_interrupt_an_active_owner -- --exact --nocapture --test-threads=1` | 首次编译耗时较长，手动停止，未进入测试 | 1 |
| `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'; cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_audit::tests::recovery_shared_cache_cannot_interrupt_an_active_owner -- --exact --nocapture --test-threads=1` | 1 passed，0 failed，271 filtered；退出前输出 `test result: ok` | 0 |
| `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 三个哈希均匹配 Host-E/Host-B 基线 | 0 |

## 共享缓存反例

目标用例在独立测试子进程中调用 `sqlite3_enable_shared_cache(1)`，对同一临时库依次覆盖 `delete` 与 `wal` 日志模式。A 已完成 attempt 首写并进入执行回调，在 A 回调内打开第二个 `HostAudit` 入口。返工实现对第二入口返回 `Unavailable`，因此无法执行恢复、无法准入请求 B，B 回调次数保持为 0。A 回调返回后，A 入口返回成功并核对真实终态 `success`、非负实际耗时和 `not_required` 清理状态。释放首个所有者后重新打开同一库，原终态仍可读。

## 源码核对

- 文件入口将路径转为绝对路径后由 DAO 自行打开，使用 `SQLITE_OPEN_PRIVATE_CACHE`。入口不再接收外部 `Connection`。相关实现位于 `host_audit/sqlite.rs` 的 `SqliteAuditDao::open` 和 `private_cache_flags`。
- 路径调用不启用 URI 标志，且先转换为绝对路径。当前源码未发现可由 `?cache=shared` 覆盖私有缓存标志的入口。该项为静态核对，本轮未另编译 URI 专项探针。
- `host_audit/tests.rs` 保留首写失败、终写失败、恢复补写、重开中断、清理重试和敏感字段投影用例，但本轮因收束要求未重新运行这些过滤项。

## 阻断项

无。本轮唯一重点的共享 SQLite 默认缓存反例已通过，未观察到第二入口恢复、准入或交付 B。

## 非阻断项

- 编译输出包含既有 `AlertRule` 未使用警告。
- 首次使用新临时 target 的命令因编译耗时被停止，退出码为 1。使用已有隔离缓存重跑同一目标测试后通过。

## 未验证

- 本轮未运行 `services::database_agent::host_audit::tests` 模块全量测试、`cargo check` 或 `rustfmt --check`。
- 首写失败、终写失败、恢复补写、重开中断和清理状态重试未在本轮重新执行。
- URI 路径仅做源码静态核对，未编译单独 URI 探针。
- 真实凭据、数据库、驱动、网络、生产入口、跨平台文件锁、强杀/掉电和桌面应用均未访问或验证。

## 第 08 项原始哈希

| 文件 | `git hash-object --no-filters` |
| --- | --- |
| `src-tauri/src/database/mod.rs` | `353324afa0b81aca87b2d6b605155d2749641fd5` |
| `src-tauri/src/services/database_connection.rs` | `a5c111a17fc7e9790307d6e4ff5900dbf4abd61c` |
| `src-tauri/src/services/resource_connection.rs` | `038c6c434b22ac4c6ea3a44587571fb4158b78f7` |

本轮仅新增本回执文件，未修改、暂存或提交候选实现，未访问生产资源。
