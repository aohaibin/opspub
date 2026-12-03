# 36B-Windows-3A 实施结果

**建议交独立验收 Windows 受限启动候选，生产 Agent 入口继续关闭。** 在 Windows 11 Home 26H2 x64 `26300.9818` 的非提升会话中，最后三轮各通过 4 项合成测试。每轮实际创建 6 个受限进程，其中 1 个因核验失败在恢复初始线程前终止。本批从工作树外的 NSIS 安装位置启动和声明最低 Windows build 的验证仍待 3B。基线为 `opspub` 的 `48c0731`，工作树交付，未暂存、提交或推送。 [任务书](db-step-36b-windows-3a-implementation.json) · [G1 独立复核](db-step-36b-g1-review-result.md) · [Host-G 独立验收](db-step-36b-host-g-review-result.md) · [Windows-2 最终复验](db-step-36b-windows-2-review-rework-1-result.md) · [Windows-1 探针](db-step-36b-windows-probe/probe.c)

## 候选实现

- 独立 Rust crate 由局部夹具调用。调用方提供受 ACL 保护的本地 helper 目录、可信 SHA-256 和独立工作目录。启动器固定文件名 `opspub-db-agent.exe`，逐级持有目录句柄并拒绝重解析点，执行前核对单链接和摘要，并在持有禁止写与删除共享的文件句柄时核对挂起进程的映像身份。 [路径与映像核验](../src-tauri/db-agent-candidate/windows-launcher/src/image.rs)
- 通过 `CreateProcessW` 同时设置零能力 AppContainer、Job 清单和 stdio 句柄清单。Job 无名称，其宿主句柄不可继承，配置 `KILL_ON_JOB_CLOSE` 和单活动进程限制。恢复初始线程前，从目标进程句柄检查 Job 成员身份、限额、活动成员数、同用户 SID、AppContainer SID 和零能力。启动核验失败时终止本次挂起的进程并等待回收。 [启动和回收](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs#L96) · [令牌核验](../src-tauri/db-agent-candidate/windows-launcher/src/identity.rs#L108)
- 父子两端分别持有匿名管道句柄。传入清单的是子进程的 stdin 读端、stdout 写端和 stderr 写端。父端和 Job 句柄保持不可继承，父进程在创建调用返回后关闭本地子端副本。环境块仅含 `APPDATA`、`LOCALAPPDATA`、`SystemDrive`、`SystemRoot`、`TEMP`、`TMP`、`USERPROFILE`、`WINDIR`，取值来自专用工作目录或 Windows 系统目录。 [管道及启动属性](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs#L115) · [环境块](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs#L438)
- 正常等待和主动取消确认进程退出及 Job 活动进程计数归零，再删除 profile。关闭和 Drop 使用最后一个 Job 句柄触发终止，通过保留的进程句柄确认终态。显式关闭可返回回收错误，Drop 尽力清理。目录访问控制与工作目录删除由调用方负责。 [Job 清理](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs#L282) · [Profile 创建与删除](../src-tauri/db-agent-candidate/windows-launcher/src/identity.rs#L24)

## 本机实测

时间为 2026-12-03 09:13（UTC+08:00）。系统为 Windows 11 Home 26H2，内核 build `26300.9818`，x64，`C:` 与 `D:` 均为 NTFS。`WindowsPrincipal.IsInRole(Administrator)` 为 `False`。Rust 版本 `1.96.0`，host `x86_64-pc-windows-msvc`。通过 Windows-2 验收的暂存 helper SHA-256 为 `9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80`。每个场景在新建临时目录使用副本。运行时环境探针的本次构建 SHA-256 为 `065A48684B564E01647634ADBAF894D9E5D9B05A8FE4B06A37E87F0B3D7CB6BE`。

| 断言 | 三轮结果 |
| --- | --- |
| 普通协商与能力发现 | 同一受限进程的私有 stdin/stdout 上发送两个独立 UUID。响应匹配请求 ID，协议版本 `1`，能力 `[]`。握手的进程归属依据是进程句柄、恢复前的核验、私有管道和单活动进程 Job。父端关闭 stdin 后 helper 返回 `0`，stdout/stderr 均达 EOF。 |
| 无关可继承句柄 | 创建额外匿名管道，将其写端显式标成可继承并排除在清单外。父端关闭额外写端后立即达到 EOF，此时目标 helper 句柄仍为 `WAIT_TIMEOUT`，随后还能完成能力发现。 |
| 主动取消、关闭和 Drop | helper 对协议取消返回 `notPending`。进程级主动取消返回 `0x000004c7`。关闭和 Drop 保持父端 stdin 打开，最后一个 Job 句柄关闭后进程句柄转为 `WAIT_OBJECT_0`，本机退出码为 `0`。三条路径均观察到 stdout/stderr EOF。 |
| 拒绝与失败关闭 | 错误摘要和硬链接在创建进程前拒绝。另用不同 profile SID 实际触发令牌比对失败。保留的挂起进程句柄转为 `WAIT_OBJECT_0`，退出码 `0x000004c7`，stdout 无响应并达 EOF。 |
| 合成环境和同级文件边界 | 调用进程持有合成环境标记。通过同一启动器启动的探针观察到标记不存在，打开仅宿主可读的同级合成文件返回 `ERROR_ACCESS_DENIED (5)`。探针只读错误类型，退出 `0`。 |
| 清理 | 每轮 7 份临时夹具和额外 1 个仅用于 SID 对照的 profile 被清除。夹具断言原 helper 或探针摘要及合成文件内容前后一致。调用 `GetAppContainerFolderPath` 取得的 profile 目录在创建后存在，结束后不存在。三轮日志记录的 15 个运行 PID 事后均不存在，另 3 个挂起 PID 均由保留句柄验证退出。随后按本批专用前缀检查临时夹具与 profile 目录，残留计数均为 0。 |

[实际 helper 测试](../src-tauri/db-agent-candidate/windows-launcher/src/tests.rs#L297) · [取消及回收测试](../src-tauri/db-agent-candidate/windows-launcher/src/tests.rs#L320) · [拒绝启动测试](../src-tauri/db-agent-candidate/windows-launcher/src/tests.rs#L373) · [合成环境探针](../src-tauri/db-agent-candidate/windows-launcher/examples/environment_probe.rs)

首轮运行原型退出 `101`。测试发现 Job 关闭允许退出码为 `0`，而进程句柄收到退出信号后 Job 活动计数仍可能暂未更新。改为核对存活到终止的句柄状态及管道 EOF，并有界等待 Job 统计归零。启动核验错误另行显式终止创建所得的进程，以覆盖 Job 成员关系核验本身出错。中间修正后一次运行退出 `0`，最终版本再连续复跑三次。

## 实际命令与退出码

从仓库根目录执行。项目任务工具未在本会话暴露。独立夹具由 Cargo 在本机启动，OpsPub 桌面及项目服务保持停用。依赖来自本地 Cargo 缓存。

```powershell
$manifest = 'src-tauri/db-agent-candidate/windows-launcher/Cargo.toml'
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) 'src-tauri/target/db-agent-windows-launcher'
$env:OPSPUB_DB36B3A_HELPER = Join-Path (Get-Location) 'src-tauri/target/db-agent-candidate/opspub-db-agent-x86_64-pc-windows-msvc.exe'
$env:OPSPUB_DB36B3A_ENV_PROBE = Join-Path $env:CARGO_TARGET_DIR 'debug/examples/environment_probe.exe'
$env:OPSPUB_DB36B3A_SYNTHETIC = 'synthetic-db36b3a-marker'
cargo generate-lockfile --offline --manifest-path $manifest
cargo check --locked --offline --manifest-path $manifest
cargo fmt --manifest-path $manifest -- --check
cargo clippy --locked --offline --manifest-path $manifest --all-targets -- -D warnings
cargo build --locked --offline --manifest-path $manifest --example environment_probe
Get-FileHash -Algorithm SHA256 -LiteralPath $env:OPSPUB_DB36B3A_HELPER,$env:OPSPUB_DB36B3A_ENV_PROBE
cargo test --locked --offline --manifest-path $manifest --lib -- --nocapture --test-threads=1
```

| 命令 | 实际退出码 |
| --- | --- |
| `cargo generate-lockfile`、首次 `cargo check` | `0`、`0` |
| 最终 `cargo fmt -- --check`、`cargo clippy`、`cargo build --example environment_probe` | `0`、`0`、`0` |
| `cargo test` | 初版 `101`，中间修正 `0`，最终候选连续三轮 `0`、`0`、`0` |
| `Get-FileHash`、本机系统信息和上述 15 个 PID、两个位置的专用目录前缀复核 | `0`，目录和剩余 PID 计数均为 `0` |
| `git diff --check` 与基线对比既有 helper、候选打包覆盖和桌面 Cargo/Tauri 配置 | `0`、`0` |

最终三轮原始输出保存在忽略目录 `src-tauri/target/db-agent-windows-launcher/3a-validation-1.log` 至 `3a-validation-3.log`。夹具内用绝对系统路径执行 `whoami.exe /user /fo csv /nh` 和 `icacls.exe`，查询当前用户 SID，并仅对本次临时夹具设置 ACL 和低完整性标签。

## 未验证与需决策

- 建议 3B 保留单活动进程限制用于惰性 helper。若后续驱动需要单独进程，需要重新裁决私有管道归属、Job 域回收及驱动接线。Windows-1 的三代探针证据适用于原历史夹具。当前候选的多代进程、父先退出、宿主强制退出、嵌套 Job、profile 创建中断和崩溃后重启清理尚未实测。注册表残留未独立枚举。
- Win32 要求句柄清单中的三个子端在创建调用期间具有可继承标志。本批在单线程合成夹具验证了无关端点无法进入目标进程。生产宿主并发启动其它子进程时，另一个未筛选的句柄继承调用可能取走这些端点。建议 3B 采用独立启动进程，或者先证明宿主的并发进程创建均受协调，再接入。两者都缺证时建议否决桌面接线。
- 3B 需要确定可信的安装位置、可写主体、摘要来源和升级策略，验证安装态实际路径、依赖文件完整性、ACL、重解析点与替换竞态，并在拟支持最低 Windows build 复跑。3A 使用已验收 helper 的临时副本，NSIS 重新打包和本批安装态均未实测。Windows 11 24H2 x64 保留为历史评估候选，最低版本仍未裁决。
- 生产凭据库、数据、网络、驱动、审计、Tauri Command 与 MCP 接线留在后续。第 08 项及依赖的生产入口维持挂起。本批仅新增 Windows 候选 crate 和本报告。

参考技能为 `security-permissions`、`rust-fundamentals` 和 `test-development`。
