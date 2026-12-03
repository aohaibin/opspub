# 36B-Windows-4A 独立验收回执

**建议暂缓通过 4A。** 实现方的成功路径日志支持本轮 `CredReadW` 拒绝判定。独立静态复核发现创建成功后的异常路径可能留下合成条目，当前夹具未达到复跑条件。验收基线为 `opspub` / `bcfb14d`，范围仅为 Windows 安装态、单条合成 Generic Credential 的读取对照和清理。

## 第 1 批：阻断项

**P1 · 标准输出失败可跳过精确删除。** `CredWriteW` 在第 87 行成功后，第 90 行立即执行 `println!`，后续普通和受限对照也直接打印。标准输出写失败（例如重定向的日志管道提前关闭）会使 `println!` panic。当前闭包只把 `Result` 错误送到第 106 行的 `CredDeleteW`，凭据没有随栈展开执行的清理守卫。外层 PowerShell `finally` 回收安装资源，凭据仍可能留在当前登录会话。若 `CredDeleteW` 自身失败且条目仍在，代码只断言复读结果并报错，也没有受控补偿。这是静态反例，当前没有观测到实际残留。 [写入与删除路径](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/runner.rs#L87) · [后续输出](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/runner.rs#L153) · [外层清理](../scripts/verify-db-agent-installed-fixture.ps1#L140)

**推荐裁决。** 保留原日志作为单次正常路径证据，待实现方在写成功后、任何可失败的日志或探针操作之前确立精确目标的清理责任。显式删除需要返回可区分的删除与复读状态，异常退出需要尽力回收；删除未确认时保留仅含本轮合成目标的恢复信息。先用惰性替身验证日志写失败、探针报错和删除失败的处理，再用一个新随机合成条目复验。 [数据库验收清单](review-checklist.md#数据库与中间件扩展通用验收)

## 第 2 批：非阻断项

- **目标边界。** 约定入口用 `Uuid::new_v4()` 创建独立工作目录，写入、四次普通对照与一次受限对照、删除都使用同一目录派生的规范目标和 `CRED_TYPE_GENERIC`。创建前须读到 `1168`，写入成功后才尝试删除。探针拒绝参数，成功读取时直接释放 Win32 返回结构。探针的独立入口只验证工作目录末段的格式，因此这项确认限于受控调用链。前置 `CredReadW` 与 `CredWriteW` 之间没有原子保留语义，随机命名是本轮避免误指已有条目的主要保障。 [目标规则](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/target.rs#L7) · [运行器](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/runner.rs#L25) · [读取探针](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_read_probe.rs#L29)
- **身份与对照。** 普通子进程和受限子进程使用同一安装态探针副本和工作目录。启动器在恢复线程前核验摘要、已加载映像、Job、同用户 SID、预期 AppContainer SID 与零能力，探针独立读出 `TokenIsAppContainer`。受限前后的普通读取均成功，支持该条目在受限观察期间存在。脚本显式选择 4A 分支，凭据 API 功能位于开发依赖。 [启动分支](../src-tauri/db-agent-candidate/windows-launcher/examples/installed_fixture.rs#L90) · [映像核验](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs#L196) · [令牌断言](../src-tauri/db-agent-candidate/windows-launcher/src/identity.rs#L108) · [开发依赖](../src-tauri/db-agent-candidate/windows-launcher/Cargo.toml#L23)

## 第 3 批：实测证据与独立核验

### 实现方实测，独立核对原日志

| 阶段 | `TokenIsAppContainer` | `CredReadW` Win32 | 进程退出码 |
| --- | ---: | ---: | ---: |
| 创建前 | 0 | 1168 | 0 |
| 创建后普通正对照 | 0 | 0 | 0 |
| 受限读取 | 1 | 5 | 0 |
| 受限后普通复读 | 0 | 0 | 0 |
| 精确删除后 | 0 | 1168 | 0 |

原日志记录 `CredWriteW` 和 `CredDeleteW` 均返回 `0`，profile 目录及 ACL、工作目录、探针目录、安装目录及卸载注册项的清理检查通过。安装、卸载、构建、运行器及外层脚本退出码均为 `0`。退出码证明执行完成，受限读取的结果由 Win32 `5` 给出。 [实施回执](db-step-36b-windows-4a-implementation-result.md) · [原日志](../src-tauri/target/db-agent-windows-launcher/4a-validation-1.log)

### 本次独立核验

- `Get-FileHash -Algorithm SHA256` 复算原日志为 `DAD29FF297E7E1389607B9756B52D797A2674D98E0872EECB63F949590E04602`。现存探针构建件摘要为 `AD8B879FCCA28E68326310336BD380AC43506CA1CF129FC5E34AA528BB28856F`，NSIS 夹具包摘要为 `047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986`，均与实施证据一致。按行提取并核对五个观测的顺序。只读检查确认原日志指向的精确临时根和固定夹具卸载注册项当前均不存在。
- PowerShell `Parser.ParseFile` 返回零个语法错误，作用域内已跟踪改动的 `git diff --check` 退出 `0`，六个测试源文件均通过严格 UTF-8 解码且无 BOM。开始写回执前 Git 索引为空。

### 未验证

- 清理阻断成立后，本次未执行 `-CredentialIsolation`，未新建合成凭据。当前登录会话的凭据读取、清理故障注入及前次条目的实际删除均未做独立运行验证。前次删除证据来自原日志中的 `CredDeleteW=0` 和后续 `1168`。
- 专用隔离账号、最低 Windows 版本、其他凭据类型或持久级别、非空 blob、源缺失或锁定、轮换与崩溃恢复均待验证。3B 生命周期、网络和生产接线在本批范围外。

本次未启动 OpsPub、访问外网、枚举或读取真实凭据，也未尝试绕过。参考项目技能 `check`、`database-ops`，测试命令参考 `test-development`。
