# 第 42A 项独立验收回执

验收日期为 2026-12-03，分支为 `opspub`。审阅了数据库扩展通用验收、42A 派单及实施回执、第 08 项复验回执、台账中的第 42 项和状态快照。 [通用验收](review-checklist.md#数据库与中间件扩展通用验收) · [42A 派单](db-step-42a-implementation.json) · [实施回执](db-step-42a-implementation-result.md) · [第 08 项复验](db-step-08-review-3-result.md) · [任务台账](../docs/tasks/active/task-20261201-database-middleware-expansion.md#阶段-6统一回归和发布)

**裁决建议为通过 42A 对五次失败的归因，阻断第 42 项的旧 MCP 授权升级验收。** 两个提交上的四次缺表和一次重复列均可由夹具解释。独立试验另找到了两种可由历史正常入口产生的 v17 数据，升级到 v25 后会让旧授权匹配到迁移时未获授权的服务器。建议否决用五个夹具对照判定旧数据兼容整体通过。

## 批次一 · 原始日志、两个提交和历史 DDL

- 先直接读取两份第 08 项测试日志。基线日志第 200–233 行是 **186 通过、5 失败、3 忽略**，候选日志第 260–293 行是 **194 通过、5 失败、3 忽略**。两份都给出了完全一致的五个失败点和 SQLite 错误。候选日志记录的是第 08 项测试产物，42A 的第二个提交另用归档二进制复验。 [基线日志](<C:/Users/ao/AppData/Local/Temp/opspub-step08-baseline-tests.log>) · [候选日志](<C:/Users/ao/AppData/Local/Temp/opspub-step08-cargo-test.log>)
- `git show -s --format='%H %s'` 核对第 07 项为 `6b3f72faf13c0622f2f30334f59306ac2a977887`，审查时 HEAD 为 `3d45c8183a6e1640cf4834b40d643c6305de0cfc`。两版 `schema.rs` 和 `sensitive.rs` 的 Git blob 相同。两版 `database/mod.rs` 的 blob 不同，差异是连接能力快照的读取，`Database::init` 路径一致。对两组归档中的三个文件和下列三个历史 `schema.rs`，用 `git -c core.autocrlf=true hash-object --path=<仓库相对路径> <归档文件>` 核对，均与对应 Git blob 一致。归档是 Windows CRLF，原始字节哈希与 Git blob 有差异。
- 用 `git show <ref>:src-tauri/src/database/schema.rs` 查到创建连接表和两个索引的真实来源是 `61c425d` 的 v7 → v8。实施夹具以 `6d24dea` 生成 v11、`e1b32ec` 生成 v17、在同一 v17 来源上用 `7c42494` 两步生成 v19，另用 `7c42494` 完整迁移生成 v23，均与历史代码相符。`be55cc0` 的 v23 → v24 仅新增待投影标志，v25 接着新增连接元数据。 [建连接表](../src-tauri/src/database/schema.rs#L492) · [v23 → v25](../src-tauri/src/database/schema.rs#L245)

## 批次二 · 五项定向复验与断言覆盖

沿用 `%TEMP%\opspub-42a-a6005efa\{6b3f72f,3d45c81}\42a-tests.exe` 两个归档产物。每个进程的工作目录是对应归档，`APPDATA`、`LOCALAPPDATA`、`USERPROFILE`、`HOME`、`TEMP` 和 `TMP` 指向对应的 `profile-<ref>` 隔离目录。运行 `& $exe @original --exact --test-threads=1`，原用例为下表五个完整名称。再运行 `& $exe @historical --exact --test-threads=1 --nocapture`，对照为实施回执批次二列出的五个 `step42a_historical::` 测试。 [对照命令](db-step-42a-implementation-result.md#批次与实测命令)

| 提交 | 原五例 | 历史对照 |
| --- | --- | --- |
| `6b3f72f` | 退出 101，0 通过、5 失败、200 过滤 | 退出 0，5 通过、0 失败、200 过滤，0.91 秒 |
| `3d45c81` | 退出 101，0 通过、5 失败、322 过滤 | 退出 0，5 通过、0 失败、322 过滤，0.92 秒 |

| 原用例与失败位置 | 对照读数 |
| --- | --- |
| `database::schema::tests::migration_v14_creates_plan_and_policy_tables`，869 行 | 声明的初始版本为 v11。手工拼出的库缺连接表。完整 v11 → v25 保留原断言覆盖，独立逐名验证 7 个表和 5 个计划字段，内置阻断规则 4 条。 |
| `database::schema::tests::migration_v17_freezes_legacy_mcp_wildcards`，944 行 | 手工 v17 缺连接表。完整 v17 → v25 时，`*` 配 `readonly` 和 `*` 配 `*` 都准确固化为两个 SSH 别名及 6 个原用例指定工具，排除 RDP，保留显式别名和 `system_info`。另用原 SQL 独立逐值比对。 |
| `database::schema::tests::migration_v17_wildcard_without_servers_fails_closed`，977 行 | 手工 v17 缺连接表。完整空服务器 v17 → v25 得到原断言要求的 `__no_servers_at_migration__`。这条断言只检查数据库字符串。批次三验证了后续匹配。 |
| `database::schema::tests::migration_v19_preserves_tasks_and_accepts_plan_drafts`，1018 行 | 手工 v19 缺连接表。`migrate` 会继续尝试 v25。历史 v19 → v25 保留原任务 `queued`、技能快照 `[]` 和一个原步骤，接受草稿。独立回放还比对了整个旧步骤元组。 |
| `services::sensitive::tests::legacy_sources_only_expose_fixed_labels_and_standalone_placeholders`，598 行 | 原例在 v25 只删 `source_projected` 并声明 v23，仍含 `category`。真实 v23 两列皆无。归档对照走 `Database::init` 和 `SensitiveService`，通过 8 条列表与 CSV 来源投影、两个标记搜索零命中、8 个零投影标志、库内旧值保留及关闭重开后结果相同。原测试的搜索辅助函数还逐标记断言**过滤后的 CSV 只有表头**及**全量 CSV 无标记**。回执和标准输出未逐项呈现这两个检查，暂按证据缺口处理，夹具修复须保留原辅助函数。 |

四个缺表例均在 `migrate` 的 `expect` 收到 `no such table: database_connections`。重复列例在重开的 `expect` 收到 `duplicate column name: category`。五者都指向 v24 → v25 的首条 DDL，均发生在原业务断言前。四个 Rust 对照均到 v25、SQLite 3.45.0、`integrity_check=ok`、外键违规 0，重复迁移仍只有一条合成连接。v19 的历史 DDL 已允许 `draft`，这里的草稿插入验证的是升级后能力保留。 [原迁移断言](../src-tauri/src/database/schema.rs#L853) · [原脱敏搜索辅助函数](../src-tauri/src/services/sensitive.rs#L477)

## 批次三 · 独立 SQLite 回放与发布阻断

用 PowerShell 将试验脚本从标准输入送入 `python -B -`。脚本从 `git show` 提取各 `migrate_vN_to_vM` 的 Rust SQL 字符串并解码，按 `PRAGMA user_version` 顺序在 SQLite 3.42.0 内存库执行，旧版本的单独 `set_version` 同样回放。升级前验证历史结构和数据，匹配阶段按两提交的 `server_allowed` 纯逻辑读取结果。两版 SQL 相同，以下读数在两版均复现。

| 合成历史路径或分支 | 两个目标提交的读数 |
| --- | --- |
| v9、v11、v17、v19、v23 → v25 | PostgreSQL 样本 16 个原字段逐值保留，包括生产保护、隧道、AI 档位和时间戳。新增 7 字段符合预期，引用为 `database-42`，完整性检查为 `ok`，外键违规 0。历史服务的凭据账号格式同为 `database-{id}`。 |
| v25 回填失败和重试 | SQLite authorizer 在 `UPDATE database_connections` 拒绝 `category` 回填。失败时仍是 v24、事务仍打开、事务内已有新增列。显式回滚后版本、原行和列定义恢复。撤销故障后重跑到 v25，引用正确。此读数验证 SQL 事务，Rust 的初始化失败和 WAL 并发路径未做注入。 |
| v17 普通别名与无服务器的对照 | 正常 SSH 别名在快照中保留，RDP 和迁移后新增的普通别名均排除。无服务器的快照对迁移后新增的普通别名保持空。 |
| **阻断一 · 空授权标记与合法别名冲突** | 在真实 v17 DDL 上创建默认通配范围的合成记录，迁移时无服务器。到 v25 后，范围保存为 `__no_servers_at_migration__`。加入与该标记同名的合成服务器后，该范围匹配 1 台，预期 0 台。 |
| **阻断二 · 逗号别名被拆成多个范围** | v17 中单个含逗号的合法 SSH 别名按原样写入快照。升级后，该原服务器无法由快照匹配，匹配到的是后来新增、别名恰等于其中一段的合成服务器。预期仅匹配原服务器。 |

历史 v17 的服务器新增和编辑入口允许这两种别名，旧 MCP 范围规范化保留单独的 `*`。v17 → v18 将别名用逗号拼接，将空集合保存为普通字符串。当前 `server_allowed` 按逗号切分并比较别名，`list_servers_response` 直接使用它，两种迁移结果也都通过已存范围的通配检查。由此可确认实际迁移 SQL 和当前范围解释之间存在授权缺陷。动态证据限于合成 SQLite 和匹配逻辑，MCP 服务、远端探测和令牌认证均未执行。 [历史服务器入口](../src-tauri/src/services/server.rs#L51) · [表单校验](../src-tauri/src/services/server_form.rs#L29) · [授权迁移](../src-tauri/src/database/schema.rs#L70) · [存量范围检查](../src-tauri/src/services/mcp.rs#L802) · [服务器列表](../src-tauri/src/services/mcp.rs#L2606) · [范围匹配](../src-tauri/src/services/mcp.rs#L2647)

## 非阻断项、未验证与建议裁决

- **原五例可拆为两批修复。** 第一批只换四个迁移测试的夹具，保留原断言并核对版本和连接保留。第二批用正向历史 DDL 构造 v23，保留八组投影、原搜索辅助函数、CSV 和库内存量断言。建议否决吞掉缺表或重复列后推进 `user_version` 的处理。
- **授权问题单独修复后再验第 42 项。** 建议采用无歧义的快照格式，将空集合与任何服务器标识区分。回归覆盖源版本带特殊别名、迁移时无服务器、迁移后新增服务器和正常显式范围。已升级且无法可靠恢复原授权集合的歧义范围，建议拒绝匹配，等待重新确认授权。
- **仍未验证。** 原测试与正向对照复用了既有 Rust 二进制，未独立重编。v23 的两条辅助 CSV 断言仍需在夹具修复中明确给出。实际发布包的版本覆盖、全量构建和通过率、并发启动或进程中断、真实历史文件、旧凭据解引用、真实应用入口、全部 AI 设置和跨平台升级均未验证。第 08 项候选仍按派单挂起。

验证仅使用本地合成 SQLite。仓库写入限本回执。参考技能为 `check`、`database-ops`、`git-workflow`、`bug-detective` 和 `test-development`。
