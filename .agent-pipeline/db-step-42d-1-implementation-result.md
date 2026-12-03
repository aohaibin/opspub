# 42D-1 实施回执

2026-12-03。分支 `opspub`，基线 `961a9b9`。**建议通过 42D-1 的存储与迁移定向复核，继续阻断单批发布。** 42D-1、42D-2、42D-3 作为一个发布单元。第 08 项继续挂起。

## 第一批 · 存储与历史迁移

- 按 UTF-8 读取本批任务书、数据库验收段、42D 实施与复核、第 42 项台账。启动时用 `git status -s`、`git branch --show-current` 和 `git rev-parse --short HEAD` 核对工作区与基线。修改前查询 `git log -1 --format='%ar|%s' -- src-tauri/src/database/schema.rs`，该文件初始无未提交改动。
- `src-tauri/src/database/schema.rs` 将当前版本推进至 v26。v17→v18 取得 `BEGIN IMMEDIATE` 写锁后重读版本，仅从仍有精确旧通配标记的行捕获当时协议为 SSH 的数字 ID 和初始代次 1。先写独立来源，即使无 SSH 资产也保留明确的已证空快照。来源、成员、历史文本和工具冻结、版本号一并提交。
- v25→v26 在写事务内识别三张授权表。完整的中间版本快照原样保留，旧版未建表时创建空表，部分表存在时报错。没有来源行代表未证、待重签，成员为空。v18–v25 的文本及更旧的显式范围不参与回填。原令牌元数据、任务和审批外键保持原位，v17 旧工具冻结规则照常执行。
- `mcp_asset_identities` 保存当前资产代次。`mcp_token_asset_scopes` 保存 `legacy_v17_snapshot` 或 `confirmed` 来源及 `restore_disabled`。`mcp_token_asset_grants` 以令牌和服务器 ID 做复合主键，保存授予时的代次。通过外键关联原元数据和身份。后续在签发事务内保存已确认来源及成员，在身份更改事务中更新当前代次，并在 SQLite 恢复事务中设置禁用位。三者的运行时接线待后续批次。
- `src-tauri/src/database/schema/mcp_asset_scope_tests.rs` 新增合成库断言。v23 历史建库辅助继续重放原版文本迁移，保留 42C 历史夹具的表结构。直接运行 v24→v25 的旧用例期望明确为 25；其资源兼容断言保留。未重新开展 42A–C 的验收。

## 第二批 · 隔离编译与实测

用 `git archive --format=tar -o $archive 961a9b9` 和 `tar.exe -xf $archive -C $source` 构建隔离树。只用 `Copy-Item` 覆盖上述两处 Rust 源码，以 `Get-FileHash` 校验归档副本与工作区相同。第 08 项的三个候选文件未带入隔离树；编译时使用三文件在 `961a9b9` 的版本。临时根目录为 `%TEMP%\opspub-42d1-ebdfb8f3`，编译与测试进程的 APPDATA、LOCALAPPDATA、USERPROFILE、TEMP、TMP 指向该目录内的隔离配置。

Windows MSVC Rust 1.96.0 通过 `rustup which rustc` 定位编译器。沿用 42B 缓存 `%TEMP%\opspub-42b-d13b6661\rustc-args.json` 中的依赖与链接参数，用 `rustc --edition=2021 --crate-name tauri_lib --test --cfg desktop --cfg dev` 重编隔离树 `src/lib.rs`。设置隔离树的 `CARGO_MANIFEST_DIR` 和 Cargo 包元数据，`OUT_DIR` 使用缓存 `src-tauri/target/debug/build/tauri-09d70a91991a200e/out`。首轮 Rustup 启动器在隔离配置中找不到默认工具链，直接调用编译器后发现缺失 Cargo 包环境变量，补齐后退出 0，仅报既有的 `AlertRule` 死代码警告。三轮日志为 `build.log`、`build-direct.log`、`build-with-cargo-env.log`。

```powershell
& $exe 'database::schema::mcp_asset_scope_tests::' --test-threads=1 --nocapture
& $exe 'database::schema::tests::migration_v24_preserves_existing_database_connections_and_adds_resource_metadata' --exact
```

| 证据 | 实测读数 |
| --- | --- |
| `01-42d1.log` | 6 通过，0 失败，316 过滤，3.53 秒，退出 0。 |
| v17 原身份与工具 | 4 个 SSH ID/代次对 `[(1,1),(2,1),(3,1),(4,1)]`，普通、逗号、星号、空标记同名资产均按原 ID 保留；1 个 RDP 排除，2 条旧显式范围未证，原工具冻结断言通过。 |
| 空范围 | 已证空快照与未证记录的历史展示文本相同，来源可区分。新增同名 SSH 资产并重跑后两条仍各 0 成员。 |
| 历史断点 | v18–v25 共 16 份 WAL 临时库。每个版本分别重开有快照和仅有文本的库，加入新资产后升至 v26，再关闭重开并重跑。有快照均保留 1 条原成员，只有文本均为 0。审计日志和 v22 及之后样本的审批、排队任务关联保留，`integrity_check=ok`，外键违规数为 0。 |
| 注入失败 | v17 工具更新中止后仍在 v17，原文本不变，3 张新表均不存在。重试后 v26 有 1 条成员，新增资产后重跑仍为 1。v25 建索引冲突后仍在 v25，3 张新表均不存在，重试后 v26 旧文本仍为 0 条成员。 |
| 已确认存储 | 合成写入 1 条成员，拒绝重复和缺失来源的成员；旧代次 1 与当前代次 2 分开，恢复禁用位可独立置位；删除原资产并用相同别名重建后成员数为 0。 |
| `02-v24.log` | 旧连接元数据兼容用例 1 通过，0 失败，321 过滤，退出 0。 |

## 边界与裁决建议

- 验证使用隔离的合成 SQLite 和防御断言。未接触实际应用库、真实令牌、凭据或服务器，未调用 MCP 端点或启动应用。
- 未验证完整 Cargo 回归、打包、跨平台、多进程同时启动、进程被强制终止时的恢复、真实备份还原与外部凭据关联。WAL 测试覆盖文件关闭重开及续迁。故障测试覆盖事务内部语句失败，未单独注入版本写入或提交失败。
- 认证、签发、旧运行时匹配、代次实质变更、恢复后的外部身份失效、桌面展示均待后续批次。建议否决把现存别名回填成历史权限，保留旧记录及审计关系并要求重新确认签发。上线裁决应以三批合并后的统一拒绝默认、资产身份校验和恢复禁用验证为准。
- 第 08 项候选差异的 Git 对象摘要核对为 `460eecb876efb2de5711892e1ccf60faf40ee72e`，与实施前一致。当前候选含两份 Rust 源码与本回执。未暂存、提交或推送。

已参考 `database-ops`、`test-development`。
