# 36B-Windows-1 独立验收

**建议通过本批 Windows 合成验证。阻断项无。** 在 Windows x64 `26300.9818`、NTFS、非提升会话中，从交付源码重新编译，四个模式各自使用新建的独立合成夹具。受限身份、许可目录操作、合成宿主文件读取拒绝、两种进程树回收路径和夹具清理均复验通过。

范围依据为 [任务书](db-step-36b-windows-implementation.json)、[实现报告](db-step-36b-windows-implementation-result.md)及[验收清单数据库段](review-checklist.md#数据库与中间件扩展通用验收)。34、35、36A、37 沿用既有裁决，08 继续挂起。本次只运行本机合成探针，数据为现场生成的 SQLite 样本和固定占位标记。

## 非阻断项

- **配置清理有异常窗口。** 创建配置调用在进入 `try/finally` 前完成。如果创建已生效且调用方在取得成功结果前超时或被中止，当前清理分支可能不会执行。三次正常的容器复验均收到删除 API 的 `S_OK`。异常场景为源码观察，未注入故障。 [run-probe.py](db-step-36b-windows-probe/run-probe.py#L60)
- **原生入口信任测试调用方提供的路径。** Python 入口创建唯一夹具并验证根路径。直接调用原生入口时，启动器接受传入的可执行文件和工作目录，文件探针随后使用相对路径。这次通过受审阅的 Python 入口运行四批。 [run-probe.py](db-step-36b-windows-probe/run-probe.py#L87) · [probe.c](db-step-36b-windows-probe/probe.c#L343) · [probe.c](db-step-36b-windows-probe/probe.c#L459)

## 源码与实现日志

- `probe.c` 在启动时设置零能力 AppContainer 与 Job 成员属性，关闭句柄继承，Job 启用 `KILL_ON_JOB_CLOSE`。探针自行核对令牌用户、容器 SID 和能力数。进程树判据为 PID 清单、句柄成员关系和关闭前后等待状态。 [身份校验](db-step-36b-windows-probe/probe.c#L71) · [Job 校验](db-step-36b-windows-probe/probe.c#L205) · [启动属性](db-step-36b-windows-probe/probe.c#L302)
- Python 入口在每次运行时创建全新夹具，按 SID 授予权限，低完整性标签仅设置在 `allowed`。两个宿主样本由普通用户读取得到基线哈希，运行后复查哈希及探针文件是否残留。 [夹具生成](db-step-36b-windows-probe/run-probe.py#L39) · [ACL 与清理核对](db-step-36b-windows-probe/run-probe.py#L80)
- 两份工作树源码和实现日志的 `final` 源码副本与报告哈希逐文件一致。 `probe.c` 为 `204F40E3FAAA192B5B5EC609F65464F0CD736E58236BE46D8FC1D57606834892`，`run-probe.py` 为 `B6902F0D3AF0A1F45DB235E5D9940FBB2256B7BCCE72AEAFAC3FCF85E3D48E5F`。
- 在 `%TEMP%\opspub-db36b-win-9c4857a1` 核对 01–19 号日志的命令、退出码和关键读数。04、06 号退出 `30`，`CreateProcessW` 分别返回 `2` 和 `203`，探针未启动。09、11 号退出 `30`，控制台构建的 Job 计数为 6，成员断言失败。最终 15–19 号均退出 `0`，12 个历史夹具路径经 `Test-Path -LiteralPath` 复查均不存在。

## 独立复验命令与读数

证据目录为 `%TEMP%\opspub-db36b-review-18915e52`。以逐字节相同的候选副本编译。四个运行命令在编译目录执行，每次将 `TEMP` 和 `TMP` 指向单独创建的临时父目录。Python 版本为 3.12.0，合成库使用 SQLite 3.42.0。

```powershell
$build = 'call C:\VS\BuildTools2022\Common7\Tools\VsDevCmd.bat -arch=amd64 -host_arch=amd64 -no_logo && cl.exe /nologo /W4 /WX /O2 /MT /std:c17 /utf-8 probe.c /link /subsystem:windows /entry:wmainCRTStartup /out:probe.exe Advapi32.lib Userenv.lib'
& cmd.exe /d /c $build
```

| 日志 | 实际命令 | 退出码 | 读数 |
| --- | --- | ---: | --- |
| `01-build.log` | 上述 MSVC 命令 | 0 | `/W4 /WX` 通过。 |
| `02-host-access.log` | `python run-probe.py host-access probe.exe` | 0 | `launcher_elevated=0`，`app_container=0 same_user=1`。许可目录读、创建、重读、删除均为 `0`。同级 SQLite 读取、标记读取、新建文件均为 `0`，宿主侧观测到新建文件。 |
| `03-container-access.log` | `python run-probe.py container-access probe.exe` | 0 | `launcher_elevated=0`，`app_container=1 same_user=1 same_container=1 capabilities=0`。许可目录四项均为 `0`，同级三项均为 `5`（`ERROR_ACCESS_DENIED`）。 |
| `04-tree-kill.log` | `python run-probe.py tree-kill probe.exe` | 0 | 17556、42180、49252 与 Job 清单相符。三代均为同用户、同容器且零能力，关闭前等待均为 `258`，关闭后均为 `0`。 |
| `05-tree-parent-exit.log` | `python run-probe.py tree-parent-exit probe.exe` | 0 | 19500、32412、10820 初始均在 Job 内，三代的受限身份均符合预期。父探针自然退出码 `0`，Job 清单从 3 变为 2。两个后代关闭前等待均为 `258`，关闭后均为 `0`。 |
| `06-cleanup-audit.log` | `Get-ChildItem -Filter '0[2-5]-*.log'` 后解析记录 | 1 | 本次验收使用的文件筛选未匹配日志，计数校验停止。 |
| `07-cleanup-audit.log` | `Get-ChildItem -File \| Where-Object Name -Match '^0[2-5]-.*\.log$'` 后解析记录 | 1 | 本次生成的日志混用了 ASCII 首行和 UTF-16LE 正文，计数校验停止。 |
| `08-cleanup-audit.log` | 将 01–05 日志转为 UTF-8 无 BOM，再用 `Get-Process -Id`、`Test-Path -LiteralPath` 复核 | 0 | 六个记录 PID 均不存在，四个夹具和各自父目录路径均不存在。核对并删除本次编译副本、二进制和对象文件，编译目录已移除。 |

四次运行都记录两份宿主样本的前后 SHA-256 一致、`scratch_removed=True`、`fixture_removed=True`，并分别从宿主侧看到临时父目录为空。三个容器运行的创建和删除配置调用均返回 `0x00000000`，两个命令的退出码均为 `0`。保留验收日志以供复核。

## 未验证与裁决

- 生产 Windows Credential Manager、真实凭据库、真实数据库、JDBC 驱动、应用与实际 Agent 启停、审计和取消闭环均未验证。
- 网络边界未验证，零能力的动态读数只覆盖令牌。真实宿主文件系统边界、共享系统资源和重解析点未验证。
- Windows 最低支持版本、安装包和更新路径、Linux、macOS 均未验证。
- 配置清理证据止于 `DeleteAppContainerProfile` 返回值，系统存储残留未独立核验。宿主崩溃、Job 嵌套、配置创建中断后的恢复，以及早期多出的三个 Job 成员的身份均未验证。

推荐总控接受 36B-Windows-1 合成证据，生产启用维持待定。提交裁决可按本批范围独立处理，生产接入以目标 Windows 版本、安装态身份和句柄边界、真实凭据库拒绝及网络边界的证据为准。

参考技能为 `check`、`test-development` 和 `security-permissions`。
