# 第 42A 项实施回执

复核日期为 2026-12-03。分支为 `opspub`。第 07 项基线为 `6b3f72faf13c0622f2f30334f59306ac2a977887`，当前已提交基线为 `3d45c8183a6e1640cf4834b40d643c6305de0cfc`。依据为 [第 42 项任务](../docs/tasks/active/task-20261201-database-middleware-expansion.md#阶段-6统一回归和发布)、[通用验收清单](review-checklist.md#数据库与中间件扩展通用验收)、[第 08 项复验回执](db-step-08-review-3-result.md)和 `state.json` 的 `databaseExpansion`。

## 结论

**建议通过 42A 调查，保留第 42 项整体验收待办。** 两个提交中，原五项用例均失败，五个按历史迁移构造的对应合成夹具均通过。四个原夹具遗漏了其版本应已有的 `database_connections` 表。另一个把已含 v25 字段的库标记为 v23，重放时触发重复列。现有证据支持两批测试夹具修复。**建议否决基于这五个报错直接改生产迁移的方案**，包括把缺表或重复列吞掉后标记升级成功。第 08 项继续挂起。

## 批次与实测命令

**批次一，冻结版本并复现原断言。** `git rev-parse HEAD` 给出上述当前基线。`git diff --quiet 6b3f72f 3d45c81 -- src-tauri/src/database/schema.rs src-tauri/src/services/sensitive.rs` 退出 0，两个文件在这段提交范围内相同。历史日志 `%TEMP%\opspub-step08-baseline-tests.log` 记录 186 通过、5 失败、3 忽略，`%TEMP%\opspub-step08-cargo-test.log` 记录 194 通过、5 失败、3 忽略。两份日志均记录下列同一组失败；本轮只运行授权的五个原用例及对应对照。

在 `%TEMP%\opspub-42a-a6005efa` 中按 Git 提交分别用 `git archive --format=tar --output=$archive $ref -- <源码与编译资源>`、`tar.exe -xf $archive -C $src` 提取，退出 0。主输入为 `src-tauri/src`、Cargo 清单与锁、Tauri 配置、capabilities 及编译期引用的已提交资源。工作区的第 08 项候选文件只作内容哈希核对。编译和测试进程的 `APPDATA`、`LOCALAPPDATA`、`USERPROFILE`、`HOME`、`TEMP`、`TMP` 均指向该次隔离目录内各版本专用目录。

用 Windows MSVC Rust 1.96.0 复用仓库已有 Cargo 编译缓存。对两个版本分别读取 `target/debug/.fingerprint/tauri-53af0ea3fdafbbb9/test-lib-tauri_lib.json` 和 `tauri-176175725e7c4726/test-lib-tauri_lib.json`，按其中的指纹匹配 `--extern name=rlib`。通过标准输入 `include!` 提取的原版 `src/lib.rs`，并附加只读写合成内存库或临时库的试验模块。实际命令形态为：

```powershell
$probe | rustc --edition=2021 --crate-name tauri_lib --test --cfg desktop --cfg dev `
  -C debuginfo=0 -L "dependency=$cache/deps" @externAndNativeArgs -o "$src/42a-tests.exe" -
```

其中 `$cache` 为仓库 `src-tauri/target/debug`，`@externAndNativeArgs` 包含匹配指纹的依赖、缓存中的原生库和 Windows 导入库路径，以及从 `build/tauri-5d83c0f2ac4ddc76/output` 取得的 `cargo:rustc-link-arg`；`OUT_DIR` 指向该构建输出，`CARGO_MANIFEST_DIR` 指向各自提取的源码。首次编译因漏提取图标、投影规则 JSON 以及未传 Cargo 作者和描述变量退出 1。补齐后，连接器先报 `LNK1181: windows.0.52.0.lib`，补导入库搜索路径后报 `LNK1120`（108 个未解析符号）。补用同一缓存中 Tauri 构建脚本给出的 MSVC 链接参数后，两个版本均退出 0，各一条既有 `AlertRule` 未使用警告。此为定向 Rust 测试构建，对应的完整 Cargo 验收未运行。

两个版本都从各自的隔离目录运行以下命令，`$exe` 为该目录的 `42a-tests.exe`。实测 SQLite 版本为 3.45.0。

```powershell
$schemaTests = @(
  'database::schema::tests::migration_v14_creates_plan_and_policy_tables'
  'database::schema::tests::migration_v17_freezes_legacy_mcp_wildcards'
  'database::schema::tests::migration_v17_wildcard_without_servers_fails_closed'
  'database::schema::tests::migration_v19_preserves_tasks_and_accepts_plan_drafts'
)
& $exe @schemaTests --exact --test-threads=1
& $exe 'services::sensitive::tests::legacy_sources_only_expose_fixed_labels_and_standalone_placeholders' --exact --test-threads=1
```

两版第一条均退出 **101**（0 通过、4 失败），第二条均退出 **101**（0 通过、1 失败）。实际错误、失败位置和对应断言见下表。

**批次二，用历史 DDL 重建合成夹具。** 从 `6d24dea` 和 `e1b32ec` 的 `schema.rs` 运行各自的完整迁移，分别生成 v11、v17；v19 在该 v17 库上运行 `7c42494` 的 v17 → v18 和 v18 → v19；v23 用 `7c42494` 的完整迁移生成。v11、v17、v19 用内存 SQLite，v23 用隔离临时 SQLite 文件，并走真实 `Database::init` 和 `SensitiveService` 路径。对照启动前校验版本和旧表字段，并植入合成 DML。两个目标版本均使用各自原版迁移函数。

```powershell
$historical = @(
  'step42a_historical::v11_rules_and_plan_schema'
  'step42a_historical::v17_wildcard_and_explicit_scopes'
  'step42a_historical::v17_wildcard_without_servers'
  'step42a_historical::v19_tasks_steps_and_drafts'
  'step42a_historical::v23_legacy_source_projection'
)
& $exe @historical --exact --test-threads=1 --nocapture
```

`6b3f72f` 退出 **0**，5 通过、0 失败、200 过滤，0.67 秒。`3d45c81` 退出 **0**，5 通过、0 失败、322 过滤，0.64 秒。前四例均到达 v25，合成连接行的 ID、连接名、主机、端口、用户名、数据库名保留，衍生引用为 `database-42`，资源字段为 `sql / remote-cli / psql / legacy-db`，`integrity_check=ok`、外键违规 0，重复调用迁移后该行仍恰有一条。连接读取仅用于核对 SQLite 中的元数据和引用字符串。

## 五项失败与对照

| 原用例及失败点 | 原夹具与实际错误 | 历史夹具读数 |
| --- | --- | --- |
| `migration_v14_creates_plan_and_policy_tables`，`schema.rs:869` | 用例名含 v14，实际从 v11 开始。仅建敏感条目、缩减的 servers 和 MCP 表。迁移在 v24 → v25 报 `no such table: database_connections`，未到策略与计划断言。 | 完整 v11 → v25。7 个目标表、5 个计划字段均存在，内置阻断规则 4 条。 |
| `migration_v17_freezes_legacy_mcp_wildcards`，`schema.rs:944` | 手工 v17 无连接表，迁移报同一缺表错误，未到 scope 断言。 | 两个旧通配范围均固化为两个合成 SSH 别名及 6 个只读工具。RDP 排除，显式范围保留。 |
| `migration_v17_wildcard_without_servers_fails_closed`，`schema.rs:977` | 手工无服务器 v17 同样无连接表，未到拒绝式默认断言。 | 完整 v17 空服务器表升级后，范围为 `__no_servers_at_migration__`。 |
| `migration_v19_preserves_tasks_and_accepts_plan_drafts`，`schema.rs:1018` | 手工 v19 含任务表与一组任务/步骤，无连接表。虽然 `expect` 提示写「upgrade to v20」，它调用的是继续到 v25 的 `migrate`。实际仍是同一缺表错误。 | 完整 v19 升级后原任务仍为 `queued`，技能快照为 `[]`，关联步骤 1 条，可新增 `draft`。 |
| `legacy_sources_only_expose_fixed_labels_and_standalone_placeholders`，`sensitive.rs:598` | 从当前 v25 建库，只删 `source_projected` 并降 `user_version` 到 23，保留 `category` 等 v25 列。重开在 v24 → v25 报 `duplicate column name: category`，未到列表、搜索与 CSV 断言。 | 历史 v23 两列均不存在。迁移后 8 条记录的列表和 CSV 投影逐项符合预期，两种合成标记搜索均无结果，8 条旧行的投影标志均为 0，合成旧来源原值仍在库内，关闭重开后列表相同。 |

**归因。** v7 → v8 已创建连接表及索引（`schema.rs:492`），其后四个历史夹具都有该表。v24 → v25 的第一条 DDL 是为该表添加 `category`（`schema.rs:258`）。旧 v23 只在 v23 → v24 增加 `source_projected`，产生 v25 连接字段要再经过一次迁移。原用例错误均发生在迁移调用的 `expect`。完整历史夹具到达了各自的业务断言。读数支持「测试夹具与声明版本不一致」，结论限定在实测路径，不覆盖损坏、手工降版或部分恢复的数据库。

## 最小后续批次

1. **四个迁移用例夹具。** 范围限 `src-tauri/src/database/schema.rs` 的测试代码。用历史迁移构造真实 v11、v17、v19 结构，或复用历史建表步骤补齐缺失前置表。保留原业务断言和当前版本断言，可在首例明确命名其 v11 起点。验收逐一运行四个用例，兼查合成连接记录和 v17 空范围。
2. **旧来源用例夹具。** 范围限 `src-tauri/src/services/sensitive.rs` 的该测试及所需的测试专用建库帮助。直接生成真实 v23，避免从最新版倒改版本号。保留八组投影、搜索、CSV 及库内旧记录断言，并在迁移前确认 `source_projected` 与 v25 连接字段均不存在。无需修改生产迁移 SQL、清理已有旧值或调用凭据服务。

## 边界与待验证

- 兼容性证据覆盖 Windows 上构造的 v11、v17、v19、v23 路径和上述具体断言。第 07 项已有的独立 v24 → v25 定向验收未重做。完整数据库查询历史、全部 AI 配置与各版本/安装形态的升级矩阵仍需第 42 项后续验收。
- 实测的安全行为包括旧 MCP 授权范围固化、空范围拒绝及旧来源显示、搜索、CSV 脱敏。合成 `credentials_ref` 仅验证构造和保留，真实凭据解引用、实际系统凭据库、应用数据、远端连接、桌面入口及 Linux/macOS 均未用作样本或实测。未启动应用或项目服务。
- 源码、验证二进制和夹具均在隔离临时目录。仓库仅新增本回执。第 08 项三个候选文件以 SHA-256 核对，未纳入编译。未暂存、提交或推送。

参考技能为 `bug-detective`、`test-development`、`database-ops`。
