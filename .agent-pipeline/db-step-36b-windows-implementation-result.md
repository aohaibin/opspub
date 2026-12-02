# 第 36B 项 Windows 隔离合成验证

**裁决建议为通过本批合成验证，交独立验收。** 在 Windows x64 非提升用户会话中，标准 AppContainer 和 Job Object 候选通过了合成文件访问控制和进程树回收。交付源码重新编译及四个复验场景均退出 0。建议暂缓 Windows 生产启用，待生产边界另批验证。

依据为 [36B 任务书](db-step-36b-windows-implementation.json)、[36B 评估](db-step-36b-assessment-result.md)、[数据库验收清单](review-checklist.md#数据库与中间件扩展通用验收) 和 [第 35 项最终复验](db-step-35-review-rework-2-result.md)。基线为 `6f911ec8e9ea1de330142cf9dba81f901ec193f6`。第 34、35、36A、37 项沿用既有验收，第 08 项继续挂起，涉及 Agent 持有长期凭据的第 19、38 项资源继续挂起。认证材料由 Rust 宿主持有，Agent 只接收短期 `connection_ref`。

## 交付文件

- 本报告。
- 合成探针与 Win32 启动器源码。使用 `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` 启动零能力 AppContainer，通过 `PROC_THREAD_ATTRIBUTE_JOB_LIST` 在执行探针代码前加入匿名 Job。Job 仅保留一个不可继承句柄，设置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，创建进程时关闭句柄继承。 [probe.c](db-step-36b-windows-probe/probe.c)
- 独立运行脚本。每次使用唯一的临时夹具，生成 SQLite 和占位标记，设置 ACL，运行探针，核对合成文件哈希和目录清理。AppContainer 场景生成唯一配置名并在结束时调用删除 API。 [run-probe.py](db-step-36b-windows-probe/run-probe.py)

探针源码和脚本复制到编译目录后逐文件比对 SHA-256 一致。

| 文件 | SHA-256 |
| --- | --- |
| `probe.c` | `204F40E3FAAA192B5B5EC609F65464F0CD736E58236BE46D8FC1D57606834892` |
| `run-probe.py` | `B6902F0D3AF0A1F45DB235E5D9940FBB2256B7BCCE72AEAFAC3FCF85E3D48E5F` |

## 环境与复验命令

Windows 26H2 x64，内部版本 `26300.9818`，夹具位于 NTFS，Python 3.12 的 SQLite 为 `3.42.0`，MSVC 工具目录版本 `14.44.35207`。探针每次记录 `launcher_elevated=0`。桌面应用、项目任务和生产 Agent 本批均未启动。实测对象限于本机合成进程及其生成的夹具。

从工作树复制两个交付源码到一个空的临时编译目录，在该目录运行以下命令。Visual Studio 安装位置因机器而异，可用 `vswhere` 定位。以下为本机实际使用的最终命令，四个探针命令分别运行并记录各自的 `$LASTEXITCODE`。

```powershell
$build = 'call C:\VS\BuildTools2022\Common7\Tools\VsDevCmd.bat -arch=amd64 -host_arch=amd64 -no_logo && cl.exe /nologo /W4 /WX /O2 /MT /std:c17 /utf-8 probe.c /link /subsystem:windows /entry:wmainCRTStartup /out:probe.exe Advapi32.lib Userenv.lib'
& cmd.exe /d /c $build
& python run-probe.py host-access probe.exe
& python run-probe.py container-access probe.exe
& python run-probe.py tree-kill probe.exe
& python run-probe.py tree-parent-exit probe.exe
```

运行脚本使用 `whoami.exe /user /fo csv /nh` 获取普通用户 SID。宿主侧用 `icacls.exe` 收敛夹具根目录 ACL，将根目录和探针文件的读取与执行授给唯一 AppContainer SID，将 `allowed` 的修改权限及低完整性标签限定在工作子目录。合成 SQLite 与凭据标记位于同级的 `host-only`，继承普通用户访问权。普通与受限对照使用同一个二进制、同样的目录结构和访问代码，每次重建夹具。受限进程的 APPDATA、LOCALAPPDATA、USERPROFILE、TEMP 和 TMP 设为夹具工作目录，系统路径取自 `GetWindowsDirectoryW`。

## 分批实测与退出码

证据目录为 `%TEMP%\opspub-db36b-win-9c4857a1`，批次 15–19 位于其 `final` 子目录。各原始日志首行记录实际命令，末行记录退出码。表中控制台编译命令与上述最终命令一致，去掉 `/subsystem:windows /entry:wmainCRTStartup`。

| 批次及日志 | 实际入口 | 退出码 | 读数 |
| --- | --- | ---: | --- |
| `01-fixture-smoke.log` | `python 01-fixture-smoke.py` | 0 | 唯一 NTFS 临时夹具建立，SQLite 有效，普通身份读取合成文件，临时目录移除。 |
| `02-build.log` | 控制台编译 | 0 | 仅派生容器 SID 的首版通过 `/W4 /WX`。 |
| `03-host-access.log` | `python run-probe.py host-access probe.exe` | 0 | 同用户普通进程读取 SQLite 和标记成功，可在同级目录新建文件。 |
| `04-container-access.log` | `python run-probe.py container-access probe.exe` | 30 | 仅派生 SID 且未创建配置文件时，`CreateProcessW` 返回 `2`。探针未启动，夹具已移除。 |
| `05-build-profile.log` | 控制台编译 | 0 | 加入临时配置创建与删除。 |
| `06-container-access-profile.log` | `python run-probe.py container-access probe.exe` | 30 | 临时配置创建成功，空环境启动返回 `203`。夹具移除，配置删除返回 `S_OK`。 |
| `07-build-env.log` | 控制台编译 | 0 | 加入显式最小环境。 |
| `08-container-access-env.log` | `python run-probe.py container-access probe.exe` | 0 | 成功启动 AppContainer。工作目录四项操作返回 `0`，同级三个操作返回 `5`。 |
| `09-tree-kill.log` | `python run-probe.py tree-kill probe.exe` | 30 | 三个探针均启动且关闭 Job 后均已退出。Job 计数为 `6`，探针数量断言失败。 |
| `10-build-pid-list.log` | 控制台编译 | 0 | 加入 Job PID 清单和按进程句柄的成员断言。 |
| `11-tree-kill-retest.log` | `python run-probe.py tree-kill probe.exe` | 30 | Job 枚举出 6 个不同 PID，其中 3 个为探针。额外成员使断言失败。 |
| `12-build-windows-subsystem.log` | GUI 子系统编译 | 0 | 同一源码改用 Windows GUI 子系统链接。 |
| `13-tree-kill-windows-subsystem.log` | `python run-probe.py tree-kill probe.exe` | 0 | Job 清单仅含三个探针，三个进程句柄在关闭后全部终止。 |
| `14-tree-parent-exit-windows-subsystem.log` | `python run-probe.py tree-parent-exit probe.exe` | 0 | 父进程正常退出，剩两个后代。关闭 Job 后两者均终止。 |
| `15-final-build.log` | GUI 子系统编译 | 0 | 从交付版本的逐字节副本重新构建，通过 `/W4 /WX`。 |
| `16-final-host-access.log` | `python run-probe.py host-access probe.exe` | 0 | `app_container=0 same_user=1`。工作目录四项操作与同级三个操作全部返回 `0`。 |
| `17-final-container-access.log` | `python run-probe.py container-access probe.exe` | 0 | `app_container=1 same_user=1 same_container=1 capabilities=0`。工作目录读、写、重读和删除均返回 `0`。同级合成 SQLite 读取、凭据标记读取、创建文件均返回 `ERROR_ACCESS_DENIED (5)`。 |
| `18-final-tree-kill.log` | `python run-probe.py tree-kill probe.exe` | 0 | Job 三个 PID 与三代探针相符，均报告同一容器且无能力。关闭前三个句柄返回 `WAIT_TIMEOUT (258)`，关闭后均返回 `WAIT_OBJECT_0 (0)`。 |
| `19-final-tree-parent-exit.log` | `python run-probe.py tree-parent-exit probe.exe` | 0 | 父进程自然退出码 `0`。Job 清单从 3 变 2，仅子、孙仍在运行。关闭后两个后代句柄均返回 `WAIT_OBJECT_0 (0)`。 |

`04` 与 `06` 是启动失败，没有把启动错误当作访问拒绝。配置存在并使用显式环境时启动成功，具体触发 `203` 的环境变量未逐项定位。控制台构建的三个额外成员身份未核验。GUI 子系统构建在两种退出情形中均只观测到三个探针。回收的判据是句柄状态和 Job 成员清单，关闭 Job 后观察到的进程退出码同为 `0`。

最终四个场景中，合成 SQLite 和标记文件的前后 SHA-256 一致，夹具均移除，受限场景的 `DeleteAppContainerProfile` 均返回 `0x00000000`。此后用 `Get-ChildItem` 与 `Get-Content` 逐个核对 19 份日志末行，再用 `Test-Path -LiteralPath` 复查日志中的 12 个命名夹具路径均不存在，核对退出 `0`。编译源码、可执行文件和日志保留在证据目录供复验。

## 未验证、风险及后续批次

| 项目 | 本批证据与后续 |
| --- | --- |
| 生产 Windows Credential Manager 拒绝 | **未验证。** 仅有普通用户可读的合成磁盘文件对照。下一批需为凭据库单独设计隔离验收，并保持认证材料在 Rust 宿主。 |
| 网络隔离 | **未验证。** 令牌能力数为零。DNS、IPv4、IPv6、回环及实际出站均缺少动态证据。 |
| Windows 最低支持版本 | **未验证。** 本批只有 `26300.9818`。下一批在声明的最低版本复测 AppContainer、原子 Job 加入和回收。 |
| 安装包及实际桌面退出 | **未验证。** 安装路径 ACL、签名、更新、真实桌面 Agent 启停与 IPC 句柄白名单需单独复验。 |
| Linux | **未验证。** 待 Linux 合成隔离批次。 |
| macOS | **未验证。** 待 macOS 合成隔离批次。 |
| 生产文件系统与资源边界 | **未验证。** 本批只覆盖显式 ACL 的夹具。标准 AppContainer 可使用 Windows 允许运行所需的资源，系统公共路径、共享对象、重解析点和任意用户数据的全盘拒绝证据缺失。 |
| 宿主异常和 Windows 配置资源 | **未验证。** 强制关 Job 和父探针自然退出已测。宿主崩溃、系统重启、Job 嵌套限制及失败重试、遗留配置的恢复未测。临时配置清理证据是删除 API 返回值，未独立核验其系统存储。 |
| 真实数据库、JDBC 驱动、审计与取消闭环 | **未验证。** 待生产入口批次按宿主持有认证材料的约束另行验证。 |

## 需决策

推荐先以这两个源码文件和 15–19 批日志进入独立验收。若要推进 Windows 生产接入，推荐将最低支持版本、安装包中的身份与句柄边界、真实凭据库拒绝及网络边界作为下一批的准入条件。任何目标环境无法稳定建立受限身份或完整回收进程树时，建议否决该环境的生产候选。

参考技能为 `security-permissions` 和 `test-development`。交付保留在工作树等待独立验收。

