# 36B-Windows-4A 第 1 轮返工独立复验

**建议关闭 P1，通过本轮 4A。** 原反例是创建成功后输出失败导致跳过精确删除。返工后，观察或输出返回错误均先完成清理，观察阶段栈展开也会触发清理守卫。独立复跑六个替身和一条新随机合成凭据，未发现本轮核心反例。复验日期为 2026-12-03，基线为 `opspub` / `bcfb14d`。依据为[数据库验收清单](review-checklist.md#数据库与中间件扩展通用验收)、[实施约定](db-step-36b-windows-4a-implementation.json)、[原审查](db-step-36b-windows-4a-review-result.md)及[返工回执](db-step-36b-windows-4a-rework-1-result.md)。

## 第 1 批　核心反例与裁决

- **阻断项：无。** 普通进程先确认精确目标为 `1168`，再排他创建并同步恢复文件。`CredWriteW` 成功到守卫启用之间没有日志或探针调用。观察返回 `Err` 仍进入显式清理，观察阶段 panic 展开进入 `Drop`。两条路径都对同一 UTF-16 目标和 `CRED_TYPE_GENERIC` 调用删除与独立复读。首次复读未得 `1168` 时再做一轮。只有确认 `1168` 才尝试移除恢复文件。显式清理未确认时，清理错误优先于观察和输出错误，含尝试码及恢复文件路径。文件仅存目标、类型与会话持久级别，独立于标准输出和临时安装根。 [守卫](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/cleanup.rs#L21) · [Win32 调用](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/runner.rs#L83)
- **非阻断项，静态推断，未动态验证。** 栈展开与两次删除失败叠加时，`Drop` 保留原恢复文件但丢弃清理状态，尝试码不会追加到文件。本轮约定的精确恢复信息仍在。若删除与复读均成功但移除恢复文件失败，会返回文件系统错误并留下记录，后续应先以同会话精确复读判定条目状态。 [确认与析构](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/cleanup.rs#L87)
- **决策建议。** 关闭原 P1，裁决范围限于本夹具的合成 Generic 条目。若验收要求双故障下也要持久保存每次 Win32 返回码，建议否决该扩展要求的通过裁决并另补替身；本轮恢复文件不含这些码。

## 第 2 批　离线替身

预检确认两个原日志 SHA-256 与返工回执一致，PowerShell 脚本解析错误为 `0`。定向测试重新执行，退出 `0`，`6 passed; 0 failed`。替身不访问凭据库，断言了创建前恢复文件已写入、调用顺序和文件状态。 [替身源码](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/cleanup_tests.rs#L28)

| 注入 | 断言结果（删除码 / 复读码） |
| --- | --- |
| 创建后与汇报时均 `BrokenPipe` | `0 / 1168`，移除恢复文件，返回输出错误 |
| 探针错误 | `0 / 1168`，移除恢复文件，返回探针错误 |
| 首次删除失败 | `5 / 0` → `0 / 1168`，移除恢复文件 |
| 持续删除失败且汇报断管 | 两次 `5 / 0`，保留精确恢复文件，返回清理错误 |
| 删除成功但复读失败 | `0 / 5` → `0 / 1168`，移除恢复文件 |
| 观察阶段 panic 展开 | 守卫执行 `0 / 1168`，移除恢复文件 |

## 第 3 批　新随机合成条目

非提升 Windows 会话（系统 build `26300`）。核对已验 NSIS 包、生成脚本和暂存 helper 摘要，安装脚本禁用 WebView2 下载，静默安装未传应用启动开关。探针取本轮 UUID v4 工作目录名为目标，拒收参数，成功时直接释放 `CredReadW` 返回结构，日志只取令牌标志和数值状态。新目标为 `opspub-db36b4a-cred-f718759ec59d426a88988b4aa5b468cf`，仅写一次，会话持久、空 blob，`CredWriteW=0`。 [入口](../scripts/verify-db-agent-installed-fixture.ps1#L83) · [探针](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_read_probe.rs#L29)

| 阶段 | PID | `TokenIsAppContainer` | Win32 读数 |
| --- | ---: | ---: | --- |
| 普通，创建前 | 15880 | 0 | `CredReadW=1168` |
| 普通，创建后 | 38448 | 0 | `CredReadW=0` |
| 现有受限启动器 | 5836 | 1 | `CredReadW=5` |
| 普通，受限探针退出后 | 20468 | 0 | `CredReadW=0` |
| 普通运行器，同一目标显式清理 | — | — | 首轮 `CredDeleteW=0`，独立 `CredReadW=1168` |

构建、安装器、四个探针、运行器、卸载器和脚本均退出 `0`。同一安装态探针 SHA-256 为 `AD8B879FCCA28E68326310336BD380AC43506CA1CF129FC5E34AA528BB28856F`。受限启动器记录了恢复线程前的 Job、令牌和映像检查。夹具报告 profile、ACL、工作目录和探针目录回收通过。事后按本次精确路径和 PID 核对，恢复文件、临时根、夹具卸载注册项及四个探针进程均已消失。

```powershell
cargo test --locked --offline --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml --target-dir src-tauri/target/db-agent-windows-launcher --example installed_fixture credential_fixture::cleanup::tests -- --test-threads=1
powershell.exe -NoProfile -File .\scripts\verify-db-agent-installed-fixture.ps1 -CredentialIsolation
```

## 未验证

Windows 真实 API 故障、强制终止、断电、跨登录会话恢复、碰撞并发和其他凭据类型未验证。故障读数来自替身，安装态只验证正常路径。全程离线，仅触及本次单条新合成目标。没有枚举或接触真实凭据、启动 OpsPub 或尝试绕过隔离。参考 `check` 和 `test-development` 技能。
