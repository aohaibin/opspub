# DM Legacy CLI Separation 结果

## 结论

- 新建 DM 记录使用 `agent` 连接模式和 `dm-agent-unavailable` 驱动标记，能力全部关闭。当前仅可保存、查看和编辑连接记录。
- DM 测试、查询和对象操作在后端 fail-closed。没有 SSH、普通进程或 disql 回退路径。
- 旧 `disql`/`remote-cli` 记录保留原记录、驱动、连接模式与凭据引用。记录仍可见和编辑，数据库操作返回明确的禁用状态。
- 未知 DM 驱动或连接模式返回明确错误。
- 未执行数据库迁移。本批没有声称 DM Agent 已接入或真实 DM 已连接。

## 改动范围

- Rust 连接模式与适配器登记将新 DM 设为 Agent 模式和零能力状态，并识别旧 disql 与未知驱动。
- Rust 保存、编辑、测试和查询路径保留 CRUD 兼容并关闭 DM CLI 操作。
- DM 表单禁用连接测试并显示当前 Agent/helper 不可用状态。旧 disql 记录显示独立提示。
- 新 DM 表单关闭 SSH 隧道配置，避免未接入的连接被误认为可经 SSH 执行。
- 数据库工作区对 DM 关闭 SQL 工作区入口，并显示旧 CLI 或 Agent 未接入的状态。
- 测试覆盖新建、旧记录编辑、凭据引用保留、连接测试和查询拒绝，以及命令构造拒绝。

## 定向检查

| 命令 | 结果 |
|---|---|
| `cargo test services::database_connection::tests::dm_new_and_legacy_rows_remain_crud_compatible_without_cli_operations --lib` | 通过，1 项 |
| `cargo test services::database_connection::tests::legacy_dameng_disql_record_is_explicitly_disabled --lib` | 通过，1 项 |
| `cargo test services::database_connection::tests::dameng_connections_are_inventory_only_and_never_build_disql_commands --lib` | 通过，1 项 |
| `cargo test services::database_connection::tests::capabilities_reflect_registered_operations_and_aliases --lib` | 通过，1 项 |
| `pnpm exec tsc --noEmit` | 通过 |
| 对本批修改文件执行 `git diff --check` | 通过 |

Rust 测试构建输出包含既有的 `SftpRequest`、`AlertRule` 和 `connect_terminal` dead-code 警告。本次没有运行完整 Rust 测试套件或真实 DM 连接测试。

## 第 1 轮返工（2026-12-20）

原测试只覆盖了引擎名为 `dm` 的旧记录，漏掉了别名在编辑时被归一化并写回的问题。现在 Rust 更新连接时，若已存引擎和提交引擎归一化后均为 `dm`，写入 SQLite 时沿用已存的原始 `engine` 字符串。驱动、连接模式和凭据引用的处理逻辑保持不变。

新增测试 `dm_update_preserves_legacy_engine_aliases_and_credential_refs`，依次用 `dameng`、`dm8`、`达梦` 建立旧记录，模拟表单以 `dm` 提交改名。更新返回值和内存 SQLite 回读结果均确认名称已更新，原始引擎名、凭据引用、`disql` 驱动和 `remote-cli` 模式均未改变。新建测试确认引擎为 `dm`，驱动为 `dm-agent-unavailable`，模式为 `agent`，操作能力全部关闭。

| 本轮检查 | 结果 |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml --locked --lib -- services::database_connection::tests::dm_ services::database_connection::tests::dameng_ services::database_connection::tests::legacy_dameng_ services::database_connection::tests::capabilities_reflect_registered_operations_and_aliases` | 5 项通过，0 项失败，509 项被过滤，3 条既有警告 |
| `pnpm exec tsc --noEmit` | 退出码 0 |
| `git diff --check -- src-tauri/src/services/database_connection.rs` | 退出码 0，仅有换行符提示 |

本轮只修改 `src-tauri/src/services/database_connection.rs` 和本报告，未提交，未连接真实 DM。

## 第 2 轮返工（2026-12-20）

前端引擎别名表增加中文别名 `达梦`。连接中心 Node 测试覆盖该旧记录打开编辑表单、生成 `dm` 提交值并调用更新 API，默认引擎端口检查也覆盖该别名。

草稿测试路径现在先查找 `connectionId` 对应记录，并核对保存引擎与提交引擎的归一化值。发现不匹配时直接拒绝。保存引擎为 DM 时，无论请求引擎是 DM、MySQL 或 PostgreSQL，都会在读取草稿凭据、保存凭据或执行探测前拒绝。通过注入计数型凭据与探测回调的 Rust 测试覆盖新 DM、旧 DM 名称及密码输入场景，断言凭据读取和探测调用数均为零。

| 本轮检查 | 结果 |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml --locked --lib services::database_connection::tests::dm_` | 3 项通过，0 项失败，512 项被过滤，3 条既有警告 |
| `node scripts/test-database-connection-center.mjs` | 17 项通过，0 项失败 |
| `pnpm exec tsc --noEmit` | 退出码 0 |
| `git diff --check -- src-tauri/src/services/database_connection.rs src/pages/database/connection-model.ts scripts/test-database-connection-center.mjs` | 退出码 0，仅有换行符提示 |

本轮只修改 `src-tauri/src/services/database_connection.rs`、`src/pages/database/connection-model.ts`、`scripts/test-database-connection-center.mjs` 和本报告。未提交，未连接真实 DM。

## 工作区说明

工作区开始时已有大量未提交变更。本批未提交或清理工作区，未修改 DB2/Kingbase，也未创建提交。
