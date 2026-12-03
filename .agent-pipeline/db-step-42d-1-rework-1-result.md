# 42D-1 第 1 轮返工回执

2026-12-03。分支 `opspub`，基线 `961a9b9`。**建议复核通过本轮阻断项。** 42D-1、42D-2、42D-3 仍按同一发布单元验收。第 08 项继续挂起。

## 第一批 · 迁移校验

- 已读取 `db-step-42d-1-review-result.md`，并核对原候选、分支与基线。变更限 `src-tauri/src/database/schema.rs`、`src-tauri/src/database/schema/mcp_asset_scope_tests.rs` 和本回执。
- v25→v26 在 `BEGIN IMMEDIATE` 取得写锁并重读版本后，读取三张授权表及所属对象的 `main.sqlite_schema` 条目。旧库缺少全部授权对象时沿用原建表路径。有授权对象时，以同一份 `MCP_ASSET_SCOPE_SCHEMA` 在独立内存库生成基准，比较 SQLite 持久化的定义。列、主键、CHECK、引用定义及索引采用建表声明这一份来源。部分缺失、改写定义或额外所属对象均会拒绝承接。校验要求应用生成的规范定义，人工重建的等价 DDL 也可能被拒绝。
- 结构通过后，在同一源库写事务内逐表执行 `pragma_foreign_key_check`，覆盖身份到服务器、来源到令牌，以及成员到身份和来源。仅在全部检查通过后写 `user_version=26` 并提交。校验失败返回错误并回滚，保留原定义和数据。

## 第二批 · 隔离实测

以 `git archive --format=tar -o $archive 961a9b9` 和 `tar.exe -xf $archive -C $source` 建隔离树，只用 `Copy-Item` 覆盖两份候选 Rust 文件。两份文件的 `Get-FileHash` 与工作区一致。隔离树内第 08 项三文件的 `git hash-object --path=<仓库相对路径>` 与基线 Git 对象相符。运行时配置和临时目录隔离到 `%TEMP%\opspub-42d1-r1-c25dc04a\profile`。

用 `rustup which rustc` 定位 Windows MSVC Rust 1.96.0，复用 42B 缓存的 `rustc-args.json` 依赖和链接参数，以 `rustc --edition=2021 --crate-name tauri_lib --test --cfg desktop --cfg dev` 编译隔离树 `src/lib.rs`。编译退出 0，仅有既有 `AlertRule` 死代码警告，记录在隔离根目录 `build.log`。运行 `& $exe 'database::schema::' --test-threads=1 --nocapture`，`01-schema.log` 记录 **15 通过、0 失败、310 过滤，4.19 秒，退出 0**。

| 检查 | 实测 |
| --- | --- |
| 正常承接与旧库分支 | 16 份 v18–v25 合成 WAL 库关闭重开后升级并重跑。有快照的 8 份各保留 1 条原成员，仅有旧文本的 8 份各保留 0 条。审计与样本审批关联保留，完整性检查通过。 |
| 部分缺失 | 少 1 张成员表的样本返回结构错误，保留 v25、已有来源、原资产 ID 与代次和旧文本。 |
| 三表同名定义不同 | 5 份样本分别改列类型、CHECK、主键、外键级联或索引列。全部返回结构错误，保留 v25、原表定义和旧文本，成员各为 0。 |
| 存量外键异常 | 4 份三表结构合规的夹具各有 1 条孤儿引用。全部返回对应子表的外键错误，保留 v25、原成员、该引用和旁路合成元数据。 |
| 既有边界回归 | v17 特殊别名、空快照、工具范围、语句失败回滚及重试均通过。v25 无授权表路径的建索引故障仍回滚。6 项既有 schema 回归全部通过。 |

## 边界与裁决

- 检查把基准限定为应用生成的持久化定义。建议保留该严格比较，并在复核时将非规范人工建表判为需保留旧库并单独检查的情况。已有 v26 库的修复、整库取证和其他表的外键不在本轮。
- 未验证完整 Cargo 回归、跨平台、打包、多进程并发启动、强制终止、单独版本写入或提交故障、运行时授权、备份还原及外部凭据处理。仅使用合成 SQLite，未访问真实应用库、令牌、凭据、服务器或 MCP 端点，未启动应用。
- `rustfmt --edition 2021 --check src-tauri/src/database/schema/mcp_asset_scope_tests.rs` 和 `git diff --check -- src-tauri/src/database/schema.rs` 通过。第 08 项三个候选文件的工作区差异摘要仍为 `460eecb876efb2de5711892e1ccf60faf40ee72e`。未暂存、提交或推送。

已参考 `database-ops`、`test-development`。
