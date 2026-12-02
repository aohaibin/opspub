# 36B-Host-E 独立验收结果

**裁决建议为退回返工。** 共享缓存连接可绕过候选声明的单所有者约束，导致恢复流程误判正在执行的请求，并在原回调结束前开放第二个执行入口。默认私有缓存路径的定向测试、编译和格式检查通过。第 08 项三文件的原始字节散列均与 Host-B 验收基线相同。

验收依据为数据库段清单、Host-E 任务单与实现报告、宿主契约及返工复验、Host-B 验收和当前台账。源码审查限于 `host_audit.rs`、`host_audit/sqlite.rs`、`host_audit/tests.rs` 和 `database_agent.rs` 的单行模块声明。请求 ID、会话代次只核对既有类型接口。参考技能为 `check`、`database-ops` 和 `test-development`。[数据库验收清单](review-checklist.md#L17) · [任务单](db-step-36b-host-e-implementation.json) · [实现报告](db-step-36b-host-e-implementation-result.md) · [宿主契约](db-step-36b-host-contract-result.md#审计与失败关闭) · [契约返工复验](db-step-36b-host-contract-review-rework-1.md) · [Host-B 验收](db-step-36b-host-b-review-result.md)

## 阻断项

**B1. 共享缓存允许第二个所有者误收尾在途请求。** `HostAudit::open(Connection)` 接收任意自动提交连接。SQLite 适配器设定 `locking_mode=EXCLUSIVE` 后直接初始化并执行恢复。相同的库文件用两个 `SQLITE_OPEN_SHARED_CACHE` 连接打开时，文件排他锁未能隔开共享同一页缓存的连接。候选仅依赖实例内的 `&mut self` 串行化和 SQLite 的文件锁。现有双所有者用例使用默认连接，覆盖不到共享缓存。[宿主入口](../src-tauri/src/services/database_agent/host_audit.rs#L127) · [排他锁配置](../src-tauri/src/services/database_agent/host_audit/sqlite.rs#L12) · [中断更新](../src-tauri/src/services/database_agent/host_audit/sqlite.rs#L116) · [现有排他测试](../src-tauri/src/services/database_agent/host_audit/tests.rs#L282)

1. 为同一临时库用 `OpenFlags::default() | OpenFlags::SQLITE_OPEN_SHARED_CACHE` 创建连接，`busy_timeout` 设为零。第一个入口执行请求 A，进入合成回调意味着 attempt 首写已返回。
2. 在 A 的回调内用第二个连接调用 `HostAudit::open`，打开成功。此时第二个入口拒绝 A 的重复请求，但成功执行并交付另一个请求 B。
3. A 回调返回成功后，第一个入口返回 `Unavailable`。库中 A 的终态为 `elapsed_ms=NULL, result_category=interrupted, cleanup_status=pending`，B 已记为 `success`。DELETE 与 WAL 均复现。两个默认私有缓存连接在两种日志模式下均拒绝第二个所有者。

建议让隔离适配器自行打开文件库，显式选用 `SQLITE_OPEN_PRIVATE_CACHE`，并维持已验证的排他所有权。若组合入口需要共享连接，由数据库锁之外的所有权机制保证恢复与活跃请求互斥。返工验收应保持 A 的合成回调在途，断言第二个入口无法执行恢复或接受 B，同时核对 A 仍能写入真实终态。补齐后再进入 F 的组合验收。

## 已验证

| 检查项 | 观察结果 |
| --- | --- |
| 固定字段和敏感标记 | 逐列核对九列。请求 ID、数字主体和连接 ID、资源和动作枚举、会话代次、耗时、终因、清理状态与预期一致。合成引用、游标、凭据、DSN、SQL、行数据和原始驱动错误在审计行、固定错误及 SQLite 主文件原始字节中均无匹配。独立探针另对终写失败与清理后的主文件分别扫描 20,480 字节，连同合成 SQLite 错误标记共查八个标记，均无匹配。 |
| attempt 首写失败 | 仓库测试用 `BEFORE INSERT` 中止。独立探针在临时库用延迟外键触发自动提交失败。两种故障均返回 `Unavailable`，回调为零，后续调用返回 `Closed`，首写失败未留下审计行。 |
| 终态失败和入口恢复 | 回调只执行一次，终写失败返回固定 `Unavailable`，结果未交付。故障持续时补写失败，新请求返回 `Closed`。解除故障后显式恢复补写已知终因，再次恢复保持原记录。旧 ID 被拒绝。 |
| 重复终态 | 同一请求重复写入不同终态两次，原始行的终因、耗时和清理状态均保留。绑定前拒绝按固定类别登记，同一 ID 后续不能执行。 |
| 中断恢复 | 仓库测试关闭并重开临时文件库。独立子进程在回调内调用 `process::exit(42)`，跳过 Rust 析构。新入口打开前读到已提交的未结 attempt，随后得到 `interrupted/pending`，旧 ID 被拒绝且回调未重放。 |
| 清理状态独立重试 | 清理更新报错后保留 `pending` 并关闭入口。解除故障后可在该入口按原 ID 重试，两次确认均成功。重开后逐列比较，只有清理状态变为 `confirmed`。 |

仓库定向测试使用真实项目类型和候选源码。独立探针在系统临时目录编译两份候选源码的原字节副本，复用本机缓存中的同版 bundled SQLite，外围请求标识、会话和资源类型使用合成替身。探针编译与各对照、复现、故障断言的退出码为 0。主动退出的子进程按预期返回 42，恢复检查返回 0。共享缓存复现的退出码表示探针观察到了上述错误行为。[定向测试](../src-tauri/src/services/database_agent/host_audit/tests.rs#L76) · [原始字节检查](../src-tauri/src/services/database_agent/host_audit/tests.rs#L305)

## 非阻断项

- 若只有 INSERT 持续失败，显式 `recover()` 可返回成功，因为恢复只补写终态或调和未结记录。独立探针确认下一次首写仍失败、回调保持为零、入口再次关闭。组合接线应把恢复成功解释为审计记录调和完毕，并继续以每次 attempt 提交作为执行准入条件。[首写闸门](../src-tauri/src/services/database_agent/host_audit.rs#L185) · [恢复路径](../src-tauri/src/services/database_agent/host_audit.rs#L221)
- 编译输出既有 `AlertRule` 和 `is_restart_nginx` 的 `dead_code` 警告。Git 对模块声明所在文件提示后续可能转换换行，差异检查退出码为 0。

## 实际命令与第 08 项核对

在仓库根运行，Cargo 使用系统临时目录中的既有 `opspub-db36b-host-b-review-target` 构建缓存。

| 命令 | 结果 | 退出码 |
| --- | --- | ---: |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_audit::tests -- --test-threads=1` | 8 通过，0 失败 | 0 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 通过 | 0 |
| `rustfmt --check --edition 2021 src-tauri/src/services/database_agent/host_audit.rs` | 通过，覆盖两个子模块 | 0 |
| `rustfmt --check --edition 2021 --config skip_children=true src-tauri/src/services/database_agent.rs` | 通过 | 0 |
| `git diff --check -- src-tauri/src/services/database_agent.rs` | 通过 | 0 |
| `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 三项均匹配 | 0 |

| 第 08 项文件 | 当前原始字节的 Git blob 散列 |
| --- | --- |
| `src-tauri/src/database/mod.rs` | `353324afa0b81aca87b2d6b605155d2749641fd5` |
| `src-tauri/src/services/database_connection.rs` | `a5c111a17fc7e9790307d6e4ff5900dbf4abd61c` |
| `src-tauri/src/services/resource_connection.rs` | `038c6c434b22ac4c6ea3a44587571fb4158b78f7` |

散列同时匹配实现报告和较早的 Host-B 独立验收记录。本轮仓库交付仅本报告，候选四文件的原始字节散列复核一致，暂存区为空。[Host-E 基线](db-step-36b-host-e-implementation-result.md#实际验证) · [Host-B 基线](db-step-36b-host-b-review-result.md#实际验证)

## 未验证与需决策

- 证据覆盖当前 Windows 下的临时主库文件，WAL 仅用作所有权对照。WAL、SHM、回滚日志的敏感标记扫描，外部强杀、掉电、磁盘故障和非 Windows 文件锁语义待验证。
- A–E 组合中的请求关联、主动隔离和回收确认，以及生产 `AuditService`、真实凭据、数据库、驱动、网络、桌面启动和全量回归均未验证。建议生产审计落点另行裁决，先在 F 的合成入口证明所有权、失败关闭、结果交付及清理确认的完整顺序。
