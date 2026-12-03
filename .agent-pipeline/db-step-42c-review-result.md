# 42C 独立验收

**建议通过 42C，无阻断项。** Windows 隔离环境中，v23 旧来源投影用例通过，同模块其余 7 个用例通过。验收基线为 `opspub` 的 `2a8c320`，裁决范围为 42C 的测试夹具与断言。 [数据库验收清单](review-checklist.md#数据库与中间件扩展通用验收) · [42C 派单](db-step-42c-implementation.json) · [实施回执](db-step-42c-implementation-result.md) · [42A 复核](db-step-42a-review-result.md#批次二--五项定向复验与断言覆盖)

## 批次一 · 夹具与改动边界

- `build_v23_fixture` 从空 SQLite 文件按生产迁移分派的顺序调用 v0 → v1 至 v22 → v23 的 23 个既有迁移。插入合成行前，测试确认 `PRAGMA user_version=23`、v24 的 `source_projected` 不存在、v25 的 `category`、`connection_mode`、`capabilities_json`、`driver`、`namespace`、`credentials_ref`、`tls_config` 均不存在。之后走 `Database::init`，由它执行真实的 v23 → v24 → v25 路径。 [夹具辅助](../src-tauri/src/database/schema.rs#L762) · [升级前断言](../src-tauri/src/services/sensitive.rs#L564) · [迁移入口](../src-tauri/src/database/mod.rs#L206)
- 对照 `2a8c320`，原八组输入与期望值和 `assert_hidden_from_search` 逐行一致。列表和全量 CSV 仍逐项比对八条来源投影。差异限于 `sensitive.rs` 的 `#[cfg(test)] mod tests` 和 `schema.rs` 的 `#[cfg(test)]` 建库辅助。移除该辅助后，`schema.rs` 与基线逐行一致。两文件的 `git diff --check` 退出 0。 [原搜索辅助](../src-tauri/src/services/sensitive.rs#L477) · [八组用例](../src-tauri/src/services/sensitive.rs#L595)
- 用 `git hash-object --path` 核对实施方隔离副本。两个 42C 候选文件分别以 `e6ae6e524af`、`01a99f5eab` 开头，与工作树一致。隔离副本中的 `database/mod.rs`、`services/database_connection.rs`、`services/resource_connection.rs` 与基线一致，第 08 项的三个工作树候选未纳入。 [隔离构建记录](db-step-42c-implementation-result.md#批次二--隔离编译与定向实测)

## 批次二 · 隔离复跑

复用实施方在隔离副本编译的 Rust 测试二进制，SHA-256 为 `875333A8453BA5CD055CD42CE3BACB5A3EDA495E2435FCC7493E5B02AAC402E8`。复跑时用新建的临时空目录作为工作目录，并将 `TEMP`、`TMP`、`APPDATA`、`LOCALAPPDATA` 和 `USERPROFILE` 指向该目录。用例只打开临时文件或内存中的合成 SQLite，测试退出后临时工作目录中有 0 个条目。 [实施方二进制](<C:/Users/ao/AppData/Local/Temp/opspub-42c-9af77ab5/42c-tests.exe>) · [构建日志](<C:/Users/ao/AppData/Local/Temp/opspub-42c-9af77ab5/build.log>)

```powershell
& $exe42 $name42 --exact --test-threads=1
& $exe42 'services::sensitive::tests::' --skip $name42 --test-threads=1
```

| 复跑目标 | 实测 |
| --- | --- |
| `$name42` 为 `services::sensitive::tests::legacy_sources_only_expose_fixed_labels_and_standalone_placeholders` | 1 通过，0 失败，315 过滤，0.58 秒，退出 0 |
| `services::sensitive::tests::` 排除上述用例 | 7 通过，0 失败，309 过滤，0.12 秒，退出 0 |

v23 用例释放建库连接后首次打开文件，结束该轮时释放 `Database`，再通过同一入口重开。两轮均通过列表和全量 CSV 的八条来源投影比对。对 `legacy-marker-synthetic` 和 `note_foo`，原辅助函数在每轮均断言搜索零命中、过滤 CSV 只有表头（输出恰为一行）、全量 CSV 不含该标记。两轮均验证八条库内来源原值与播种值逐条一致、八个投影标志均为 0，并保留裸标记原值断言。两轮结束后第三次直接打开文件，持久化版本等于 `SCHEMA_VERSION`（25）。 [CSV 断言](../src-tauri/src/services/sensitive.rs#L477) · [关闭、重开及持久化断言](../src-tauri/src/services/sensitive.rs#L620)

## 阻断项

无。

## 非阻断项

- 原过滤 CSV 断言校验输出行数，表头字段名与顺序未单独做精确比对。当前导出函数先写固定表头，每个结果再追加一行，满足本项保留原断言的要求。 [CSV 导出](../src-tauri/src/services/sensitive.rs#L208)

## 未验证与决策

本轮复用已有编译产物，源码与产物的编译对应关系依据实施记录，独立重编未验证。真实历史库、桌面启动、完整 Cargo 回归与跨平台升级未验证。仓库写入限本验收回执。

建议实现方按本裁决提交 42C 的测试改动。第 42 项整体发布验收仍待单独裁决。 [第 42 项台账](../docs/tasks/active/task-20261201-database-middleware-expansion.md#阶段-6统一回归和发布)

已参考 `check`、`database-ops`、`test-development` 技能。
