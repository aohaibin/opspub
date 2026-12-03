# 第 42C 项实施回执

2026-12-03，分支 `opspub`，已提交基线 `2a8c320`。范围为 v23 旧来源投影测试和必要的建库辅助。依据为 [42C 派单](db-step-42c-implementation.json)、[数据库通用验收](review-checklist.md#数据库与中间件扩展通用验收)和 [42A 复核](db-step-42a-review-result.md#批次二--五项定向复验与断言覆盖)。

**建议通过 42C 定向验收。** 本批实测无阻断项。第 42 项整体发布验收继续待办，42A 记录的旧 MCP 授权范围问题维持原裁决，第 08 项候选继续挂起。

## 批次一 · 正向构造历史夹具

- [建库辅助](../src-tauri/src/database/schema.rs#L762) 仅在 `#[cfg(test)]` 下编译。从空库顺序调用 v0 → v1 至 v22 → v23 的 23 个既有迁移。测试在写入合成旧行前断言 `user_version=23`、`source_projected` 不存在、v25 新增的 7 个连接元数据列均不存在。
- [旧来源用例](../src-tauri/src/services/sensitive.rs#L564) 将原八组合成行写入独立临时 SQLite 文件，释放建库连接后通过 `Database::init` 升级。释放升级连接后通过同一入口重开，最后用独立文件连接确认持久化版本等于 `SCHEMA_VERSION`（当前为 25）。
- 保留原八组列表和 CSV 来源投影断言、原搜索辅助函数、原裸标记与零投影标志断言。两次打开都逐条核对 8 个旧来源字段仍与写入值一致，8 个投影标志均为 0。

## 批次二 · 隔离编译与定向实测

用 `git archive` 和 `tar.exe` 将 `2a8c320` 的 Rust 源码、清单、锁文件、Tauri 配置与编译期资源提取到 `%TEMP%\opspub-42c-9af77ab5\source`。用 `git diff --binary` 生成仅含 `schema.rs` 和 `sensitive.rs` 的 `42c.patch`，在隔离副本执行 `git apply --check` 和 `git apply`，并以 `git hash-object --path` 核对两份补丁后源码与工作区一致。未使用第 08 项候选源码。

Windows MSVC Rust 1.96.0 使用 `rustc --edition=2021 --crate-name tauri_lib --test --cfg desktop --cfg dev` 重编隔离副本的 `src/lib.rs`。依赖和链接参数来自 42B 的 `%TEMP%\opspub-42b-d13b6661\rustc-args.json`，复用仓库已有的依赖缓存和 Tauri 构建脚本输出。归档初次漏含 `docs/icons/app-icon`，补提取同一提交的目录后重编退出 0，仅有既有的 `AlertRule` 未使用警告。编译及测试进程的 `APPDATA`、`LOCALAPPDATA`、`USERPROFILE`、`HOME`、`TEMP`、`TMP` 均指向本批隔离目录中的 `profile`。

```powershell
$name = 'services::sensitive::tests::legacy_sources_only_expose_fixed_labels_and_standalone_placeholders'
& $exe $name --exact --test-threads=1
& $exe 'services::sensitive::tests::' --skip $name --test-threads=1
```

| 验证 | 实测结果 | 日志位于 `%TEMP%\opspub-42c-9af77ab5` |
| --- | --- | --- |
| 从隔离副本重编 Rust 测试二进制 | 退出 0 | `build.log` |
| v23 旧来源投影用例 | 1 通过，0 失败，315 过滤，1.03 秒，退出 0 | `01-v23.log` |
| 敏感服务同一测试模块其余用例 | 7 通过，0 失败，309 过滤，0.33 秒，退出 0 | `02-sensitive.log` |

v23 用例通过意味着以下断言在首次升级打开和完全关闭后重开时各执行一次。列表和全量 CSV 的 8 条来源投影逐项符合原预期。搜索 `legacy-marker-synthetic` 和 `note_foo` 均为 0 命中。原辅助函数对两个标记分别验证过滤 CSV 恰为 1 行（表头）、全量 CSV 无该标记，因此 42A 的两条 CSV 证据缺口均已覆盖。库内 8 条来源原值和零投影标志均保留。

## 边界与未验证

- 应用启动未验证。当前未发现验收清单指定的项目任务系统工具，未启动桌面程序。没有接触真实应用数据、凭据或远程服务。
- 完整 Cargo 回归、打包启动、跨平台及真实历史文件升级未验证。既有验收批次未重跑。定向编译复用既有 Cargo 依赖缓存。
- `schema.rs` 的既有 v24 → v25 测试有一处 rustfmt 差异。工作区改动限两处测试代码与本回执。未暂存、提交或推送。

已参考技能 `test-development`、`database-ops`。
