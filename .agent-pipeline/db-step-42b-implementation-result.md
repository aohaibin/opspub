# 第 42B 项实施回执

**建议通过 42B 并进入独立验收。** 四个历史迁移用例在 Windows 上分两批全部通过。基线为 `fa6542d`，参考 42A 的实施与独立验收回执及数据库通用验收清单。 [42A 实施](db-step-42a-implementation-result.md) · [42A 验收](db-step-42a-review-result.md) · [通用验收](review-checklist.md#数据库与中间件扩展通用验收)

## 实施范围与兼容性

- 代码改动限于 `schema.rs` 测试模块中的四个夹具及其共用辅助函数。夹具正向复用 v7 → v8 来创建 `database_connections` 和原有的服务器、引擎索引，再按原方式设置 v11、v17 或 v19 起点。原测试名和原断言逐条保留。 [测试夹具](../src-tauri/src/database/schema.rs#L770)
- 每例在内存库插入 ID 为 `42` 的合成 PostgreSQL 连接，升级后按主键读取并核对名称、服务器 ID、引擎、主机、端口、用户名、数据库名和回填引用 `database-42`。四例均断言最终 `user_version` 为当前 v25。历史连接表无服务器外键，空服务器用例仍保持 `servers` 为空。 [合成连接断言](../src-tauri/src/database/schema.rs#L783)
- 按字节核对生产代码与基线一致，`git diff --check` 通过。第 08 项的 `database/mod.rs`、`services/database_connection.rs`、`services/resource_connection.rs` 的 SHA-256 前后一致。

## 分批实测

证据目录为 `%TEMP%\opspub-42b-d13b6661`。使用 `git archive` 提取 `fa6542d` 的源码及编译期资源，放入本批修改后的 `schema.rs` 并核对 SHA-256。此构建只纳入提交基线和 42B 改动，可独立归因。工作区候选版本是否影响编译未验证。

在 Windows MSVC Rust 1.96.0 下运行 `python -B <证据目录>\build-42b.py`。脚本用 `rustc --test --edition=2021 --crate-name tauri_lib --cfg desktop --cfg dev` 从隔离的 `src/lib.rs` 重编测试二进制，按 Cargo 指纹复用依赖缓存和 Tauri 的链接参数。首次构建退出 1，原因是隔离归档漏了 `include_str!` 引用的内置文档，见 `build-missing-docs.log`。从同一提交补齐资源后退出 0，`build.log` 仅有基线已有的 `AlertRule` 未构造警告。完整编译参数在 `rustc-args.json`。

运行证据目录的 `test-42b.ps1`，每批以完整 Rust 测试名从 `42b-tests.exe` 执行 `--exact --test-threads=1`。

| 批次 | 用例与实测结果 | 输出 |
| --- | --- | --- |
| v11 与 v19 | `migration_v14_creates_plan_and_policy_tables`、`migration_v19_preserves_tasks_and_accepts_plan_drafts` 均通过。退出 0，2 通过、0 失败、314 过滤，0.01 秒。 | `01-v11-v19.log` |
| 两项 v17 | `migration_v17_freezes_legacy_mcp_wildcards`、`migration_v17_wildcard_without_servers_fails_closed` 均通过。退出 0，2 通过、0 失败、314 过滤，0.01 秒。 | `02-v17.log` |

`rustfmt --check --edition 2021` 在基线和修改版都退出 1，两份输出仅有同一处差异，即既有 v24 用例的 `assert_eq!(execution_metadata, ...)` 换行。日志为 `rustfmt-baseline.log` 和 `rustfmt-updated.log`。

## 安全边界与遗留

- 四例仅访问各自的合成 SQLite 内存库。连接主机用 `fixture.invalid`，凭据引用只按字符串断言。验证期间未读取真实数据或凭据，未调用 MCP，未启动应用。
- v17 两例验证的是迁移写入的范围字符串。生产 MCP 授权问题仍是第 42 项的独立阻断，建议按台账另批处理。v23 来源投影夹具安排在后续批次，第 08 项继续挂起。
- 全量 Cargo 测试、跨平台升级、真实历史库与凭据解引用未验证。本次未暂存、提交或推送。

参考技能为 `database-ops`、`test-development` 和 `bug-detective`。
