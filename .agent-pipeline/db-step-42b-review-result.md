# 第 42B 项独立验收回执

2026-12-03，`opspub`，基线与验收时 HEAD 同为 `fa6542dd3ede3feb401a0cb4d0a52910a5825243`。依据为[数据库通用验收清单](review-checklist.md#数据库与中间件扩展通用验收)、[42B 派单](db-step-42b-implementation.json)、[42B 实施回执](db-step-42b-implementation-result.md)、[42A 独立验收](db-step-42a-review-result.md)及[第 42 项台账](../docs/tasks/active/task-20261201-database-middleware-expansion.md#阶段-6统一回归和发布)。

**建议通过 42B。** 四个历史迁移夹具补齐了对应版本应有的连接表和两个索引。四个原用例均通过独立复跑，旧断言全部保留，四条合成连接均升至 v25。第 42 项整体验收仍受旧 MCP 授权问题阻断。

## 批次一 · 源码范围与隔离来源

- `git diff --no-ext-diff --unified=12 fa6542d -- src-tauri/src/database/schema.rs` 显示改动均在第 762 行起的 `#[cfg(test)]` 模块。对比基线 Git blob 与工作副本，换行统一为 LF 后，前 761 行逐字节相同，SHA-256 为 `d03ea18e0860c075b137c46b1b43c90901da0d63c3a393bf6828a49624df256e`。`git diff --check fa6542d -- src-tauri/src/database/schema.rs` 退出 0。基线和修改版的 `rustfmt` 日志内容各只有同一处既有 v24 断言换行差异。 [测试模块](../src-tauri/src/database/schema.rs#L762)
- 用 `git ls-tree -r -z fa6542d` 核对 `%TEMP%\opspub-42b-d13b6661\source` 的 267 个文件。74 个原始字节匹配提交，192 个仅归一化 CRLF 后匹配，`src-tauri/src/` 缺失 0 个。唯一补丁文件 `schema.rs` 与工作副本原始 SHA-256 同为 `be8f661bfef1afae45c02463a29eeb81edd68c42b5778cc7cd21fc128b598a70`。结合 `build-42b.py`、`rustc-args.json` 和 `build.log`，构建记录的 Rust 入口是隔离目录下的 `src/lib.rs`，编译退出 0。复用的 `42b-tests.exe` SHA-256 为 `45d00097d8ad9c06481ac7ed4af2aa6a4bdec216e4e98ff423f8e95075e73510`。
- 第 08 项的 `database/mod.rs`、`services/database_connection.rs`、`services/resource_connection.rs` 在隔离源码中依次匹配基线 blob `c343b79f`、`68c76f6e`、`0fd108d5`，均与工作区候选内容不同。复跑使用上述隔离产物。候选继续挂起，其合并后的编译和行为未验证。

## 批次二 · 历史起点与 SQL 实测

通过标准输入运行 `python -B -`，从当前 `schema.rs` 提取四个夹具的建库与插入 SQL，再按版本回放生产迁移 SQL。使用 SQLite 3.42.0 的 `:memory:`。历史对照取自 `6d24dea`、`e1b32ec`，以及在 `e1b32ec` 的 v17 上继续执行 `7c42494` 的两段迁移得到的 v19。通过 `PRAGMA table_info`、`index_list`、`index_info` 和 `foreign_key_list` 对比，四个夹具的连接表均与相应历史版本一致。每表 16 列，两个索引分别为 `idx_database_connections_server(server_id)`、`idx_database_connections_engine(engine)`，连接表外键 0 个。起始 `sensitive_entries` 均无 `source_projected`。 [历史建表步骤](../src-tauri/src/database/schema.rs#L492) · [夹具准备](../src-tauri/src/database/schema.rs#L770)

| 旧用例 | 升级前实际结构与记录 | 升级后旧断言与实测读数 |
| --- | --- | --- |
| `migration_v14_creates_plan_and_policy_tables` | v11，`servers` 空，`mcp_tokens` 空。 | 4 处旧断言保留。版本 25，目标表 7 个，计划字段 5 个，内置阻断规则 4 条。 |
| `migration_v19_preserves_tasks_and_accepts_plan_drafts` | v19，1 条合成 token，旧任务及步骤各 1 条，保留原夹具的精简计划表。该夹具未建 `servers`。 | 4 处旧断言和草稿插入的成功检查保留。版本 25，旧任务 `queued`，`skill_ids` 为 `[]`，旧步骤 1 条，新增 `draft` 成功。 |
| `migration_v17_freezes_legacy_mcp_wildcards` | v17，2 条 SSH、1 条 RDP、3 条合成 token。 | 4 处旧断言保留。两条通配范围均得到 `prod-a,stage-b` 和 `disk_usage,list_servers,port_check,service_status,system_info,tail_log`，显式范围仍为 `prod-a` / `system_info`。新增版本断言，读数 25。 |
| `migration_v17_wildcard_without_servers_fails_closed` | v17，空 `servers` 与 1 条通配 token，连接表无服务器外键。 | 1 处旧断言保留，范围为 `__no_servers_at_migration__`，服务器数仍为 0。新增版本断言，读数 25。 |

四例各有且仅有 1 条连接，按主键 `42` 读到名称 `legacy-postgres`、服务器 ID `1`、引擎 `postgresql`、主机 `fixture.invalid`、端口 `5432`、用户名 `fixture-user`、库名 `legacy-db`。独立 SQL 回放的 16 个原字段逐值一致，新增字段按列序为 `sql`、`remote-cli`、`{}`、`psql`、`legacy-db`、`database-42`、`{}`，四例 `integrity_check` 均为 `ok`。Rust 四例通过共用辅助函数核对题定连接字段及 `credentials_ref`，分别检查最终版本。 [连接断言](../src-tauri/src/database/schema.rs#L783) · [v25 回填](../src-tauri/src/database/schema.rs#L258)

## 批次三 · 定向 Rust 复跑

在 `%TEMP%\opspub-42b-d13b6661\source` 运行 `& $exe @group --exact --test-threads=1`，`@group` 由下列短名加前缀 `database::schema::tests::` 组成。`APPDATA`、`LOCALAPPDATA`、`USERPROFILE`、`HOME`、`TEMP`、`TMP` 指向该证据目录下的 `profile`。本轮直接采集标准输出，保留实施方的原日志。

| 批次 | 运行用例 | 独立复跑 | 实施方日志 |
| --- | --- | --- | --- |
| v11 与 v19 | `migration_v14_creates_plan_and_policy_tables`、`migration_v19_preserves_tasks_and_accepts_plan_drafts` | 退出 0，2 通过，0 失败，0 忽略，314 过滤，0.01 秒。 | `01-v11-v19.log` |
| 两个 v17 | `migration_v17_freezes_legacy_mcp_wildcards`、`migration_v17_wildcard_without_servers_fails_closed` | 退出 0，2 通过，0 失败，0 忽略，314 过滤，0.01 秒。 | `02-v17.log` |

## 阻断项

- **42B 范围内无阻断。**
- **第 42 项整体仍阻断。** 42A 已记录旧 MCP 授权范围歧义。42B 的空服务器用例检查的是落库字符串，生产授权判定仍待独立修复和复验。 [42A 阻断证据](db-step-42a-review-result.md#批次三--独立-sqlite-回放与发布阻断)

## 非阻断项与未验证

- 夹具保留原有精简表。历史对照确认了本批补齐的连接表及索引，完整历史库的表结构和启动兼容性未验证。既有 v24 断言格式差异列为非阻断。
- Rust 复跑复用隔离产物，独立重编、全量 Cargo 测试、并发或中断升级、跨平台、真实历史库、凭据解引用与桌面入口均未验证。本轮仅使用本地合成内存库，无应用启动、MCP 调用或真实应用数据及凭据访问。

## 建议裁决

建议通过 42B 并由实现方在总控裁决后单独提交 `schema.rs` 的测试改动。第 08 项继续挂起，v23 来源投影夹具与旧 MCP 授权问题分别验收。建议继续保留第 42 项整体验收阻断。

已参考技能 `check`、`database-ops`、`test-development`。
