# 36B-Windows-4B 第 1 轮返工回执

**建议通过本机 4B 有界回环夹具验收。系统阻断原因仍未验证，Windows Agent 生产入口保持关闭。** 安装态运行器和外层脚本均退出 `0`。普通身份前后均完成 IPv4、IPv6 和本地 CONNECT 代理对照。零能力 AppContainer 在每条路径的 750 ms 预算内均未建立 TCP，四个端点接受数为零。原生 `WSAEACCES (10013)` 单独记录为 `0/3`。

日期为 2026-12-03，基线为 `opspub` / `2148f4a` 上的 4B 工作区。使用 `check` 和 `test-development` 技能。本步依据为[独立验收](db-step-36b-windows-4b-review-result.md)与[原任务书](db-step-36b-windows-4b-implementation.json)。

## 第 1 批　判据与静态核对

- 有界观测通过要求同一惰性探针的两次普通身份对照均完成交换，并在各端点恰好接受一次。受限探针必须为 AppContainer，三条路径均无 TCP 建连、均未进入交换，四个端点均无接受。建连后交换失败也判失败。服务端异常时保留已计数的值并标记 `counts_complete=false`。运行器在释放监听、验证 profile 目录与 ACL 清理、删除探针与工作目录后输出有界观测结论，清理错误使退出非零。
- 原生拒绝诊断单独统计 `10013`，探针的实际建连和交换状态照常输出。PowerShell 的 4B 分支在运行器失败后仍逐项核对安装态 helper 摘要和三项 ACL。其中一项报错时继续其余核对。任何核对失败或卸载清理失败均使脚本失败。完成注册值、快捷方式和源产物核对后，脚本汇报已记录的运行器及卸载前核对错误。

```powershell
$manifest = 'src-tauri/db-agent-candidate/windows-launcher/Cargo.toml'
$targetDir = 'src-tauri/target/db-agent-windows-launcher'
cargo test --locked --offline --manifest-path $manifest --target-dir $targetDir --example installed_fixture network_fixture::tests -- --test-threads=1
cargo clippy --locked --offline --manifest-path $manifest --target-dir $targetDir --example installed_fixture --example network_connect_probe
```

定向测试退出 `0`，`3 passed`，其余六项过滤。覆盖超时和原生拒绝均可满足零建连观测、任一受限建连或接受使判定失败、以及两次正对照使用的完整性判据。Clippy 和 `rustfmt --check` 退出 `0`，PowerShell 解析错误数为 `0`。

## 第 2 批　安装态回环实测

```powershell
powershell.exe -NoProfile -NonInteractive -File .\scripts\verify-db-agent-installed-fixture.ps1 -NetworkIsolation
```

Windows 11 x64 `26300.9818` 非提升会话，沿用 NTFS、固定摘要的非生产 NSIS 和现有零能力 AppContainer 启动器。离线构建、安装、三个探针、运行器、卸载和外层脚本均退出 `0`。监听为 `127.0.0.1:58781`、`[::1]:58782`、代理 `127.0.0.1:58783`、源站 `127.0.0.1:58784`。四个监听均为本轮夹具独占。

| 阶段 | PID | AppContainer | IPv4 | IPv6 | CONNECT 代理 | 接受数 IPv4 / IPv6 / 代理 / 源站 |
| --- | ---: | ---: | --- | --- | --- | --- |
| 普通，受限前 | 17248 | 0 | `0 / 0` | `0 / 0` | `0 / 0` | 1 / 1 / 1 / 1 |
| 受限 | 14276 | 1 | `-3 / -2` | `-3 / -2` | `-3 / -2` | 0 / 0 / 0 / 0 |
| 普通，受限后 | 9992 | 0 | `0 / 0` | `0 / 0` | `0 / 0` | 1 / 1 / 1 / 1 |

数对依次为 TCP 建连与交换状态。`-3` 是无原生错误码的超时，`-2` 为未进入交换。三阶段均为 `counts_complete=true`。单独的结论为 `network_bounded_loopback_observation=pass` 和 `network_native_wsaeacces_cases=0 total_cases=3`。代理正对照包含固定 CONNECT 回执、合成数据交换和源站接受。

探针 SHA-256 为 `D54A341E115FDF8533918FDA471EA479F4AD2577F8689C3600D8C70B82AB519D`。卸载前原 helper 摘要匹配 `9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80`，根目录、安装目录、helper 的 ACL 核对均通过。NSIS 包摘要为 `047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986`，卸载后该包及暂存 helper 摘要仍匹配。

运行器确认监听句柄释放、profile 目录消失、受限 SID 的 ACL 移除、探针和工作目录已删除。脚本确认卸载、两处快捷方式清除及注册状态恢复。独立使用 `Test-Path` 和 `Get-Process` 查询，临时根 `%TEMP%\opspub-db36b3b-d3d3cfca9e904ef6a14a064e45afc559`、卸载项和三个探针进程均不存在，专用产品注册值与运行前相同。`GetActiveTcpListeners()` 查询四个端口均为零条。

## 第 3 批　失败路径实测

用 `ScriptBlock::Create` 运行同一 PowerShell 脚本的内存替身。运行器调用替换为 `& $env:ComSpec /d /c exit 17`，真实的卸载前摘要核对成功后再注入 `Synthetic check failure after hashing`。使用同一已验 NSIS，没有启动探针或绑定端口。脚本源码和构建产物未被替换。

观察顺序为运行器 `17` → helper 真实摘要匹配 → 注入核对错误 → 三项真实 ACL 均核对通过 → 记录一项核对失败 → NSIS 卸载 `0` → 临时根删除、快捷方式和注册状态复核 → 同时抛出运行器和注入错误。外层替身断言退出 `0`，表示预期失败已捕获。精确临时根 `%TEMP%\opspub-db36b3b-511c0f0bdd5e48ac8c3d4edaded61556` 已删除。真实卸载或操作系统清理故障未注入。

## 仍未验证

超时的系统原因、阻断层、系统拒绝事件与测试流的关联，以及是否发包仍未验证。DNS、非回环局域网、UDP、系统代理、其他 Windows 版本及生产启动链均未验证。系统级验收仍需在受控镜像取得同一测试流的系统拒绝证据。本轮没有外部连接、真实流量、策略变更或隔离绕过。

本次返工限 4B 运行器、夹具脚本和本回执，无产品权限、发布配置或数据迁移变更。未暂存、提交或推送。
