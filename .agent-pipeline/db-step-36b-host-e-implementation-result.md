# 36B-Host-E 实现结果

首次独立验收发现，共享页缓存中的第二个入口可以误把仍在执行的请求标为中断。返工 1 已修复该问题。三组定向测试共 8 项通过，库编译和本批格式检查通过，候选待独立复验。[首次独立验收报告](db-step-36b-host-e-review-result.md#阻断项)

## 返工 1

- `HostAudit` 接收文件路径或通过独立的内存入口打开。SQLite DAO 自行创建连接，并显式指定 `SQLITE_OPEN_PRIVATE_CACHE`。文件路径转换为绝对路径，避免 SQLite 将其当作可以覆盖缓存标志的 URI。由 DAO 创建的新连接使用自动提交，文件库仍以排他锁约束所有者。[入口](../src-tauri/src/services/database_agent/host_audit.rs) · [SQLite DAO](../src-tauri/src/services/database_agent/host_audit/sqlite.rs)
- 回归测试在独立子进程中启用 SQLite 的默认共享缓存，分别确认临时库使用 DELETE 和 WAL。请求 A 的 attempt 已提交且回调在途时，同一文件的第二个入口打开返回 `Unavailable`，无法恢复或接单。请求 B 的回调为零且无结果交付。A 返回原结果并写入 `success` 和实际耗时。首个所有者退出后，重开同一库仍可读到原终态。[回归测试](../src-tauri/src/services/database_agent/host_audit/tests.rs)
- 复验范围为 Windows 上 SQLite 进程内竞争。跨平台文件锁和生产组合接线仍待验证。

## 修改文件

- [host_audit.rs](../src-tauri/src/services/database_agent/host_audit.rs) 实现 attempt、执行闸门、终态写入、补写、中断恢复和清理确认。
- [sqlite.rs](../src-tauri/src/services/database_agent/host_audit/sqlite.rs) 实现隔离 SQLite DAO，按请求 ID 唯一约束记录，并使用条件更新保留首个终态。
- [tests.rs](../src-tauri/src/services/database_agent/host_audit/tests.rs) 使用内存 SQLite、临时文件 SQLite、故障触发器和合成执行回调。
- [database_agent.rs](../src-tauri/src/services/database_agent.rs) 声明内部模块。

## 实现与决策

- 审计沿用 B 的 `RequestId` 和会话代次，复用 `ResourceCategory` 与 `ReadOperation`。本批采用宿主管理的数字主体 ID 和连接 ID。会话绑定前的拒绝允许省略尚未取得的字段。普通终态保留单调时钟计算的毫秒耗时，起点为审计首写前。重开时，无法确定耗时的中断记录保留空值。
- 显式隔离的 SQLite 适配器只接受上述标识、枚举和状态字段，SQLite 错误统一映射为固定类别。执行侧先把失败归入固定类别。原始驱动错误、引用、游标、凭据、DSN、SQL 和结果行均在审计参数之外。现有 `AuditService` 的生产脱敏入口及保留策略仍待接入评审。
- attempt 提交后调用执行回调，终态提交后才返回执行结果。首写失败关闭入口且回调次数为零。终写失败关闭入口并丢弃结果。已占用的请求 ID 拒绝再次执行。重复终态保留原结果、耗时和清理状态。
- 同进程显式恢复优先补写已知终态。临时文件库重开时，将无终态的 attempt 写为 `interrupted`，清理置为 `pending`。恢复只处理审计字段，清理确认可按原 ID 重试且只更新清理状态。清理是否完成由调用方提供确认。
- 隔离入口采用单所有者串行调用，文件库连接使用私有缓存和 SQLite 排他锁。两次写入都在 SQLite 自动提交模式下执行。生产并发方案由组合批次评审。

## 实际验证

命令均在仓库根执行。Cargo 复用已有的隔离编译缓存，运行前设置 `$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'opspub-db36b-host-b-review-target'`。返工 1 顺序执行恢复、执行和白名单投影三组测试。

| 命令 | 结果 | 退出码 |
| --- | --- | ---: |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_audit::tests::execution_ -- --test-threads=1` | 4 通过，覆盖首写成功与失败、拒绝、重复请求和重复终态 | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_audit::tests::recovery_ -- --test-threads=1` | 3 通过，覆盖默认共享缓存下 DELETE 和 WAL 的在途互斥、终写失败、恢复仍故障、补写、重开文件库、中断、清理写失败及重试 | 0 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_audit::tests::projection_ -- --test-threads=1` | 1 通过。逐列核对九个白名单字段，合成敏感标记在审计原始行、返回的错误和 SQLite 文件字节中均未出现 | 0 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 通过 | 0 |
| `rustfmt --check --edition 2021 src-tauri/src/services/database_agent/host_audit.rs` | 通过，递归检查新增子模块 | 0 |
| `rustfmt --check --edition 2021 --config skip_children=true src-tauri/src/services/database_agent.rs` | 通过 | 0 |
| `git diff --check -- src-tauri/src/services/database_agent.rs` | 通过，Git 提示以后可能进行换行转换 | 0 |
| `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 第 08 项三文件的原始字节散列与独立验收基线一致，依次为 `353324afa0b81aca87b2d6b605155d2749641fd5`、`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`、`038c6c434b22ac4c6ea3a44587571fb4158b78f7` | 0 |

非阻断项为既有 `AlertRule`、`is_restart_nginx` 的 `dead_code` 警告。交付点为独立复验前的工作区候选，暂存区为空。

## 未验证与接入条件

- 重启由关闭连接再打开同一临时文件模拟。进程强杀、掉电、磁盘故障和跨平台 SQLite 持久性待验证。测试范围为定向 Rust 用例，应用启动、全量测试、前端构建和打包留待相应批次。
- A/B 与 E 的实际请求链、C/D 的取消与隔离、真实清理确认、生产入口、WebView、真实凭据库、数据库、驱动和网络均待相应批次验收。第 08 项继续挂起。
- 组合批次应把 attempt 放在引用签发和任何敏感调用前，把终态提交设为结果交付条件，并将审计故障联动到相关会话的隔离和回收。清理确认前的会话复用限制由宿主监督器执行。建议否决恢复过程中重新发起原操作或重新交付已丢弃结果的接法。
- 生产审计落点待决。建议保留请求 ID 唯一约束与可独立更新的清理状态，确认数字主体 ID 的权威映射、恢复时的存储所有权和保留策略，再评审如何与 `AuditService` 的脱敏和查看路径衔接。旧请求 ID 的去重周期须覆盖其可被拒绝重放的生命周期。

参考技能为 `database-ops`、`rust-fundamentals`、`error-handler` 和 `test-development`。
